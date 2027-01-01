//! Admissão global e despacho circular das filas duráveis.

use super::{Engine, Stop, host::Workspace, routes::Activity};
use crate::{ai_host::AiHost, background};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Condvar, Mutex, atomic::Ordering},
    time::{Duration, Instant},
};

const RETRY: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct Scheduler {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    reserved: BTreeSet<String>,
    cursor: Option<String>,
    failed: BTreeMap<(String, String), Instant>,
    notified: bool,
}

fn next_after<'a, T>(
    items: &'a [(Arc<Workspace>, T)],
    cursor: Option<&str>,
) -> impl Iterator<Item = &'a (Arc<Workspace>, T)> + use<'a, T> {
    let split = cursor.map_or(0, |cursor| {
        items.partition_point(|(workspace, _)| workspace.id.as_str() <= cursor)
    });
    items[split..].iter().chain(&items[..split])
}

fn handoff<T>(
    candidates: impl Iterator<Item = T>,
    mut free: usize,
    mut launch: impl FnMut(T) -> bool,
) {
    for candidate in candidates {
        if free == 0 {
            break;
        }
        if launch(candidate) {
            free -= 1;
        }
    }
}

impl State {
    fn free(&self, activity: &Activity, limit: usize) -> usize {
        let occupied = activity.running.values().sum::<usize>() + self.reserved.len();
        limit.saturating_sub(occupied)
    }

    fn eligible(&self, workspace: &Workspace, task: &str) -> bool {
        !self.reserved.contains(&workspace.id)
            && self
                .failed
                .get(&(workspace.id.clone(), task.to_owned()))
                .is_none_or(|time| time.elapsed() >= RETRY)
    }
}

pub(super) struct Reservation<'a> {
    scheduler: &'a Scheduler,
    id: String,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let mut state = self.scheduler.state.lock().unwrap();
        state.reserved.remove(&self.id);
        state.notified = true;
        self.scheduler.changed.notify_all();
    }
}

impl Scheduler {
    pub fn wake(&self) {
        self.state.lock().unwrap().notified = true;
        self.changed.notify_all();
    }

    fn reserve(&self, state: &mut State, id: &str) -> Reservation<'_> {
        state.reserved.insert(id.to_owned());
        state.cursor = Some(id.to_owned());
        Reservation {
            scheduler: self,
            id: id.to_owned(),
        }
    }

    pub fn admit(&self, engine: &Engine, project: &Workspace) -> Option<Reservation<'_>> {
        let mut state = self.state.lock().unwrap();
        if engine.stopping.load(Ordering::Acquire) || state.reserved.contains(&project.id) {
            return None;
        }
        let activity = engine.activity();
        let ready_elsewhere = activity
            .ready
            .iter()
            .filter(|(workspace, task)| {
                workspace.id != project.id && state.eligible(workspace, task)
            })
            .count();
        (state.free(&activity, engine.global_limit) > ready_elsewhere)
            .then(|| self.reserve(&mut state, &project.id))
    }

    fn dispatch(&self, workspace: &Workspace, id: String, host: Option<&AiHost>) {
        if let Err(error) = background::advance_selected(&workspace.root, &id) {
            self.state
                .lock()
                .unwrap()
                .failed
                .insert((workspace.id.clone(), id), Instant::now());
            eprintln!(
                "[AVISO] não foi possível avançar a fila: {}",
                background::safe_start_error(&error, host)
            );
        }
    }

    pub fn try_stop(&self, engine: &Engine, idle: Option<Duration>) -> Stop {
        // A operação HTTP pode estar bloqueada no SQLite; não espere por ela.
        if *engine.work.lock().unwrap() != 0 {
            return Stop::Active;
        }
        let mut state = self.state.lock().unwrap();
        loop {
            let work = engine.work.lock().unwrap();
            if *work != 0 {
                return Stop::Active;
            }
            if !state.reserved.is_empty() {
                drop(work);
                state = self.changed.wait(state).unwrap();
                continue;
            }
            let activity = engine.activity();
            let last = engine.last_request.lock().unwrap();
            if activity.has_work()
                || idle.is_some_and(|timeout| {
                    engine.websockets.load(Ordering::Acquire) != 0 || last.elapsed() < timeout
                })
            {
                return Stop::Active;
            }
            let host = AiHost::from_env().ok();
            if host.is_some()
                && state.free(&activity, engine.global_limit) > 0
                && let Some((workspace, id)) = next_after(&activity.ready, state.cursor.as_deref())
                    .find(|(workspace, task)| {
                        !state
                            .failed
                            .contains_key(&(workspace.id.clone(), task.clone()))
                    })
            {
                let reservation = self.reserve(&mut state, &workspace.id);
                drop(last);
                drop(work);
                drop(state);
                self.dispatch(workspace, id.clone(), host.as_ref());
                drop(reservation);
                // A tentativa aceita (inclusive durante o lease de início) é trabalho pendente.
                state = self.state.lock().unwrap();
                continue;
            }
            engine.stopping.store(true, Ordering::Release);
            self.changed.notify_all();
            return Stop::Stopping {
                queued: activity.queued,
            };
        }
    }

    // Repassa as vagas livres mesmo quando outros executores continuam ativos.
    pub fn handoff_on_exit(&self, engine: &Engine) {
        let Ok(host) = AiHost::from_env() else {
            return;
        };
        let activity = engine.activity();
        let (cursor, failed, free) = {
            let state = self.state.lock().unwrap();
            (
                state.cursor.clone(),
                state.failed.clone(),
                state.free(&activity, engine.global_limit),
            )
        };
        let candidates = next_after(&activity.ready, cursor.as_deref())
            .filter(|(workspace, id)| !failed.contains_key(&(workspace.id.clone(), id.clone())));
        handoff(candidates, free, |(workspace, id)| {
            background::advance_selected(&workspace.root, id).unwrap_or_else(|error| {
                eprintln!(
                    "[AVISO] não foi possível repassar a fila: {}",
                    background::safe_start_error(&error, Some(&host))
                );
                false
            })
        });
    }

    pub fn run(&self, engine: &Engine) {
        while !engine.stopping.load(Ordering::Acquire) {
            let host = AiHost::from_env().ok();
            let published = engine.publish_queue(host.is_some());
            let mut state = self.state.lock().unwrap();
            state.notified = false;
            let activity = engine.activity();
            state.failed.retain(|(workspace_id, task_id), _| {
                activity
                    .ready
                    .iter()
                    .any(|(workspace, task)| &workspace.id == workspace_id && task == task_id)
            });
            let next = if published
                && host.is_some()
                && !engine.stopping.load(Ordering::Acquire)
                && state.free(&activity, engine.global_limit) > 0
            {
                next_after(&activity.ready, state.cursor.as_deref())
                    .find(|(workspace, id)| state.eligible(workspace, id))
                    .cloned()
            } else {
                None
            };
            if let Some((workspace, id)) = next {
                let reservation = self.reserve(&mut state, &workspace.id);
                drop(state);
                self.dispatch(&workspace, id, host.as_ref());
                drop(reservation);
            } else {
                let interval = if activity.has_work() || activity.queued > 0 {
                    1
                } else {
                    5
                };
                drop(
                    self.changed
                        .wait_timeout_while(state, Duration::from_secs(interval), |state| {
                            !state.notified && !engine.stopping.load(Ordering::Acquire)
                        })
                        .unwrap(),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        models::TaskRecord,
        repository::{Repository, WhenBusy},
        server::host::ReservedWorkspace,
        workspace::database_path,
    };
    use std::{
        net::{Ipv4Addr, SocketAddr},
        sync::atomic::{AtomicBool, AtomicUsize},
    };

    #[test]
    fn global_capacity_counts_two_running_tasks_and_a_launch_reservation_in_one_project() {
        let activity = Activity {
            running: BTreeMap::from([("projeto".into(), 2)]),
            pending: 0,
            ready: Vec::new(),
            queued: 0,
        };
        let state = State {
            reserved: BTreeSet::from(["projeto".into()]),
            ..Default::default()
        };
        assert_eq!(state.free(&activity, 3), 0);
        assert_eq!(state.free(&activity, 4), 1);
    }

    #[test]
    fn exit_handoff_skips_projects_that_did_not_launch() {
        let mut attempted = Vec::new();
        handoff([false, false, true, true].into_iter(), 1, |launched| {
            attempted.push(launched);
            launched
        });
        assert_eq!(attempted, [false, false, true]);
    }

    #[test]
    fn exit_handoff_fills_two_slots_without_charging_failed_launches() {
        let mut attempted = Vec::new();
        handoff(
            [false, true, false, true, true].into_iter(),
            2,
            |launched| {
                attempted.push(launched);
                launched
            },
        );
        assert_eq!(attempted, [false, true, false, true]);
    }

    #[test]
    fn admission_leaves_a_slot_for_an_already_waiting_workspace() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let first_workspace = Arc::new(
            ReservedWorkspace::acquire(first.path().to_owned())
                .unwrap()
                .publish(address, true)
                .unwrap(),
        );
        let second_workspace = Arc::new(
            ReservedWorkspace::acquire(second.path().to_owned())
                .unwrap()
                .publish(address, false)
                .unwrap(),
        );
        let task = TaskRecord::new("Tarefa já na fila", &first.path().to_string_lossy());
        let db = database_path(first.path());
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        Repository::open(&db)
            .unwrap()
            .register(&task, WhenBusy::GlobalLimit(1))
            .unwrap();
        let mut engine = Engine {
            address,
            fingerprint: String::new(),
            primary: first_workspace.id.clone(),
            workspaces: Mutex::new(BTreeMap::from([
                (first_workspace.id.clone(), first_workspace),
                (second_workspace.id.clone(), second_workspace.clone()),
            ])),
            registration: Mutex::new(()),
            stopping: Arc::new(AtomicBool::new(false)),
            work: Mutex::new(0),
            global_limit: 1,
            scheduler: Scheduler::default(),
            activity_cache: Mutex::new(BTreeMap::new()),
            queue_publication: Mutex::new(None),
            websockets: AtomicUsize::new(0),
            last_request: Mutex::new(Instant::now()),
        };
        assert_eq!(engine.activity().ready.len(), 1);
        assert!(engine.scheduler.admit(&engine, &second_workspace).is_none());
        engine.global_limit = 2;
        assert!(engine.scheduler.admit(&engine, &second_workspace).is_some());
    }
}
