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

impl State {
    fn free(&self, activity: &Activity, limit: usize) -> usize {
        let occupied = activity
            .running
            .iter()
            .map(|(id, running)| (*running).max(usize::from(self.reserved.contains(id))))
            .sum::<usize>();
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
        if let Err(error) = background::advance_queue(&workspace.root, "") {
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

    // After the dispatcher and HTTP workers have stopped, leave the first
    // viable head with an executor if there is nobody left to take the queue.
    pub fn handoff_on_exit(&self, engine: &Engine) {
        let Ok(host) = AiHost::from_env() else {
            return;
        };
        let activity = engine.activity();
        if activity.has_work() {
            return;
        }
        let (cursor, failed) = {
            let state = self.state.lock().unwrap();
            (state.cursor.clone(), state.failed.clone())
        };
        for (workspace, id) in next_after(&activity.ready, cursor.as_deref()) {
            if failed.contains_key(&(workspace.id.clone(), id.clone())) {
                continue;
            }
            match background::advance_queue(&workspace.root, "") {
                Ok(()) => break,
                Err(error) => eprintln!(
                    "[AVISO] não foi possível repassar a fila: {}",
                    background::safe_start_error(&error, Some(&host))
                ),
            }
        }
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
