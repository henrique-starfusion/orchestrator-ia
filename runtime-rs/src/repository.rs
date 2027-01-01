//! Tarefas e eventos no SQLite, no mesmo arquivo usado pelo runtime Python
//! (`tasks/repository.py` e `memory/database.py`).

use crate::{
    Error, Result,
    checkpoint::{self, LockState},
    documentation::Review,
    json::dumps,
    models::{TaskRecord, now_iso},
    state::TaskState,
    testing::TestRun,
    validation::Verdict,
};
use chrono::Utc;
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior, params,
    types::Type,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path, time::Duration};

/// Prazo sem sinal para encerrar tarefas sem dono vivo nem retomada disponível.
/// É o mesmo prazo do Python (`stale_execution_grace_s`).
const STALE_AFTER: chrono::TimeDelta = chrono::TimeDelta::seconds(900);

/// Uma escrita é de uma linha só: esperar a vez é sempre melhor que falhar (0.4.74).
const BUSY_TIMEOUT: Duration = Duration::from_secs(15);

const TASK_COLUMNS: &str = "id, prompt, project_path, task_type, languages_json, risk, \
     complexity, requirements_json, acceptance_criteria_json, constraints_json, status, \
     plan_json, analysis_json, documentation_review_json, iteration, last_score, \
     cancel_requested, created_at, updated_at, error";

/// Um acontecimento a gravar.
#[derive(Clone, Debug)]
pub struct Event {
    pub timestamp: String,
    pub kind: String,
    pub role: Option<String>,
    pub agent: Option<String>,
    pub agent_run_id: Option<String>,
    pub data: Value,
}

/// Um evento gravado, com a posição dele no fluxo do workspace.
#[derive(Clone, Debug, Serialize)]
pub struct StoredEvent {
    pub id: String,
    pub sequence: i64,
    pub workspace_id: String,
    pub session_id: Option<String>,
    pub run_id: Option<String>,
    pub task_id: Option<String>,
    pub agent_run_id: Option<String>,
    pub timestamp: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub role: Option<String>,
    pub agent: Option<String>,
    pub data: Value,
}

impl Event {
    pub fn new(kind: &str, data: Value) -> Self {
        Self {
            timestamp: now_iso(),
            kind: kind.to_owned(),
            role: None,
            agent: None,
            agent_run_id: None,
            data,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Artifact {
    pub kind: String,
    pub path: String,
    pub meta: Value,
}

pub struct TransitionNote<'a> {
    pub reason: &'a str,
    pub agent: Option<&'a str>,
    pub evidence: Value,
    pub error: Option<&'a str>,
}

impl<'a> TransitionNote<'a> {
    pub fn new(reason: &'a str) -> Self {
        Self {
            reason,
            agent: None,
            evidence: json!({}),
            error: None,
        }
    }
}

pub struct AgentRun<'a> {
    pub role: &'a str,
    pub agent: &'a str,
    pub model: &'a str,
    pub cwd: &'a str,
    pub started_at: &'a str,
    pub text: &'a str,
    pub error: Option<&'a str>,
    pub status: &'a str,
    pub timed_out: bool,
    pub changed_files: &'a BTreeSet<String>,
}

pub struct Repository {
    conn: Connection,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhenBusy {
    Queue,
    Refuse,
    GlobalLimit(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Registration {
    Ready,
    Queued(QueuePlace),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuePlace {
    pub position: usize,
    pub front: Option<QueueBlocker>,
    pub global_limit: Option<usize>,
    pub wait_reason: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueBlocker {
    pub id: String,
    pub status: TaskState,
    pub reason: &'static str,
}

impl QueueBlocker {
    fn refusal(self) -> Error {
        let Self { id, status, reason } = self;
        match reason {
            "interrupted" | "paused" => Error::WorkspaceInterrupted { id, status },
            "stopped" => Error::WorkspaceStopped { id, status },
            "finishing" => Error::WorkspaceFinishing { id, status },
            _ => Error::WorkspaceBusy {
                id,
                status,
                hint: if reason == "waiting_for_user" {
                    ", responda a ela com `task resume`"
                } else {
                    ""
                },
            },
        }
    }
}

const QUEUE_LEASE_SECONDS: i64 = 30;
const QUEUE_LAUNCH_AT: &str = "queue_launch_at";
const RESUME_PENDING: &str = "resume_pending_at";

pub fn resume_pending(task: &TaskRecord) -> bool {
    task.status == TaskState::WaitingForUser
        && task
            .analysis
            .as_ref()
            .is_some_and(|a| a[RESUME_PENDING].is_i64())
}

fn answered(task: &TaskRecord) -> bool {
    task.status == TaskState::WaitingForUser
        && task
            .analysis
            .as_ref()
            .is_some_and(|a| a["user_message"].is_string())
}

fn declared(task: &TaskRecord) -> Vec<String> {
    crate::scope::normalize(&task.constraints.scope)
}

fn intended_scope(task: &TaskRecord) -> Vec<String> {
    let mut paths = declared(task);
    if answered(task)
        && task
            .analysis
            .as_ref()
            .and_then(|a| a["user_message"].as_str())
            .is_some_and(|answer| answer.trim().eq_ignore_ascii_case("Ampliar o escopo"))
    {
        paths.extend(checkpoint::pending_scope(task));
    }
    crate::scope::normalize(&paths)
}

#[derive(Clone)]
struct ScopedBlocker {
    blocker: QueueBlocker,
    scope: Vec<String>,
}

#[derive(Clone)]
struct QueueWait {
    front: QueueBlocker,
    reason: &'static str,
}

fn admission(
    limit: usize,
    id: &str,
    scope: &[String],
    occupied: &[ScopedBlocker],
    ahead: &[ScopedBlocker],
) -> Option<QueueWait> {
    let occupied = || occupied.iter().filter(|other| other.blocker.id != id);
    let waiting = |other: &ScopedBlocker, reason| QueueWait {
        front: other.blocker.clone(),
        reason,
    };
    if limit == 1 {
        return occupied()
            .next()
            .or_else(|| ahead.first())
            .map(|other| waiting(other, "project_limit"));
    }
    let mut using_slots = occupied().filter(|other| counts_toward_limit(&other.blocker));
    if let Some(first) = using_slots.next()
        && using_slots.count() >= limit - 1
    {
        return Some(waiting(first, "project_limit"));
    }
    occupied().chain(ahead.iter()).find_map(|other| {
        crate::scope::overlap(scope, &other.scope).then(|| {
            waiting(
                other,
                if scope.is_empty() || other.scope.is_empty() {
                    "undeclared_scope"
                } else {
                    "scope_overlap"
                },
            )
        })
    })
}

impl Repository {
    /// Abre para escrita e cria as tabelas que faltarem.
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        check_schema(&conn, path)?;
        // WAL deixa leitor e escritor conviverem; NORMAL é durável contra queda do processo.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(include_str!("schema.sql"))?;
        Ok(Self { conn })
    }

    /// Abre sem permissão de escrita. `None` quando o banco ainda não existe.
    pub fn open_read_only(path: &Path) -> Result<Option<Self>> {
        Self::open_read_only_with_timeout(path, BUSY_TIMEOUT)
    }

    pub(crate) fn open_read_only_with_timeout(
        path: &Path,
        timeout: Duration,
    ) -> Result<Option<Self>> {
        if !path.is_file() {
            return Ok(None);
        }
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        conn.busy_timeout(timeout)?;
        check_schema(&conn, path)?;
        Ok(Some(Self { conn }))
    }

    /// Abre a conexão de replay somente quando o primeiro escritor já criou a tabela.
    pub(crate) fn open_event_reader(path: &Path) -> Result<Option<Self>> {
        match std::fs::metadata(path) {
            Ok(_) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        conn.busy_timeout(std::time::Duration::from_millis(50))?;
        let ready: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'task_events')",
            [],
            |row| row.get(0),
        )?;
        if !ready {
            return Ok(None);
        }
        check_schema(&conn, path)?;
        Ok(Some(Self { conn }))
    }

    pub fn create(&mut self, task: &TaskRecord) -> Result<()> {
        let tx = self.write()?;
        insert_task(&tx, task)?;
        Ok(tx.commit()?)
    }

    pub fn get(&self, id: &str) -> Result<Option<TaskRecord>> {
        get_task(&self.conn, id)
    }

    pub fn require(&self, id: &str) -> Result<TaskRecord> {
        self.get(id)?
            .ok_or_else(|| Error::TaskNotFound(id.to_owned()))
    }

    pub fn list_tasks(&self, limit: u32) -> Result<Vec<TaskRecord>> {
        self.select_tasks("ORDER BY created_at DESC LIMIT ?1", params![limit])
    }

    pub(crate) fn workspace_tasks(&self, project: &str) -> Result<Vec<TaskRecord>> {
        self.select_tasks(
            "WHERE project_path = ?1 ORDER BY created_at DESC LIMIT 50",
            params![project],
        )
    }

    /// Fotografia da atividade, sem fazer manutenção da fila nem alterar o banco.
    pub(crate) fn activity(&self, project: &str) -> Result<(usize, usize, bool, usize)> {
        let tx = self.conn.unchecked_transaction()?;
        let queue = AdmissionQueue::read(
            &tx,
            project,
            &adoption_cutoff(),
            project_limit(project).unwrap_or(1),
        )?;
        let running = queue
            .occupied
            .iter()
            .filter(|entry| counts_toward_limit(&entry.blocker))
            .count();
        let mut foreground = 0;
        queue.visit(None, |task, ready| {
            if ready && checkpoint::lock_state(Path::new(project), &task.id) == LockState::Held {
                foreground += 1;
            }
            false
        });
        let count = queue.candidates.len();
        let running = running + foreground;
        let pending = if running > 0 { count } else { 0 };
        Ok((running, pending, queue.next(project, "").is_some(), count))
    }

    /// Escopos declarados de tarefas cujo período de execução cruza com o desta.
    pub(crate) fn neighbors(&self, project: &str, id: &str) -> Result<Vec<crate::scope::Neighbor>> {
        let mut stmt = self.conn.prepare(
            "WITH periods AS (
                SELECT task_id,
                       min(CASE WHEN json_extract(data_json, '$.to') = 'ANALYZING' THEN sequence END) AS first,
                       max(CASE WHEN json_extract(data_json, '$.to') IN ('COMPLETED','INCOMPLETE','FAILED','CANCELLED') THEN sequence END) AS last
                FROM task_events WHERE workspace_id = ?1 AND type = 'state_changed' GROUP BY task_id
             )
             SELECT other.task_id FROM periods other JOIN periods own ON own.task_id = ?2
             WHERE other.task_id <> ?2 AND other.first IS NOT NULL AND own.first IS NOT NULL
               AND (own.last IS NULL OR other.first <= own.last)
               AND (other.last IS NULL OR own.first <= other.last)
             ORDER BY other.first",
        )?;
        let ids = stmt.query_map(params![workspace_id(project), id], |row| {
            row.get::<_, String>(0)
        })?;
        let mut neighbors = Vec::new();
        for id in ids {
            let id = id?;
            if let Some(task) = get_task(&self.conn, &id)? {
                let scope = declared(&task);
                if !scope.is_empty() {
                    neighbors.push(crate::scope::Neighbor {
                        id,
                        scope,
                        status: task.status,
                    });
                }
            }
        }
        Ok(neighbors)
    }

    /// Fila FIFO do projeto.
    pub fn list_queued(&self, project_path: &str) -> Result<Vec<TaskRecord>> {
        queued_tasks(&self.conn, project_path)
    }

    /// Todas as tasks em execução no projeto, a mais antiga primeiro.
    pub fn list_active(&self, project_path: &str) -> Result<Vec<TaskRecord>> {
        let mut tasks = self.select_tasks(
            "WHERE project_path = ?1 ORDER BY created_at",
            params![project_path],
        )?;
        tasks.retain(|t| t.status.is_active());
        Ok(tasks)
    }

    fn select_tasks(&self, tail: &str, args: impl rusqlite::Params) -> Result<Vec<TaskRecord>> {
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT {TASK_COLUMNS} FROM tasks {tail}"))?;
        let rows = stmt.query_map(args, task_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Grava os dados da tarefa. Para uma tarefa existente, só uma transição muda seu estado.
    pub fn save(&mut self, task: &mut TaskRecord) -> Result<()> {
        let tx = self.write()?;
        if let Some(stored) = get_task(&tx, &task.id)? {
            if stored.status.is_terminal() && task.status != stored.status {
                task.cancel_requested |= !task.status.is_terminal();
                task.error = stored.error;
            }
            task.status = stored.status;
        }
        save_task(&tx, task)?;
        Ok(tx.commit()?)
    }

    pub(crate) fn create_chain(&mut self, task: &TaskRecord) -> Result<Option<String>> {
        let loop_id = task.analysis.as_ref().and_then(|a| a["loop"].as_str());
        let tx = self.write()?;
        let warning = chain_savepoint(&tx, || {
            if !chain_rows(&tx, &task.id)?.is_empty() {
                return Ok(());
            }
            let specs = crate::chain::specs(loop_id);
            let mut stage = "";
            let mut dependency = None;
            let mut last = None;
            for (index, spec) in specs.iter().enumerate() {
                if spec.stage != stage {
                    stage = spec.stage;
                    dependency = last;
                }
                let position = (index + 1) as i64;
                tx.execute(
                    "INSERT INTO subtasks (task_id, role, description, status, payload_json, stage, position, depends_on, attempt) VALUES (?1, ?2, ?3, 'PENDING', ?4, ?5, ?6, ?7, 1)",
                    params![task.id, spec.role, spec.description, dumps(&spec.payload)?, stage, position, dependency],
                )?;
                let id = tx.last_insert_rowid();
                last = Some(id);
                let mut event = Event::new(
                    "subtask_created",
                    json!({
                        "subtask_id": id, "stage": stage, "position": position,
                        "depends_on": dependency, "loop": loop_id,
                        "summary": format!("subtarefa {stage} criada ({position}/{})", specs.len()),
                    }),
                );
                event.role = Some(spec.role.into());
                insert_event(&tx, &task.id, &event)?;
            }
            advance_chain(&tx, &task.id, task.status)
        })?;
        tx.commit()?;
        Ok(warning)
    }

    pub(crate) fn current_stage(&self, task_id: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self.conn.query_row(
            "SELECT stage FROM subtasks WHERE task_id = ?1 AND status = 'RUNNING' ORDER BY position, id LIMIT 1",
            [task_id],
            |row| row.get(0),
        ).optional()?)
    }

    pub(crate) fn list_chain(&self, task_id: &str) -> Result<Vec<Value>> {
        Ok(chain_rows(&self.conn, task_id)?.into_iter().map(|row| json!({
            "id": row.id, "task_id": task_id, "stage": row.stage, "role": row.role,
            "description": row.description, "status": row.status, "position": row.position,
            "depends_on": row.depends_on, "attempt": row.attempt, "replaces_id": row.replaces_id,
            "started_at": row.started_at, "finished_at": row.finished_at,
            "agent_run_id": row.run, "payload": row.payload,
        })).collect())
    }

    /// Leitura do estado, gravação e evento na mesma transação: um cancelamento
    /// concorrente ganha ou perde por inteiro, sem evento de transição que não houve.
    pub fn transition(
        &mut self,
        task: &mut TaskRecord,
        to: TaskState,
        note: TransitionNote<'_>,
    ) -> Result<()> {
        for warning in self.transition_with_chain_warnings(task, to, note)? {
            eprintln!("{warning}");
        }
        Ok(())
    }

    pub(crate) fn transition_with_chain_warnings(
        &mut self,
        task: &mut TaskRecord,
        to: TaskState,
        note: TransitionNote<'_>,
    ) -> Result<Vec<String>> {
        let tx = self.write()?;
        let mut warnings = Vec::new();
        let next = transition_inner(&tx, task, to, note, &mut warnings)?;
        tx.commit()?;
        *task = next;
        Ok(warnings)
    }

    /// Registra a chegada e, quando necessário, coloca a tarefa na fila na mesma transação.
    pub fn register(&mut self, task: &TaskRecord, when_busy: WhenBusy) -> Result<Registration> {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            match self.try_register(task, when_busy) {
                Err(Error::WorkspaceFinishing { .. }) if std::time::Instant::now() < deadline => {
                    // try_register já encerrou a transação; o dono pode terminar de gravar.
                    std::thread::sleep(Duration::from_millis(50));
                }
                result => return result,
            }
        }
    }

    fn try_register(&mut self, task: &TaskRecord, when_busy: WhenBusy) -> Result<Registration> {
        let tx = self.write()?;
        let cutoff = adoption_cutoff();
        adopt_orphans(&tx, &task.project_path, &task.id, &cutoff)?;
        let queue = AdmissionQueue::read(
            &tx,
            &task.project_path,
            &cutoff,
            project_limit(&task.project_path)?,
        )?;
        let wait = queue.wait_for(task, false);
        let wait_reason = wait.as_ref().map(|wait| wait.reason);
        let front = wait.map(|wait| wait.front);
        let global_limit = match when_busy {
            WhenBusy::GlobalLimit(limit) if front.is_none() => Some(limit),
            _ => None,
        };
        if when_busy == WhenBusy::Refuse
            && let Some(front) = front
        {
            return Err(front.refusal());
        }
        end_abandoned_tasks(&tx, &queue.abandoned)?;
        insert_new(&tx, task)?;
        let registration = if front.is_some() || global_limit.is_some() {
            let position = queue.position(&tx, task)?;
            let blocked_by = front.as_ref().map(|blocker| blocker.id.as_str());
            let (reason, marker, summary) = if let Some(limit) = global_limit {
                (
                    "global_limit",
                    format!("global_limit:{limit}|pos={position}"),
                    format!("QUEUED global_limit={limit} pos={position}"),
                )
            } else {
                let id = blocked_by.expect("workspace blocker");
                (
                    "workspace_busy",
                    format!("queued_behind:{id}|pos={position}"),
                    format!("QUEUED behind {id} pos={position}"),
                )
            };
            let mut task = task.clone();
            task.error = Some(marker);
            let note = TransitionNote {
                agent: Some("runtime"),
                ..TransitionNote::new(reason)
            };
            transition(&tx, &mut task, TaskState::Queued, note)?;
            let mut event = Event::new(
                "task_queued",
                json!({
                    "to": TaskState::Queued,
                    "summary": summary,
                    "blocked_by": blocked_by,
                    "queue_position": position,
                    "reason": reason,
                    "wait_reason": wait_reason.or(global_limit.map(|_| "global_limit")),
                }),
            );
            event.agent = Some("runtime".into());
            insert_event(&tx, &task.id, &event)?;
            Registration::Queued(QueuePlace {
                position,
                front,
                global_limit,
                wait_reason: wait_reason.or(global_limit.map(|_| "global_limit")),
            })
        } else {
            Registration::Ready
        };
        tx.commit()?;
        discard_abandoned(&task.project_path, &queue.abandoned);
        Ok(registration)
    }

    /// Ocupa o projeto e leva a tarefa a ANALYZING numa transação de escrita.
    pub fn admit(&mut self, task: &mut TaskRecord, note: TransitionNote<'_>) -> Result<()> {
        let tx = self.write()?;
        let current = get_task(&tx, &task.id)?;
        if let Some(current) = &current
            && current.status.is_terminal()
        {
            return Err(Error::AlreadyTerminal {
                id: current.id.clone(),
                status: current.status,
                ignored: TaskState::Analyzing,
                reason: note.reason.to_owned(),
            });
        }
        let cutoff = adoption_cutoff();
        adopt_orphans(&tx, &task.project_path, &task.id, &cutoff)?;
        let queue = AdmissionQueue::read(
            &tx,
            &task.project_path,
            &cutoff,
            project_limit(&task.project_path)?,
        )?;
        let bypass_queue = current
            .as_ref()
            .is_some_and(|t| t.status.is_active() && !resume_pending(t));
        if let Some(wait) = queue.wait_for(task, bypass_queue) {
            return Err(wait.front.refusal());
        }
        let abandoned: Vec<_> = queue
            .abandoned
            .into_iter()
            .filter(|id| id != &task.id)
            .collect();
        end_abandoned_tasks(&tx, &abandoned)?;
        if let Some(current) = current {
            if current.status == TaskState::Queued {
                task.error = None;
                task.analysis = current.analysis;
                if let Some(Value::Object(analysis)) = &mut task.analysis {
                    analysis.remove(QUEUE_LAUNCH_AT);
                }
                tx.execute("UPDATE tasks SET error = NULL WHERE id = ?1", [&task.id])?;
            }
        } else {
            insert_new(&tx, task)?;
        }
        if let Some(Value::Object(analysis)) = &mut task.analysis {
            analysis.remove(QUEUE_LAUNCH_AT);
            analysis.remove(RESUME_PENDING);
        }
        let next = transition(&tx, task, TaskState::Analyzing, note)?;
        tx.commit()?;
        discard_abandoned(&task.project_path, &abandoned);
        *task = next;
        Ok(())
    }

    /// Diagnóstico sem escrita: próxima tarefa elegível à reserva de início.
    pub(crate) fn next_pending_if_idle(
        &self,
        project: &str,
        ignore: &str,
    ) -> Result<Option<String>> {
        let tx = self.conn.unchecked_transaction()?;
        let queue = AdmissionQueue::read(
            &tx,
            project,
            &adoption_cutoff(),
            project_limit(project).unwrap_or(1),
        )?;
        Ok(queue.next(project, ignore).map(|task| task.id))
    }

    pub(crate) fn ready_task_ids(&self, project: &str) -> Result<Vec<String>> {
        let tx = self.conn.unchecked_transaction()?;
        let queue = AdmissionQueue::read(
            &tx,
            project,
            &adoption_cutoff(),
            project_limit(project).unwrap_or(1),
        )?;
        let mut ids = Vec::new();
        queue.visit(None, |task, ready| {
            if ready && checkpoint::lock_state(Path::new(project), &task.id) != LockState::Held {
                ids.push(task.id.clone());
            }
            false
        });
        Ok(ids)
    }

    pub fn queue_place(&self, id: &str) -> Result<Option<QueuePlace>> {
        let tx = self.conn.unchecked_transaction()?;
        let task = get_task(&tx, id)?.ok_or_else(|| Error::TaskNotFound(id.to_owned()))?;
        if task.status != TaskState::Queued && !resume_pending(&task) {
            return Ok(None);
        }
        let queue = AdmissionQueue::read(
            &tx,
            &task.project_path,
            &adoption_cutoff(),
            project_limit(&task.project_path).unwrap_or(1),
        )?;
        if !queue.candidates.iter().any(|other| other.id == id) {
            return Ok(None);
        }
        let position = queue.position(&tx, &task)?;
        let wait = queue.wait_for(&task, false);
        drop(tx);
        let global_limit = if wait.is_none() {
            crate::server::queue_owner(Path::new(&task.project_path))
                .filter(|owner| owner.manages_queue)
                .and_then(|owner| {
                    let limit = owner.global_limit?;
                    let running = owner
                        .projects
                        .iter()
                        .filter_map(|root| {
                            let repo = Self::open_read_only_with_timeout(
                                &crate::workspace::database_path(root),
                                Duration::from_millis(50),
                            )
                            .ok()??;
                            repo.activity(&root.to_string_lossy())
                                .ok()
                                .map(|(running, _, _, _)| running)
                        })
                        .sum::<usize>();
                    (running >= limit).then_some(limit)
                })
        } else {
            None
        };
        Ok(Some(QueuePlace {
            position,
            wait_reason: wait
                .as_ref()
                .map(|wait| wait.reason)
                .or(global_limit.map(|_| "global_limit")),
            front: wait.map(|wait| wait.front),
            global_limit,
        }))
    }

    /// Reserva a próxima tarefa elegível sem tirá-la da fila antes de `admit`.
    pub fn claim_next(&mut self, project: &str, ignore: &str) -> Result<Option<TaskRecord>> {
        self.claim_eligible(project, ignore, None)
    }

    pub(crate) fn claim_eligible(
        &mut self,
        project: &str,
        ignore: &str,
        selected: Option<&str>,
    ) -> Result<Option<TaskRecord>> {
        let tx = self.write()?;
        let cutoff = adoption_cutoff();
        adopt_orphans(&tx, project, ignore, &cutoff)?;
        let queue = AdmissionQueue::read(&tx, project, &cutoff, project_limit(project)?)?;
        end_abandoned_tasks(&tx, &queue.abandoned)?;
        let mut next = queue.select_ready(project, ignore, selected);
        if let Some(task) = &mut next {
            let mut analysis = task
                .analysis
                .take()
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({}));
            analysis[QUEUE_LAUNCH_AT] = Utc::now().timestamp().into();
            tx.execute(
                "UPDATE tasks SET analysis_json = ?2 WHERE id = ?1",
                params![task.id, dumps(&analysis)?],
            )?;
            task.analysis = Some(analysis);
        }
        tx.commit()?;
        discard_abandoned(project, &queue.abandoned);
        Ok(next)
    }

    /// Devolve uma tentativa de início que perdeu a vez, sem perder a ordem de chegada.
    pub fn defer_start(&mut self, id: &str) -> Result<()> {
        let tx = self.write()?;
        let mut task = get_task(&tx, id)?.ok_or_else(|| Error::TaskNotFound(id.to_owned()))?;
        let limit = project_limit(&task.project_path)?;
        if task.status == TaskState::Queued || task.status == TaskState::Received || answered(&task)
        {
            let queue = AdmissionQueue::read(&tx, &task.project_path, &adoption_cutoff(), limit)?;
            let wait = queue.wait_for(&task, answered(&task) && !resume_pending(&task));
            let by = wait.as_ref().map(|wait| wait.front.id.as_str());
            let wait_reason = wait.as_ref().map(|wait| wait.reason);
            let position = queue.position(&tx, &task)?;
            if task.status == TaskState::Received {
                task.error = by.map(|by| format!("queued_behind:{by}|pos={position}"));
                task = transition(
                    &tx,
                    &mut task,
                    TaskState::Queued,
                    TransitionNote::new("workspace_busy"),
                )?;
            } else {
                let mut analysis = task
                    .analysis
                    .take()
                    .filter(Value::is_object)
                    .unwrap_or_else(|| json!({}));
                analysis.as_object_mut().unwrap().remove(QUEUE_LAUNCH_AT);
                if task.status == TaskState::WaitingForUser {
                    analysis[RESUME_PENDING] = Utc::now().timestamp().into();
                }
                tx.execute(
                    "UPDATE tasks SET analysis_json = ?2 WHERE id = ?1",
                    params![id, dumps(&analysis)?],
                )?;
            }
            let mut event = Event::new(
                "task_queued",
                json!({
                    "to": task.status, "summary": format!("Na fila: posição {position}"),
                    "blocked_by": by, "queue_position": position, "reason": "workspace_busy",
                    "wait_reason": wait_reason,
                }),
            );
            event.agent = Some("runtime".into());
            insert_event(&tx, id, &event)?;
        }
        Ok(tx.commit()?)
    }

    /// Cancela se a task ainda não terminou.
    pub fn cancel(&mut self, id: &str, reason: &str) -> Result<TaskRecord> {
        let tx = self.write()?;
        let done = cancel_task(&tx, id, reason);
        match done {
            Ok(task) => {
                tx.commit()?;
                Ok(task)
            }
            Err(Error::AlreadyTerminal { .. }) => {
                drop(tx);
                self.require(id)
            }
            Err(error) => Err(error),
        }
    }

    /// Anota o pedido de cancelamento sem sobrescrever dados gravados pelo executor.
    pub(crate) fn record_cancel_request(&mut self, id: &str, reason: &str) -> Result<TaskRecord> {
        let tx = self.write()?;
        let task = get_task(&tx, id)?.ok_or_else(|| Error::TaskNotFound(id.to_owned()))?;
        let error = match task.error.as_deref() {
            None | Some("") => reason.to_owned(),
            Some(error) if !error.contains(reason) => format!("{error} | cancel: {reason}"),
            Some(error) => error.to_owned(),
        };
        tx.execute(
            "UPDATE tasks SET cancel_requested = 1, error = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, error, db_now()],
        )?;
        let updated = get_task(&tx, id)?.ok_or_else(|| Error::TaskNotFound(id.to_owned()))?;
        tx.commit()?;
        Ok(updated)
    }

    pub(crate) fn end_abandoned(&mut self, id: &str, reason: &str) -> Result<TaskRecord> {
        let tx = self.write()?;
        let task = end_abandoned(&tx, id, reason)?;
        tx.commit()?;
        Ok(task)
    }

    pub(crate) fn add_finished(&mut self, task: &TaskRecord, run: &AgentRun<'_>) -> Result<()> {
        if !task.status.is_terminal() {
            return Err(Error::Usage(
                "o registro de delegação precisa estar em estado final".into(),
            ));
        }
        let tx = self.write()?;
        insert_new(&tx, task)?;
        Self::insert_agent_run(&tx, &task.id, run)?;
        let mut event = Event::new(
            "delegate_finished",
            json!({
                "status": task.status, "validated": false,
                "summary": "Delegação encerrada; opinião de um modelo, não uma tarefa validada."
            }),
        );
        event.role = Some(run.role.into());
        event.agent = Some(run.agent.into());
        insert_event(&tx, &task.id, &event)?;
        Ok(tx.commit()?)
    }

    pub(crate) fn fail_running_subtasks(
        &mut self,
        task_id: &str,
        error: &str,
    ) -> Result<Option<String>> {
        let tx = self.write()?;
        let warning = chain_savepoint(&tx, || {
            let now = now_iso();
            for row in chain_rows(&tx, task_id)? {
                if row.status == "RUNNING" {
                    fail_chain_row(&tx, task_id, &row, &now, error)?;
                }
            }
            Ok(())
        })?;
        tx.commit()?;
        Ok(warning)
    }

    pub(crate) fn begin_chain_agent_runs(
        &mut self,
        task_id: &str,
        role: &str,
        agent: &str,
        model: &str,
        cwd: &str,
        started_at: &str,
    ) -> Result<(Vec<i64>, Option<String>)> {
        let tx = self.write()?;
        let mut ids = Vec::new();
        let warning = chain_savepoint(&tx, || {
            let Some(task) = get_task(&tx, task_id)? else {
                return Ok(());
            };
            if task.status.is_terminal() {
                return Ok(());
            }
            let running = |rows: Vec<ChainRow>| {
                rows.into_iter()
                    .filter(|row| row.status == "RUNNING")
                    .collect::<Vec<_>>()
            };
            let mut group = running(chain_rows(&tx, task_id)?);
            let mut claimed = false;
            for row in &group {
                claimed |= tx
                    .query_row(
                        "SELECT agent <> 'runtime' FROM agent_runs WHERE id = ?1",
                        [row.run],
                        |r| r.get::<_, bool>(0),
                    )
                    .optional()?
                    .unwrap_or(false);
            }
            if claimed {
                let now = now_iso();
                for row in &group {
                    let error = format!("nova tentativa do estágio {}", row.stage);
                    fail_chain_row(&tx, task_id, row, &now, &error)?;
                }
                advance_chain(&tx, task_id, task.status)?;
                group = running(chain_rows(&tx, task_id)?);
            }
            for row in group {
                let id = row.run.ok_or_else(|| {
                    Error::Usage(format!("subtarefa {} sem execução vinculada", row.id))
                })?;
                if tx.execute(
                    "UPDATE agent_runs SET role = ?2, agent = ?3, model = ?4, command_json = '[]', cwd = ?5, started_at = ?6 WHERE id = ?1 AND agent = 'runtime' AND finished_at IS NULL",
                    params![id, role, agent, model, cwd, started_at],
                )? != 1 {
                    return Err(Error::Usage(format!("execução {id} indisponível para a subtarefa {}", row.id)));
                }
                ids.push(id);
            }
            Ok(())
        })?;
        tx.commit()?;
        if warning.is_some() {
            ids.clear();
        }
        Ok((ids, warning))
    }

    pub(crate) fn finish_chain_agent_runs(
        &mut self,
        task_id: &str,
        ids: &[i64],
        run: &AgentRun<'_>,
    ) -> Result<()> {
        if ids.is_empty() {
            return self.add_agent_run(task_id, run);
        }
        let tx = self.write()?;
        let now = now_iso();
        let changed = dumps(run.changed_files)?;
        for id in ids {
            tx.execute(
                "UPDATE agent_runs SET model = ?2, finished_at = ?3, exit_code = ?4, timed_out = ?5, stdout = ?6, stderr = ?7, status = ?8, changed_files_json = ?9 WHERE id = ?1 AND finished_at IS NULL",
                params![id, run.model, now, i64::from(run.error.is_some()), i64::from(run.timed_out), run.text, run.error.unwrap_or_default(), run.status, changed],
            )?;
        }
        Ok(tx.commit()?)
    }

    pub fn add_agent_run(&mut self, task_id: &str, run: &AgentRun<'_>) -> Result<()> {
        Self::insert_agent_run(&self.conn, task_id, run)
    }

    fn insert_agent_run(conn: &Connection, task_id: &str, run: &AgentRun<'_>) -> Result<()> {
        conn.execute(
            "INSERT INTO agent_runs (task_id, role, agent, model, command_json, cwd, started_at, \
             finished_at, exit_code, timed_out, stdout, stderr, status, changed_files_json) \
             VALUES (?1, ?2, ?3, ?4, '[]', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                task_id,
                run.role,
                run.agent,
                run.model,
                run.cwd,
                run.started_at,
                now_iso(),
                i64::from(run.error.is_some()),
                i64::from(run.timed_out),
                run.text,
                run.error.unwrap_or_default(),
                run.status,
                dumps(run.changed_files)?,
            ],
        )?;
        Ok(())
    }

    /// `phase` marca as execuções anteriores à tarefa, como o Python faz.
    pub fn add_test_run(&mut self, task_id: &str, run: &TestRun, phase: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO test_runs (task_id, command, category, exit_code, duration_s, stdout, \
             stderr, status, discovery_source, failure_kind) \
             VALUES (?1, ?2, 'unit', ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                task_id,
                run.command,
                run.exit_code,
                run.duration_s,
                run.stdout,
                run.stderr,
                run.status,
                format!("{phase}{}", run.discovery_source),
                run.failure_kind,
            ],
        )?;
        Ok(())
    }

    pub fn add_validation(&mut self, task_id: &str, iteration: i64, v: &Verdict) -> Result<()> {
        let tx = self.write()?;
        tx.execute(
            "INSERT INTO validation_rounds (task_id, iteration, status, score, payload_json) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![task_id, iteration, v.status(), v.score, dumps(v)?],
        )?;
        for issue in &v.blocking_issues {
            tx.execute(
                "INSERT INTO validation_issues (task_id, issue_id, severity, description, resolved) \
                 VALUES (?1, ?2, 'blocking', ?3, 0)",
                params![task_id, issue.id, issue.description],
            )?;
        }
        Ok(tx.commit()?)
    }

    pub fn was_rejected(&self, task_id: &str) -> Result<bool> {
        let last: Option<String> = self
            .conn
            .query_row(
                "SELECT status FROM validation_rounds WHERE task_id = ?1 ORDER BY id DESC LIMIT 1",
                [task_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(last.as_deref() == Some("rejected"))
    }

    pub fn add_iteration(
        &mut self,
        task: &TaskRecord,
        score: f64,
        action: &str,
        notes: &Value,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO task_iterations (task_id, iteration, score, status, notes_json) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![task.id, task.iteration, score, action, dumps(notes)?],
        )?;
        Ok(())
    }

    pub fn add_routing(&mut self, task_id: &str, strategy: &str, decision: &Value) -> Result<()> {
        self.conn.execute(
            "INSERT INTO routing_decisions (task_id, strategy, decision_json) VALUES (?1, ?2, ?3)",
            params![task_id, strategy, dumps(decision)?],
        )?;
        Ok(())
    }

    pub fn add_documentation(&mut self, task_id: &str, review: &Review) -> Result<()> {
        self.conn.execute(
            "INSERT INTO documentation_updates (task_id, required, reason, files_updated_json, \
             files_reviewed_json, validation, payload_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                task_id,
                i64::from(review.required),
                review.reason,
                dumps(&review.files_updated)?,
                dumps(&review.files_reviewed)?,
                review.validation,
                dumps(review)?,
            ],
        )?;
        Ok(())
    }

    /// Registro da task para as próximas e o placar da estratégia.
    pub fn add_episode(&mut self, task: &TaskRecord, strategy: &str) -> Result<()> {
        let success = task.status == TaskState::Completed;
        let prompt: String = task.prompt.chars().take(300).collect();
        let content = format!(
            "task={} status={} success={} type={} prompt={prompt}",
            task.id,
            task.status,
            if success { "True" } else { "False" },
            task.task_type,
        );
        let meta = json!({
            "status": task.status, "score": task.last_score,
            "documentation": task.documentation_review,
        });
        let tx = self.write()?;
        let inserted = tx.execute(
            "INSERT INTO memories (task_id, kind, content, meta_json, created_at) \
             SELECT ?1, 'episode', ?2, ?3, ?4 WHERE NOT EXISTS \
             (SELECT 1 FROM memories WHERE task_id = ?1 AND kind = 'episode')",
            params![task.id, content, dumps(&meta)?, db_now()],
        )?;
        if inserted == 0 {
            return Ok(tx.commit()?);
        }
        tx.execute(
            "INSERT INTO strategy_performance (strategy, runs, successes, failures, avg_score) \
             VALUES (?1, 0, 0, 0, 0.0) ON CONFLICT (strategy) DO NOTHING",
            [strategy],
        )?;
        tx.execute(
            "UPDATE strategy_performance SET runs = runs + 1, successes = successes + ?2, \
             failures = failures + 1 - ?2, \
             avg_score = avg_score + coalesce((?3 - avg_score) / (runs + 1), 0) \
             WHERE strategy = ?1",
            params![strategy, i64::from(success), task.last_score],
        )?;
        Ok(tx.commit()?)
    }

    pub fn save_learning(
        &mut self,
        id: &str,
        digest: &str,
        learning: Option<&crate::learnings::Learning>,
    ) -> Result<TaskRecord> {
        let tx = self.write()?;
        let mut task = get_task(&tx, id)?.ok_or_else(|| Error::TaskNotFound(id.into()))?;
        let mut analysis = task
            .analysis
            .take()
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default();
        analysis.insert("session_digest".into(), json!(digest));
        task.analysis = Some(Value::Object(analysis));
        tx.execute(
            "UPDATE tasks SET analysis_json = ?2 WHERE id = ?1",
            params![id, dumps(&task.analysis)?],
        )?;
        if let Some(learning) = learning {
            let mut meta = serde_json::to_value(learning)?;
            meta["session_digest"] = json!(digest);
            let content = learning.content();
            let meta = dumps(&meta)?;
            let updated = tx.execute(
                "UPDATE memories SET content = ?2, meta_json = ?3 WHERE id = \
                 (SELECT max(id) FROM memories WHERE task_id = ?1 AND kind = 'learning')",
                params![id, content, meta],
            )?;
            if updated == 0 {
                tx.execute(
                    "INSERT INTO memories (task_id, kind, content, meta_json, created_at) \
                     VALUES (?1, 'learning', ?2, ?3, ?4)",
                    params![id, content, meta, db_now()],
                )?;
            }
        }
        tx.commit()?;
        Ok(task)
    }

    pub(crate) fn learning_roles(
        &self,
        id: &str,
    ) -> Result<std::collections::BTreeMap<String, String>> {
        let mut stmt = self.conn.prepare(
            "SELECT role, model, status FROM agent_runs WHERE task_id = ?1 \
             AND agent <> 'runtime' AND model IS NOT NULL \
             AND status IN ('completed', 'failed') ORDER BY rowid",
        )?;
        let rows = stmt.query_map([id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut roles = std::collections::BTreeMap::new();
        let mut completed = BTreeSet::new();
        let mut failed = BTreeSet::new();
        for row in rows {
            let (role, model, status) = row?;
            if status == "completed" {
                completed.insert((role.clone(), model.clone()));
                roles.insert(role, model);
            } else {
                failed.insert((role, model));
            }
        }
        for (role, model) in failed.difference(&completed) {
            let entry = roles.entry(role.clone()).or_insert_with(String::new);
            if !entry.is_empty() {
                entry.push_str(", ");
            }
            entry.push_str(model);
            entry.push_str(" (falhou)");
        }
        Ok(roles)
    }

    /// Memórias com mais palavras em comum com o pedido, entre as 100 mais recentes.
    pub fn search_memories(&self, query: &str, limit: usize) -> Result<Vec<String>> {
        Ok(self
            .ranked_memories(
                query,
                &["learning".into(), "episode".into()],
                limit,
                true,
                false,
            )?
            .into_iter()
            .map(|(_, _, content)| content)
            .collect())
    }

    pub(crate) fn context_memories(&self, query: &str, limit: usize) -> Result<Vec<String>> {
        Ok(self
            .ranked_memories(
                query,
                &["learning".into(), "episode".into()],
                limit,
                true,
                true,
            )?
            .into_iter()
            .map(|(_, _, content)| content)
            .collect())
    }

    pub(crate) fn memory_matches(
        &self,
        query: &str,
        types: &[String],
        limit: usize,
    ) -> Result<Vec<(String, Option<String>, String)>> {
        self.ranked_memories(query, types, limit, false, false)
    }

    fn ranked_memories(
        &self,
        query: &str,
        types: &[String],
        limit: usize,
        context: bool,
        prioritize_blockers: bool,
    ) -> Result<Vec<(String, Option<String>, String)>> {
        let words = |text: &str| {
            // Preserve standalone uses such as `PDF`, but not the suffix of `report.pdf`.
            let mut normalized = String::new();
            for path in crate::guidance::path_tokens(text) {
                let basename = path.rsplit(['/', '\\']).next().unwrap_or(path);
                let stem = basename.rsplit_once('.').filter(|(stem, ext)| {
                    !stem.is_empty() && !ext.is_empty() && ext.chars().all(char::is_alphanumeric)
                });
                normalized.push_str(if let Some((stem, _)) = stem {
                    &path[..path.len() - basename.len() + stem.len()]
                } else {
                    path
                });
                normalized.push(' ');
            }
            crate::guidance::words(&normalized)
                .into_iter()
                .filter(|word| word != "src" && !crate::guidance::generic_request_verb(word))
                .collect::<BTreeSet<_>>()
        };
        let query = words(query);
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT m.kind, m.task_id, m.content, m.meta_json FROM memories m \
             WHERE (?1 = '[]' OR m.kind IN (SELECT value FROM json_each(?1))) \
             AND (NOT ?2 OR m.kind <> 'episode' OR NOT EXISTS (\
                 SELECT 1 FROM memories l WHERE l.task_id = m.task_id AND l.kind = 'learning'\
             )) ORDER BY m.id DESC LIMIT 100",
        )?;
        let contents = stmt
            .query_map(params![dumps(types)?, context], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut scored: Vec<_> = contents
            .into_iter()
            .filter_map(|(kind, id, content, raw_meta)| {
                let meta: Value = raw_meta
                    .as_deref()
                    .and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or(Value::Null);
                let mut terms = id.as_deref().map_or_else(BTreeSet::new, words);
                if kind == "learning"
                    && let Some(objective) = meta["objective"].as_str()
                {
                    terms.extend(words(objective));
                    for key in ["files_touched", "blockers"] {
                        for item in meta[key]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                        {
                            terms.extend(words(item));
                        }
                    }
                } else {
                    let text = if kind == "episode" {
                        content
                            .split_once(" prompt=")
                            .map_or(content.as_str(), |(_, prompt)| prompt)
                    } else {
                        &content
                    };
                    terms.extend(words(text));
                }
                let hits = query.intersection(&terms).count();
                if hits == 0 {
                    return None;
                }
                let content = if context && kind == "learning" {
                    meta["session_digest"]
                        .as_str()
                        .map_or(content, str::to_owned)
                } else {
                    content
                };
                let content = if prioritize_blockers && kind == "learning" {
                    let blockers: Vec<_> = meta["blockers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .filter(|text| !text.trim().is_empty())
                        .take(5)
                        .collect();
                    if blockers.is_empty() {
                        content
                    } else {
                        let budget = 580 / blockers.len();
                        let blockers = blockers
                            .into_iter()
                            .map(|text| {
                                let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
                                line[..line.floor_char_boundary(budget)].to_owned()
                            })
                            .collect::<Vec<_>>()
                            .join(" | ");
                        let mut lines: Vec<_> = content
                            .lines()
                            .filter(|line| !line.starts_with("blockers: "))
                            .map(str::to_owned)
                            .collect();
                        let index = lines
                            .iter()
                            .position(|line| {
                                line.starts_with("status:") || line.starts_with("status=")
                            })
                            .map_or(0, |index| index + 1);
                        lines.insert(index, format!("blockers: {blockers}"));
                        lines.join("\n")
                    }
                } else {
                    content
                };
                Some((hits, (kind, id, content)))
            })
            .collect();
        scored.sort_by_key(|(hits, _)| std::cmp::Reverse(*hits));
        Ok(scored
            .into_iter()
            .take(limit)
            .map(|(_, item)| item)
            .collect())
    }

    pub fn add_event(&mut self, task_id: &str, event: &Event) -> Result<()> {
        let tx = self.write()?;
        insert_event(&tx, task_id, event)?;
        Ok(tx.commit()?)
    }

    /// Grava o sinal periódico só enquanto a tarefa executa. A conferência e a gravação são uma
    /// transação só: um sinal nunca vem depois do fim, de uma pergunta ou de uma parada.
    pub(crate) fn add_signal(&mut self, task_id: &str, event: &Event) -> Result<()> {
        let tx = self.write()?;
        let running = get_task(&tx, task_id)?.is_some_and(|task| {
            !task.status.is_terminal()
                && task.status != TaskState::WaitingForUser
                && checkpoint::paused(&task).is_none()
        });
        if running {
            insert_event(&tx, task_id, event)?;
            tx.commit()?;
        }
        Ok(())
    }

    #[cfg(test)]
    fn assert_signal_blocked_in_non_running_states() {
        let dir = tempfile::tempdir().unwrap();
        let mut repo = Self::open(&dir.path().join("tasks.db")).unwrap();
        let event = Event::new("loop_progress", json!({}));
        for (state, paused) in TaskState::ALL
            .iter()
            .copied()
            .filter(|s| s.is_terminal() || *s == TaskState::WaitingForUser)
            .map(|s| (s, false))
            .chain([(TaskState::Executing, true), (TaskState::Executing, false)])
        {
            let mut task = TaskRecord::new("x", &dir.path().to_string_lossy());
            task.status = state;
            if paused {
                task.analysis = Some(json!({"ai_host_paused": {}}));
            }
            repo.create(&task).unwrap();
            let before = repo.list_events(&task.id).unwrap().len();
            repo.add_signal(&task.id, &event).unwrap();
            let after = repo.list_events(&task.id).unwrap();
            assert_eq!(
                after.len() - before,
                usize::from(state == TaskState::Executing && !paused),
                "{state}, parada={paused}"
            );
        }
    }

    pub fn list_events(&self, task_id: &str) -> Result<Vec<StoredEvent>> {
        self.select_events("WHERE task_id = ?1 ORDER BY sequence", [task_id])
    }

    pub(crate) fn workspace_events(&self, workspace: &str, since: i64) -> Result<Vec<StoredEvent>> {
        self.select_events(
            "WHERE workspace_id = ?1 AND sequence > ?2 ORDER BY sequence LIMIT 500",
            params![workspace, since],
        )
    }

    pub(crate) fn event_page(
        &self,
        task_id: &str,
        since: i64,
        limit: usize,
    ) -> Result<Vec<StoredEvent>> {
        self.select_events(
            "WHERE task_id = ?1 AND sequence > ?2 ORDER BY sequence LIMIT ?3",
            params![task_id, since, i64::try_from(limit).unwrap_or(i64::MAX)],
        )
    }

    /// Transições da janela de uma suíte, sem o limite de paginação do servidor.
    pub(crate) fn suite_state_changes(
        &self,
        project: &str,
        after: i64,
    ) -> Result<Vec<StoredEvent>> {
        self.select_events(
            "WHERE workspace_id = ?1 AND sequence > ?2 AND type = 'state_changed' ORDER BY sequence",
            params![workspace_id(project), after],
        )
    }

    /// A posição do último evento de um projeto, para delimitar a janela de uma suíte.
    pub(crate) fn workspace_sequence(&self, project: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT coalesce(max(sequence), 0) FROM task_events WHERE workspace_id = ?1",
            [workspace_id(project)],
            |row| row.get(0),
        )?)
    }

    /// A posição do último evento, sem ler o conteúdo de nenhum. 0 se não há eventos.
    pub(crate) fn last_sequence(&self, task_id: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT coalesce(max(sequence), 0) FROM task_events WHERE task_id = ?1",
            [task_id],
            |r| r.get(0),
        )?)
    }

    /// O último evento de um tipo, sem ler os demais.
    pub(crate) fn last_event(&self, task_id: &str, kind: &str) -> Result<Option<StoredEvent>> {
        let found = self.select_events(
            "WHERE task_id = ?1 AND type = ?2 ORDER BY id DESC LIMIT 1",
            [task_id, kind],
        )?;
        Ok(found.into_iter().next())
    }

    /// Seleciona os eventos usados pelo status em uma única leitura do banco.
    /// `id` cresce junto com `sequence` e já vem ordenado no índice de `task_id`: a busca do fim
    /// para o começo para no primeiro achado, sem ordenar todos os eventos da tarefa.
    pub(crate) fn status_events(&self, task_id: &str) -> Result<Vec<StoredEvent>> {
        self.select_events(
            "WHERE id IN ( \
                 SELECT id FROM (SELECT id FROM task_events \
                     WHERE task_id = ?1 ORDER BY id DESC LIMIT 1) \
                 UNION ALL \
                 SELECT id FROM (SELECT id FROM task_events WHERE task_id = ?1 \
                     AND type IN ('agent_started', 'agent_completed') ORDER BY id DESC LIMIT 1) \
                 UNION ALL \
                 SELECT id FROM (SELECT id FROM task_events WHERE task_id = ?1 \
                     AND type IN ('test_started', 'test_completed', 'test_waiting') ORDER BY id DESC LIMIT 1) \
                 UNION ALL \
                 SELECT id FROM (SELECT id FROM task_events WHERE task_id = ?1 \
                     AND type = 'state_changed' ORDER BY id DESC LIMIT 1) \
                 UNION ALL \
                 SELECT id FROM (SELECT id FROM task_events WHERE task_id = ?1 \
                     AND type = 'loop_progress' ORDER BY id DESC LIMIT 1) \
                 UNION ALL \
                 SELECT id FROM (SELECT id FROM task_events WHERE task_id = ?1 \
                     AND type = 'scope_violation' ORDER BY id DESC LIMIT 1) \
                 UNION ALL \
                 SELECT id FROM (SELECT id FROM task_events WHERE task_id = ?1 \
                     AND type <> 'loop_progress' AND type NOT GLOB 'subtask_*' ORDER BY id DESC LIMIT 40) \
             ) ORDER BY sequence",
            [task_id],
        )
    }

    fn select_events(&self, tail: &str, args: impl rusqlite::Params) -> Result<Vec<StoredEvent>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT event_id, sequence, workspace_id, session_id, run_id, task_id, agent_run_id, \
             timestamp, type, role, agent, data_json FROM task_events {tail}",
        ))?;
        let rows = stmt.query_map(args, |r| {
            Ok(StoredEvent {
                id: r.get(0)?,
                sequence: r.get(1)?,
                workspace_id: r.get(2)?,
                session_id: r.get(3)?,
                run_id: r.get(4)?,
                task_id: r.get(5)?,
                agent_run_id: r.get(6)?,
                timestamp: r.get(7)?,
                kind: r.get(8)?,
                role: r.get(9)?,
                agent: r.get(10)?,
                data: from_json(r, 11)?.unwrap_or_else(|| json!({})),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_artifact(&mut self, task_id: &str, artifact: &Artifact) -> Result<()> {
        self.conn.execute(
            "INSERT INTO artifacts (task_id, kind, path, meta_json) VALUES (?1, ?2, ?3, ?4)",
            params![
                task_id,
                artifact.kind,
                artifact.path,
                dumps(&artifact.meta)?
            ],
        )?;
        Ok(())
    }

    pub fn list_artifacts(&self, task_id: &str) -> Result<Vec<Artifact>> {
        let mut stmt = self.conn.prepare(
            "SELECT kind, path, meta_json FROM artifacts WHERE task_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([task_id], |r| {
            Ok(Artifact {
                kind: r.get(0)?,
                path: r.get(1)?,
                meta: from_json(r, 2)?.unwrap_or_else(|| json!({})),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn write(&mut self) -> Result<Transaction<'_>> {
        // IMMEDIATE pega a vez de escritor antes da leitura, então ninguém grava no meio.
        Ok(self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }
}

/// A 0.4.87 mudou a identidade dos eventos e a 0.4.88, as subtarefas. Quem converte um banco
/// antigo são as migrações do instalador; aqui ele é recusado antes de qualquer escrita.
fn check_schema(conn: &Connection, path: &Path) -> Result<()> {
    for (table, column) in [("task_events", "event_id"), ("subtasks", "stage")] {
        let (exists, current): (bool, bool) = conn.query_row(
            "SELECT count(*) > 0, coalesce(sum(name = ?2), 0) > 0 FROM pragma_table_info(?1)",
            [table, column],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if exists && !current {
            return Err(Error::OlderSchema(path.display().to_string()));
        }
    }
    Ok(())
}

fn from_json<T: DeserializeOwned>(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<T>> {
    match row.get::<_, Option<String>>(index)? {
        Some(text) if !text.is_empty() => serde_json::from_str(&text)
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(e))),
        _ => Ok(None),
    }
}

/// O SQLAlchemy grava `AAAA-MM-DD HH:MM:SS.ffffff` e o Python devolve em ISO.
fn iso_from_db(row: &Row<'_>, index: usize) -> rusqlite::Result<String> {
    Ok(match row.get::<_, Option<String>>(index)? {
        Some(s) => s
            .replacen(' ', "T", 1)
            .trim_end_matches(".000000")
            .to_owned(),
        None => now_iso(),
    })
}

fn db_now() -> String {
    Utc::now().format("%Y-%m-%d %H:%M:%S%.6f").to_string()
}

fn task_from_row(row: &Row<'_>) -> rusqlite::Result<TaskRecord> {
    let text = |i: usize, default: &str| -> rusqlite::Result<String> {
        Ok(row
            .get::<_, Option<String>>(i)?
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| default.to_owned()))
    };
    let status: String = row.get(10)?;
    Ok(TaskRecord {
        id: row.get(0)?,
        prompt: row.get(1)?,
        project_path: row.get(2)?,
        task_type: text(3, "implementation")?,
        languages: from_json(row, 4)?.unwrap_or_default(),
        risk: text(5, "medium")?,
        complexity: text(6, "medium")?,
        requirements: from_json(row, 7)?.unwrap_or_default(),
        acceptance_criteria: from_json(row, 8)?.unwrap_or_default(),
        constraints: from_json(row, 9)?.unwrap_or_default(),
        status: status.parse().map_err(|e: String| {
            rusqlite::Error::FromSqlConversionFailure(10, Type::Text, e.into())
        })?,
        plan: from_json(row, 11)?,
        analysis: from_json(row, 12)?,
        documentation_review: from_json(row, 13)?,
        iteration: row.get::<_, Option<i64>>(14)?.unwrap_or(0),
        last_score: row.get(15)?,
        cancel_requested: row.get::<_, Option<i64>>(16)?.unwrap_or(0) != 0,
        created_at: iso_from_db(row, 17)?,
        updated_at: iso_from_db(row, 18)?,
        error: row.get(19)?,
    })
}

fn get_task(conn: &Connection, id: &str) -> Result<Option<TaskRecord>> {
    Ok(conn
        .query_row(
            &format!("SELECT {TASK_COLUMNS} FROM tasks WHERE id = ?1"),
            [id],
            task_from_row,
        )
        .optional()?)
}

fn adoption_cutoff() -> String {
    (Utc::now() - chrono::TimeDelta::seconds(QUEUE_LEASE_SECONDS))
        .format("%Y-%m-%d %H:%M:%S%.6f")
        .to_string()
}

/// Adota na mesma transação que decide quem ocupa o projeto.
fn adopt_orphans(conn: &Connection, project: &str, ignore: &str, cutoff: &str) -> Result<()> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {TASK_COLUMNS} FROM tasks WHERE project_path = ?1 AND id <> ?2 \
         AND status = 'RECEIVED' AND cancel_requested = 0 \
         AND created_at < ?3 ORDER BY created_at, rowid"
    ))?;
    let candidates = stmt
        .query_map(params![project, ignore, cutoff], task_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for mut task in candidates {
        if checkpoint::lock_state(Path::new(project), &task.id) != LockState::Held {
            transition(
                conn,
                &mut task,
                TaskState::Queued,
                TransitionNote::new("orphan_adopted"),
            )?;
        }
    }
    Ok(())
}

fn queued_tasks(conn: &Connection, project: &str) -> Result<Vec<TaskRecord>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {TASK_COLUMNS} FROM tasks WHERE project_path = ?1 AND status = 'QUEUED' ORDER BY created_at, rowid"
    ))?;
    Ok(stmt
        .query_map([project], task_from_row)?
        .collect::<rusqlite::Result<_>>()?)
}

fn queued_blocker(task: &TaskRecord) -> QueueBlocker {
    QueueBlocker {
        id: task.id.clone(),
        status: task.status,
        reason: "queued",
    }
}

/// Uma reserva de lançamento ocupa uma vaga antes de o worker assumir a tarefa.
fn launch_reserved(task: &TaskRecord, now: i64) -> bool {
    task.analysis
        .as_ref()
        .and_then(|a| a[QUEUE_LAUNCH_AT].as_i64())
        .is_some_and(|at| at > now - QUEUE_LEASE_SECONDS)
}

fn counts_toward_limit(blocker: &QueueBlocker) -> bool {
    matches!(blocker.reason, "starting" | "running" | "finishing")
}

#[cfg(test)]
fn occupancy(
    conn: &Connection,
    project: &str,
    ignore: &str,
    cutoff: &str,
) -> Result<(Option<QueueBlocker>, Vec<String>)> {
    let (occupants, abandoned) = occupants(conn, project, ignore, cutoff)?;
    Ok((occupants.into_iter().next(), abandoned))
}

fn occupants(
    conn: &Connection,
    project: &str,
    ignore: &str,
    cutoff: &str,
) -> Result<(Vec<QueueBlocker>, Vec<String>)> {
    let mut occupants = Vec::new();
    let abandoned = scan_occupancy(conn, project, ignore, cutoff, |blocker| {
        occupants.push(blocker);
        false
    })?;
    Ok((occupants, abandoned))
}

fn scan_occupancy(
    conn: &Connection,
    project: &str,
    ignore: &str,
    cutoff: &str,
    mut visit: impl FnMut(QueueBlocker) -> bool,
) -> Result<Vec<String>> {
    let path = Path::new(project);
    let mut stmt = conn.prepare(&format!(
        "SELECT {TASK_COLUMNS}, created_at >= ?3 FROM tasks WHERE project_path = ?1 AND id <> ?2 \
         AND status NOT IN ('QUEUED', 'COMPLETED', 'INCOMPLETE', 'FAILED', 'CANCELLED') \
         ORDER BY (status = 'RECEIVED'), created_at, rowid"
    ))?;
    let rows = stmt.query_map(params![project, ignore, cutoff], |row| {
        Ok((
            task_from_row(row)?,
            row.get::<_, Option<bool>>(20)?.unwrap_or(false),
        ))
    })?;
    let mut abandoned = Vec::new();
    for row in rows {
        let (task, recent) = row?;
        let lock = checkpoint::lock_state(path, &task.id);
        let reason = match task.status {
            TaskState::Received if recent || lock == LockState::Held => "starting",
            TaskState::Received => continue,
            TaskState::WaitingForUser => "waiting_for_user",
            _ if lock == LockState::Held => "running",
            _ if checkpoint::paused(&task).is_some() => "paused",
            _ if lock == LockState::Released
                && checkpoint::can_recover(path, &task.id, task.iteration) =>
            {
                "interrupted"
            }
            _ if is_stale(conn, &task.id)? => {
                abandoned.push(task.id);
                continue;
            }
            _ if lock == LockState::Released => "stopped",
            _ => "running",
        };
        if visit(QueueBlocker {
            id: task.id,
            status: task.status,
            reason,
        }) {
            return Ok(abandoned);
        }
    }
    for id in checkpoint::held_task_ids(path)? {
        if id != ignore
            && let Some(task) = get_task(conn, &id)?
            && task.project_path == project
            && task.status.is_terminal()
            && visit(QueueBlocker {
                id,
                status: task.status,
                reason: "finishing",
            })
        {
            return Ok(abandoned);
        }
    }
    Ok(abandoned)
}

struct AdmissionQueue {
    limit: usize,
    occupied: Vec<ScopedBlocker>,
    candidates: Vec<TaskRecord>,
    abandoned: Vec<String>,
}

impl AdmissionQueue {
    fn read(conn: &Connection, project: &str, cutoff: &str, limit: usize) -> Result<Self> {
        let (blockers, abandoned) = occupants(conn, project, "", cutoff)?;
        let mut occupied = Vec::new();
        for blocker in blockers {
            if let Some(task) = get_task(conn, &blocker.id)? {
                occupied.push(ScopedBlocker {
                    scope: declared(&task),
                    blocker,
                });
            }
        }
        let mut stmt = conn.prepare(&format!(
            "SELECT {TASK_COLUMNS} FROM tasks WHERE project_path = ?1 AND cancel_requested = 0 \
             AND (status IN ('QUEUED', 'WAITING_FOR_USER') OR (status = 'RECEIVED' AND created_at < ?2)) \
             ORDER BY (status <> 'WAITING_FOR_USER'), created_at, rowid"
        ))?;
        let now = Utc::now().timestamp();
        let mut candidates = Vec::new();
        for task in stmt.query_map(params![project, cutoff], task_from_row)? {
            let task = task?;
            match task.status {
                TaskState::WaitingForUser if !resume_pending(&task) => continue,
                TaskState::Received if occupied.iter().any(|o| o.blocker.id == task.id) => continue,
                _ => (),
            }
            if launch_reserved(&task, now) {
                if task.status == TaskState::WaitingForUser {
                    occupied.retain(|o| o.blocker.id != task.id);
                }
                occupied.push(ScopedBlocker {
                    scope: intended_scope(&task),
                    blocker: QueueBlocker {
                        reason: "starting",
                        ..queued_blocker(&task)
                    },
                });
            }
            candidates.push(task);
        }
        Ok(Self {
            limit,
            occupied,
            candidates,
            abandoned,
        })
    }

    fn position(&self, conn: &Connection, task: &TaskRecord) -> Result<usize> {
        if let Some(index) = self.candidates.iter().position(|entry| entry.id == task.id) {
            return Ok(index + 1);
        }
        // Registration and deferral can place a persisted row not yet in candidates.
        // Its priority and tie breaker must match the candidate query above.
        let mut stmt = conn.prepare(
            "SELECT id FROM tasks WHERE project_path = ?1 AND
             ((status <> 'WAITING_FOR_USER'), created_at, rowid) <
             (SELECT status <> 'WAITING_FOR_USER', created_at, rowid FROM tasks WHERE id = ?2)",
        )?;
        let preceding = stmt
            .query_map(params![task.project_path, task.id], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<std::collections::BTreeSet<_>>>()?;
        Ok(1 + self
            .candidates
            .iter()
            .filter(|entry| preceding.contains(&entry.id))
            .count())
    }

    fn reserved(&self, id: &str) -> bool {
        self.occupied
            .iter()
            .any(|o| o.blocker.id == id && o.blocker.reason == "starting")
    }

    fn visit(
        &self,
        stop_at: Option<&str>,
        mut visit: impl FnMut(&TaskRecord, bool) -> bool,
    ) -> (Vec<ScopedBlocker>, Vec<ScopedBlocker>) {
        let mut occupied = self.occupied.clone();
        let mut ahead = Vec::new();
        for task in &self.candidates {
            if stop_at == Some(task.id.as_str()) {
                break;
            }
            let scope = intended_scope(task);
            let reserved = self.reserved(&task.id);
            let ready =
                !reserved && admission(self.limit, &task.id, &scope, &occupied, &ahead).is_none();
            if visit(task, ready) {
                break;
            }
            if !reserved {
                let entry = ScopedBlocker {
                    scope,
                    blocker: queued_blocker(task),
                };
                if ready {
                    occupied.push(ScopedBlocker {
                        blocker: QueueBlocker {
                            reason: "starting",
                            ..entry.blocker
                        },
                        scope: entry.scope,
                    });
                } else {
                    ahead.push(entry);
                }
            }
        }
        (occupied, ahead)
    }

    fn wait_for(&self, task: &TaskRecord, bypass_queue: bool) -> Option<QueueWait> {
        let scope = intended_scope(task);
        if bypass_queue {
            return admission(self.limit, &task.id, &scope, &self.occupied, &[]);
        }
        let (occupied, mut ahead) = self.visit(Some(&task.id), |_, _| false);
        if self.reserved(&task.id) {
            // The slot already belongs to this task; check predecessors' scopes,
            // but do not charge their simulated slots against its reservation.
            ahead.extend(occupied[self.occupied.len()..].iter().cloned());
            return admission(self.limit, &task.id, &scope, &self.occupied, &ahead);
        }
        admission(self.limit, &task.id, &scope, &occupied, &ahead)
    }

    fn next(&self, project: &str, ignore: &str) -> Option<TaskRecord> {
        self.select_ready(project, ignore, None)
    }

    fn select_ready(
        &self,
        project: &str,
        ignore: &str,
        selected: Option<&str>,
    ) -> Option<TaskRecord> {
        let mut next = None;
        self.visit(None, |task, ready| {
            if ready
                && task.id != ignore
                && selected.is_none_or(|id| task.id == id)
                && checkpoint::lock_state(Path::new(project), &task.id) != LockState::Held
            {
                next = Some(task.clone());
                true
            } else {
                false
            }
        });
        next
    }
}

fn project_limit(project: &str) -> Result<usize> {
    Ok(crate::policies::Policies::load(Path::new(project))?.max_parallel_tasks)
}

fn end_abandoned_tasks(conn: &Connection, ids: &[String]) -> Result<()> {
    for id in ids {
        end_abandoned(
            conn,
            id,
            "processo dono morreu; sem sinal de vida há 15 min",
        )?;
    }
    Ok(())
}

fn discard_abandoned(project: &str, ids: &[String]) {
    for id in ids {
        checkpoint::discard(Path::new(project), id);
    }
}

fn end_abandoned(conn: &Connection, id: &str, reason: &str) -> Result<TaskRecord> {
    let mut task = get_task(conn, id)?.ok_or_else(|| Error::TaskNotFound(id.to_owned()))?;
    if task.status.is_terminal() {
        return Ok(task);
    }
    if task.status.check_transition(TaskState::Cancelled).is_ok() {
        return cancel_task(conn, id, reason);
    }
    let note = TransitionNote {
        agent: Some("runtime"),
        error: Some(reason),
        ..TransitionNote::new(reason)
    };
    transition(conn, &mut task, TaskState::Failed, note)
}

fn insert_new(conn: &Connection, task: &TaskRecord) -> Result<()> {
    insert_task(conn, task)?;
    let prompt: String = task.prompt.chars().take(200).collect();
    let event = Event::new("task_created", json!({"prompt": prompt}));
    insert_event(conn, &task.id, &event)
}

fn insert_task(conn: &Connection, task: &TaskRecord) -> Result<()> {
    let now = db_now();
    conn.execute(
        "INSERT INTO tasks (id, prompt, project_path, status, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
        params![
            task.id,
            task.prompt,
            task.project_path,
            task.status.as_str(),
            now
        ],
    )?;
    update_task(conn, task, &now)?;
    sync_run(conn, task)
}

fn update_task(conn: &Connection, task: &TaskRecord, updated_at: &str) -> Result<()> {
    let optional = |v: &Option<Value>| v.as_ref().map(dumps).transpose();
    conn.execute(
        "UPDATE tasks SET prompt = ?2, project_path = ?3, task_type = ?4, languages_json = ?5, \
         risk = ?6, complexity = ?7, requirements_json = ?8, acceptance_criteria_json = ?9, \
         constraints_json = ?10, status = ?11, plan_json = ?12, analysis_json = ?13, \
         documentation_review_json = ?14, iteration = ?15, last_score = ?16, \
         cancel_requested = ?17, error = ?18, updated_at = ?19 WHERE id = ?1",
        params![
            task.id,
            task.prompt,
            task.project_path,
            task.task_type,
            dumps(&task.languages)?,
            task.risk,
            task.complexity,
            dumps(&task.requirements)?,
            dumps(&task.acceptance_criteria)?,
            dumps(&task.constraints)?,
            task.status.as_str(),
            optional(&task.plan)?,
            optional(&task.analysis)?,
            optional(&task.documentation_review)?,
            task.iteration,
            task.last_score,
            i64::from(task.cancel_requested),
            task.error,
            updated_at,
        ],
    )?;
    Ok(())
}

fn save_task(conn: &Connection, task: &mut TaskRecord) -> Result<()> {
    task.updated_at = now_iso();
    let Some(stored) = get_task(conn, &task.id)? else {
        return insert_task(conn, task);
    };
    if stored.status.is_terminal() && !task.status.is_terminal() {
        task.status = stored.status;
        task.cancel_requested = true;
        if task.error.is_none() {
            task.error = stored.error;
        }
    }
    task.cancel_requested |= stored.cancel_requested;
    update_task(conn, task, &db_now())?;
    sync_run(conn, task)
}

/// Identidade do workspace, igual à de `workspace_id_from_path` do Python.
pub(crate) fn workspace_id(project_path: &str) -> String {
    dunce::canonicalize(project_path)
        .map_or_else(
            |_| project_path.to_owned(),
            |p| p.to_string_lossy().into_owned(),
        )
        .replace('\\', "/")
        .to_lowercase()
}

/// Cada tarefa tem um Run com o mesmo id, que o painel usa para agrupar a execução.
fn sync_run(conn: &Connection, task: &TaskRecord) -> Result<()> {
    let started = !matches!(task.status, TaskState::Received | TaskState::Queued);
    conn.execute(
        "INSERT INTO runs (id, workspace_id, task_ids_json, status, created_at, started_at, \
         finished_at, meta_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, '{}') \
         ON CONFLICT (id) DO UPDATE SET status = excluded.status, \
         started_at = coalesce(started_at, excluded.started_at), \
         finished_at = coalesce(excluded.finished_at, finished_at)",
        params![
            task.id,
            workspace_id(&task.project_path),
            dumps(&[&task.id])?,
            task.status.as_str(),
            task.created_at,
            started.then_some(&task.updated_at),
            task.status.is_terminal().then_some(&task.updated_at),
        ],
    )?;
    Ok(())
}

#[derive(Clone)]
struct ChainRow {
    id: i64,
    role: String,
    stage: String,
    description: String,
    status: String,
    position: Option<i64>,
    depends_on: Option<i64>,
    attempt: i64,
    replaces_id: Option<i64>,
    started_at: Option<String>,
    finished_at: Option<String>,
    run: Option<i64>,
    payload: Value,
}

fn chain_rows(conn: &Connection, id: &str) -> Result<Vec<ChainRow>> {
    Ok(conn.prepare(
        "SELECT id, role, stage, description, status, position, depends_on, coalesce(attempt, 1), replaces_id, started_at, finished_at, agent_run_id, payload_json FROM subtasks WHERE task_id = ?1 AND stage IS NOT NULL ORDER BY position, id",
    )?.query_map([id], |r| Ok(ChainRow {
        id: r.get(0)?, role: r.get(1)?, stage: r.get(2)?, description: r.get(3)?,
        status: r.get(4)?, position: r.get(5)?, depends_on: r.get(6)?, attempt: r.get(7)?,
        replaces_id: r.get(8)?, started_at: r.get(9)?, finished_at: r.get(10)?,
        run: r.get(11)?, payload: from_json(r, 12)?.unwrap_or_else(|| json!({})),
    }))?.collect::<rusqlite::Result<_>>()?)
}

fn chain_savepoint(
    conn: &Connection,
    action: impl FnOnce() -> Result<()>,
) -> Result<Option<String>> {
    conn.execute_batch("SAVEPOINT stage_chain")?;
    let warning = match action() {
        Ok(()) => None,
        Err(error) => {
            conn.execute_batch("ROLLBACK TO stage_chain")?;
            Some(format!("Falha ao gravar cadeia de subtarefas: {error}"))
        }
    };
    conn.execute_batch("RELEASE stage_chain")?;
    Ok(warning)
}

fn chain_event(
    conn: &Connection,
    id: &str,
    row: &ChainRow,
    status: &str,
    kind: &str,
) -> Result<()> {
    let mut event = Event::new(
        kind,
        json!({
            "subtask_id": row.id, "stage": row.stage, "position": row.position,
            "depends_on": row.depends_on, "attempt": row.attempt, "status": status,
            "summary": format!("subtarefa {}: {status}", row.stage),
        }),
    );
    event.role = Some(row.role.clone());
    event.agent_run_id = row.run.map(|run| run.to_string());
    insert_event(conn, id, &event)
}

fn fail_chain_row(
    conn: &Connection,
    id: &str,
    row: &ChainRow,
    now: &str,
    error: &str,
) -> Result<()> {
    conn.execute("UPDATE agent_runs SET status = 'failed', finished_at = ?2, stderr = coalesce(nullif(stderr, ''), ?3) WHERE id = ?1 AND finished_at IS NULL", params![row.run, now, error])?;
    let limited: String = error.chars().take(500).collect();
    conn.execute("UPDATE subtasks SET status = 'FAILED', finished_at = ?2, payload_json = json_set(coalesce(nullif(payload_json, ''), '{}'), '$.error', ?3) WHERE id = ?1", params![row.id, now, limited])?;
    chain_event(conn, id, row, "FAILED", "subtask_failed")
}

fn advance_chain(conn: &Connection, id: &str, state: TaskState) -> Result<()> {
    let Some(stage) = crate::chain::entry(state) else {
        return Ok(());
    };
    let mut rows = chain_rows(conn, id)?;
    if rows
        .iter()
        .any(|r| r.status == "RUNNING" && r.stage == stage)
    {
        return Ok(());
    }
    let now = now_iso();
    for row in rows.iter_mut().filter(|r| r.status == "RUNNING") {
        let interrupted: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_runs WHERE id = ?1 AND finished_at IS NULL AND agent <> 'runtime')",
            [row.run],
            |r| r.get(0),
        )?;
        if interrupted {
            fail_chain_row(
                conn,
                id,
                row,
                &now,
                "o processo foi encerrado antes de o agente terminar",
            )?;
            row.status = "FAILED".into();
            continue;
        }
        conn.execute("UPDATE agent_runs SET status = 'completed', finished_at = ?2 WHERE id = ?1 AND finished_at IS NULL", params![row.run, now])?;
        conn.execute(
            "UPDATE subtasks SET status = 'DONE', finished_at = ?2 WHERE id = ?1",
            params![row.id, now],
        )?;
        row.status = "DONE".into();
        chain_event(conn, id, row, "DONE", "subtask_completed")?;
    }
    let Some(attempt) = rows
        .iter()
        .filter(|r| r.stage == stage)
        .map(|r| r.attempt)
        .max()
    else {
        return Ok(());
    };
    let mut group: Vec<_> = rows
        .iter()
        .filter(|r| r.stage == stage && r.attempt == attempt)
        .cloned()
        .collect();
    if group
        .iter()
        .any(|r| !matches!(r.status.as_str(), "PENDING" | "READY"))
    {
        for row in &mut group {
            let dependency = rows
                .iter()
                .filter(|r| r.stage != stage && r.position < row.position)
                .max_by_key(|r| (r.position, r.id))
                .map(|r| r.id);
            conn.execute("INSERT INTO subtasks (task_id, role, description, status, payload_json, stage, position, depends_on, attempt, replaces_id) SELECT task_id, role, description, 'PENDING', payload_json, stage, position, ?2, ?3, id FROM subtasks WHERE id = ?1", params![row.id, dependency, attempt + 1])?;
            row.id = conn.last_insert_rowid();
            row.attempt += 1;
            row.depends_on = dependency;
            row.run = None;
            row.status = "PENDING".into();
            chain_event(conn, id, row, "PENDING", "subtask_created")?;
        }
    }
    for row in &mut group {
        if row.status == "PENDING" {
            if let Some(dependency) = row.depends_on {
                let mut latest = rows.iter().find(|r| r.id == dependency);
                while let Some(next) = latest.and_then(|r| {
                    rows.iter()
                        .find(|next| next.replaces_id == Some(r.id) && next.id > r.id)
                }) {
                    latest = Some(next);
                }
                if !latest.is_some_and(|r| r.status == "DONE") {
                    return Err(Error::Usage(format!(
                        "subtarefa {}: dependência {dependency} não está DONE",
                        row.id
                    )));
                }
            }
            conn.execute(
                "UPDATE subtasks SET status = 'READY' WHERE id = ?1",
                [row.id],
            )?;
            chain_event(conn, id, row, "READY", "subtask_ready")?;
        }
        if row.run.is_none() {
            let command = dumps(&[
                "internal",
                row.payload["executor"]
                    .as_str()
                    .unwrap_or("orchestrator_runtime.tasks.service"),
            ])?;
            conn.execute("INSERT INTO agent_runs (task_id, role, agent, command_json, started_at, status, timed_out, stdout, stderr, changed_files_json) VALUES (?1, ?2, 'runtime', ?3, ?4, 'running', 0, '', '', '[]')", params![id, row.role, command, now])?;
            row.run = Some(conn.last_insert_rowid());
        }
        conn.execute("UPDATE subtasks SET status = 'RUNNING', started_at = coalesce(started_at, ?2), agent_run_id = ?3 WHERE id = ?1", params![row.id, now, row.run])?;
        chain_event(conn, id, row, "RUNNING", "subtask_started")?;
    }
    Ok(())
}

/// Tarefa terminada não deixa estágio em execução, inclusive em cadeias do Python.
fn close_chain(conn: &Connection, task_id: &str, end: TaskState) -> Result<()> {
    struct Stage {
        id: i64,
        role: String,
        stage: String,
        position: Option<i64>,
        depends_on: Option<i64>,
        attempt: i64,
        run: Option<i64>,
        running: bool,
    }
    let open = conn
        .prepare(
            "SELECT id, role, stage, position, depends_on, coalesce(attempt, 1), agent_run_id, \
             status = 'RUNNING' FROM subtasks WHERE task_id = ?1 AND stage IS NOT NULL \
             AND status IN ('PENDING', 'READY', 'RUNNING') ORDER BY position, id",
        )?
        .query_map([task_id], |r| {
            Ok(Stage {
                id: r.get(0)?,
                role: r.get(1)?,
                stage: r.get(2)?,
                position: r.get(3)?,
                depends_on: r.get(4)?,
                attempt: r.get(5)?,
                run: r.get(6)?,
                running: r.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let now = now_iso();
    for s in open {
        // Estado da subtarefa, evento e estado da execução do agente ligada a ela.
        let (status, kind, run_status) = match (s.running, end) {
            (true, TaskState::Completed) => ("DONE", "subtask_completed", "completed"),
            (true, TaskState::Cancelled) => ("CANCELLED", "subtask_cancelled", "cancelled"),
            (true, _) => ("FAILED", "subtask_failed", "failed"),
            (false, TaskState::Completed) => ("SKIPPED", "subtask_skipped", ""),
            (false, _) => ("CANCELLED", "subtask_cancelled", ""),
        };
        let error = (status != "DONE").then(|| format!("task {end}"));
        if s.running {
            conn.execute(
                "UPDATE agent_runs SET status = ?2, finished_at = ?3, \
                 stderr = coalesce(nullif(stderr, ''), ?4, stderr) \
                 WHERE id = ?1 AND finished_at IS NULL",
                params![s.run, run_status, now, error],
            )?;
        }
        conn.execute(
            "UPDATE subtasks SET status = ?2, finished_at = coalesce(finished_at, ?3), \
             payload_json = CASE WHEN ?4 IS NULL THEN payload_json \
             ELSE json_set(coalesce(nullif(payload_json, ''), '{}'), '$.error', ?4) END \
             WHERE id = ?1",
            params![s.id, status, now, error],
        )?;
        let data = json!({
            "subtask_id": s.id, "stage": s.stage, "position": s.position,
            "depends_on": s.depends_on, "attempt": s.attempt, "status": status,
            "summary": format!("subtarefa {}: {status}", s.stage),
        });
        let event = Event {
            role: Some(s.role),
            agent_run_id: s.run.map(|id| id.to_string()),
            ..Event::new(kind, data)
        };
        insert_event(conn, task_id, &event)?;
    }
    Ok(())
}

fn transition(
    conn: &Connection,
    task: &mut TaskRecord,
    to: TaskState,
    note: TransitionNote<'_>,
) -> Result<TaskRecord> {
    let mut warnings = Vec::new();
    let next = transition_inner(conn, task, to, note, &mut warnings)?;
    for warning in warnings {
        eprintln!("{warning}");
    }
    Ok(next)
}

fn transition_inner(
    conn: &Connection,
    task: &mut TaskRecord,
    to: TaskState,
    note: TransitionNote<'_>,
    warnings: &mut Vec<String>,
) -> Result<TaskRecord> {
    if let Some(fresh) = get_task(conn, &task.id)? {
        task.status = fresh.status;
        task.cancel_requested |= fresh.cancel_requested;
        if task.error.is_none() {
            task.error = fresh.error;
        }
    }
    let from = task.status;
    if from == to {
        return Ok(task.clone());
    }
    if from.is_terminal() {
        return Err(Error::AlreadyTerminal {
            id: task.id.clone(),
            status: from,
            ignored: to,
            reason: note.reason.to_owned(),
        });
    }
    from.check_transition(to)?;
    let mut next = task.clone();
    next.status = to;
    if let Some(error) = note.error {
        next.error = Some(error.to_owned());
    }
    if to.is_terminal()
        && let Some(warning) = chain_savepoint(conn, || close_chain(conn, &task.id, to))?
    {
        warnings.push(warning);
        if let Some(warning) = chain_savepoint(conn, || {
            let now = now_iso();
            let (running, unopened, run_status) = match to {
                TaskState::Completed => ("DONE", "SKIPPED", "completed"),
                TaskState::Cancelled => ("CANCELLED", "CANCELLED", "cancelled"),
                _ => ("FAILED", "CANCELLED", "failed"),
            };
            conn.execute(
                "UPDATE agent_runs SET status = ?2, finished_at = ?3 WHERE finished_at IS NULL AND id IN (SELECT agent_run_id FROM subtasks WHERE task_id = ?1 AND stage IS NOT NULL AND status = 'RUNNING')",
                params![task.id, run_status, now],
            )?;
            conn.execute(
                "UPDATE subtasks SET status = CASE WHEN status = 'RUNNING' THEN ?2 ELSE ?3 END, finished_at = coalesce(finished_at, ?4) WHERE task_id = ?1 AND stage IS NOT NULL AND status IN ('PENDING', 'READY', 'RUNNING')",
                params![task.id, running, unopened, now],
            )?;
            Ok(())
        })? {
            warnings.push(warning);
        }
    }
    save_task(conn, &mut next)?;
    let mut event = Event::new(
        "state_changed",
        json!({
            "from": from, "to": to, "reason": note.reason, "evidence": note.evidence,
            "error": note.error, "summary": format!("{from} -> {to}"),
            "iteration": task.iteration,
        }),
    );
    event.agent = note.agent.map(str::to_owned);
    insert_event(conn, &task.id, &event)?;
    if !to.is_terminal()
        && let Some(warning) = chain_savepoint(conn, || advance_chain(conn, &task.id, to))?
    {
        warnings.push(warning);
    }
    Ok(next)
}

#[cfg(test)]
#[test]
fn orphan_adoption_and_occupancy_partition_the_cutoff() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().to_str().unwrap();
    let cutoff = "2026-01-01 12:00:00.123456";
    for (created_at, adopted) in [
        ("2026-01-01 12:00:00.123455", true),
        (cutoff, false),
        ("2026-01-01 12:00:00.123457", false),
    ] {
        let mut repo = Repository::open(Path::new(":memory:")).unwrap();
        let task = TaskRecord::new("limite de adoção", project);
        repo.create(&task).unwrap();
        let tx = repo.write().unwrap();
        tx.execute(
            "UPDATE tasks SET created_at = ?1 WHERE id = ?2",
            params![created_at, task.id],
        )
        .unwrap();
        let (occupant, _) = occupancy(&tx, project, "", cutoff).unwrap();
        adopt_orphans(&tx, project, "", cutoff).unwrap();
        let status = get_task(&tx, &task.id).unwrap().unwrap().status;
        assert_eq!(status == TaskState::Queued, adopted, "{created_at}");
        assert_eq!(occupant.is_some(), !adopted, "{created_at}");
    }
}

#[cfg(test)]
#[test]
fn add_signal_only_records_while_running() {
    Repository::assert_signal_blocked_in_non_running_states();
}

fn cancel_task(conn: &Connection, id: &str, reason: &str) -> Result<TaskRecord> {
    let mut task = get_task(conn, id)?.ok_or_else(|| Error::TaskNotFound(id.to_owned()))?;
    task.cancel_requested = true;
    let note = TransitionNote {
        agent: Some("runtime"),
        error: Some(reason),
        ..TransitionNote::new(reason)
    };
    let task = transition(conn, &mut task, TaskState::Cancelled, note)?;
    let event = Event::new("task_cancelled", json!({"reason": reason}));
    insert_event(conn, id, &event)?;
    Ok(task)
}

/// Nenhum evento recente, nem o sinal periódico do dono.
fn is_stale(conn: &Connection, id: &str) -> Result<bool> {
    let last: Option<String> = conn
        .query_row(
            "SELECT timestamp FROM task_events WHERE task_id = ?1 ORDER BY sequence DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    // Sem evento ou com data ilegível não dá para afirmar que morreu.
    let last = last.and_then(|t| chrono::DateTime::parse_from_rfc3339(&t).ok());
    Ok(last.is_some_and(|t| Utc::now().signed_duration_since(t) > STALE_AFTER))
}

fn insert_event(conn: &Connection, task_id: &str, event: &Event) -> Result<()> {
    let project: String = conn
        .query_row(
            "SELECT project_path FROM tasks WHERE id = ?1",
            [task_id],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| Error::TaskNotFound(task_id.to_owned()))?;
    // A sequência não tem buracos nem repetição: quem chama já é o único escritor
    // (`Repository::write`), então ninguém pega o mesmo número.
    conn.execute(
        "INSERT INTO task_events (event_id, sequence, workspace_id, run_id, task_id, \
         agent_run_id, timestamp, type, role, agent, data_json) \
         VALUES (?1, (SELECT coalesce(max(sequence), 0) + 1 FROM task_events \
         WHERE workspace_id = ?2), ?2, ?3, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            uuid::Uuid::new_v4().simple().to_string(),
            workspace_id(&project),
            task_id,
            event.agent_run_id,
            event.timestamp,
            event.kind,
            event.role,
            event.agent,
            dumps(&event.data)?
        ],
    )?;
    Ok(())
}
