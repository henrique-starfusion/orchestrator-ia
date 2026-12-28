//! Tarefas e eventos no SQLite, no mesmo arquivo usado pelo runtime Python
//! (`tasks/repository.py` e `memory/database.py`).

use crate::{
    Error, Result,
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

/// O dono de uma tarefa grava um sinal a cada 30 s. Quinze minutos sem nada, o mesmo prazo
/// do Python (`stale_execution_grace_s`), é processo morto.
const STALE_AFTER: chrono::TimeDelta = chrono::TimeDelta::seconds(900);

/// Uma escrita é de uma linha só: esperar a vez é sempre melhor que falhar (0.4.74).
const BUSY_TIMEOUT: Duration = Duration::from_secs(15);

const TASK_COLUMNS: &str = "id, prompt, project_path, task_type, languages_json, risk, \
     complexity, requirements_json, acceptance_criteria_json, constraints_json, status, \
     plan_json, analysis_json, documentation_review_json, iteration, last_score, \
     cancel_requested, created_at, updated_at, error";

#[derive(Clone, Debug, Serialize)]
pub struct Event {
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
    pub timed_out: bool,
    pub changed_files: &'a BTreeSet<String>,
}

pub struct Repository {
    conn: Connection,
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
        if !path.is_file() {
            return Ok(None);
        }
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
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

    /// Fila FIFO do projeto.
    pub fn list_queued(&self, project_path: &str) -> Result<Vec<TaskRecord>> {
        self.select_tasks(
            "WHERE status = 'QUEUED' AND project_path = ?1 ORDER BY created_at",
            params![project_path],
        )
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

    /// Grava a task. Se o banco já a tem como terminal, o objeto em memória está
    /// velho e assume o estado do banco em vez de ressuscitá-la (bug-022).
    pub fn save(&mut self, task: &mut TaskRecord) -> Result<()> {
        let tx = self.write()?;
        save_task(&tx, task)?;
        Ok(tx.commit()?)
    }

    /// Leitura do estado, gravação e evento na mesma transação: um cancelamento
    /// concorrente ganha ou perde por inteiro, sem evento de transição que não houve.
    pub fn transition(
        &mut self,
        task: &mut TaskRecord,
        to: TaskState,
        note: TransitionNote<'_>,
    ) -> Result<()> {
        let tx = self.write()?;
        let next = transition(&tx, task, to, note)?;
        tx.commit()?;
        *task = next;
        Ok(())
    }

    /// Ocupa o projeto e leva a task a ANALYZING, criando-a se for nova. A conferência
    /// e a ocupação são uma transação só, então duas execuções nunca entram juntas.
    pub fn admit(&mut self, task: &mut TaskRecord, note: TransitionNote<'_>) -> Result<()> {
        let tx = self.write()?;
        let active = tx
            .prepare("SELECT id, status FROM tasks WHERE project_path = ?1 AND id <> ?2")?
            .query_map([&task.project_path, &task.id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter_map(|(id, status)| Some((id, status.parse::<TaskState>().ok()?)))
            .filter(|(_, status)| status.is_active());
        for (id, status) in active {
            // Sem isto, uma queda de energia deixaria o projeto ocupado para sempre.
            if status != TaskState::WaitingForUser && is_stale(&tx, &id)? {
                cancel_task(
                    &tx,
                    &id,
                    "processo dono morreu; sem sinal de vida há 15 min",
                )?;
                continue;
            }
            return Err(Error::WorkspaceBusy {
                id,
                status,
                hint: if status == TaskState::WaitingForUser {
                    ", responda a ela com `resume`"
                } else {
                    ""
                },
            });
        }
        if get_task(&tx, &task.id)?.is_none() {
            insert_task(&tx, task)?;
            let prompt: String = task.prompt.chars().take(200).collect();
            insert_event(
                &tx,
                &task.id,
                &Event::new("task_created", json!({"prompt": prompt})),
            )?;
        }
        let next = transition(&tx, task, TaskState::Analyzing, note)?;
        tx.commit()?;
        *task = next;
        Ok(())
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

    pub fn add_agent_run(&mut self, task_id: &str, run: &AgentRun<'_>) -> Result<()> {
        self.conn.execute(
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
                if run.error.is_some() {
                    "failed"
                } else {
                    "completed"
                },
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
        tx.execute(
            "INSERT INTO memories (task_id, kind, content, meta_json, created_at) \
             VALUES (?1, 'episode', ?2, ?3, ?4)",
            params![task.id, content, dumps(&meta)?, db_now()],
        )?;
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

    /// Memórias com mais palavras em comum com o pedido, entre as 100 mais recentes.
    pub fn search_memories(&self, query: &str, limit: usize) -> Result<Vec<String>> {
        let query = query.to_lowercase();
        let mut stmt = self
            .conn
            .prepare("SELECT content FROM memories ORDER BY id DESC LIMIT 100")?;
        let contents = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut scored: Vec<(usize, String)> = contents
            .into_iter()
            .map(|content| {
                let text = content.to_lowercase();
                let hits = query.split_whitespace().filter(|w| text.contains(w));
                (hits.count(), content)
            })
            .filter(|(hits, _)| *hits > 0)
            .collect();
        scored.sort_by_key(|(hits, _)| std::cmp::Reverse(*hits));
        Ok(scored.into_iter().take(limit).map(|(_, c)| c).collect())
    }

    pub fn add_event(&mut self, task_id: &str, event: &Event) -> Result<()> {
        let tx = self.write()?;
        insert_event(&tx, task_id, event)?;
        Ok(tx.commit()?)
    }

    pub fn list_events(&self, task_id: &str) -> Result<Vec<Event>> {
        let mut stmt = self.conn.prepare(
            "SELECT timestamp, type, role, agent, data_json FROM task_events \
             WHERE task_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([task_id], |r| {
            Ok(Event {
                timestamp: r.get(0)?,
                kind: r.get(1)?,
                role: r.get(2)?,
                agent: r.get(3)?,
                data: from_json(r, 4)?.unwrap_or_else(|| json!({})),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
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

/// As versões seguintes à 0.4.85 mudam a identidade dos eventos. Ler como se
/// fosse o esquema antigo daria resposta errada sem aviso, então recusa.
fn check_schema(conn: &Connection, path: &Path) -> Result<()> {
    let newer: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('task_events') WHERE name = 'event_id')",
        [],
        |r| r.get(0),
    )?;
    if newer {
        return Err(Error::NewerSchema(path.display().to_string()));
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
    update_task(conn, task, &now)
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
    update_task(conn, task, &db_now())
}

fn transition(
    conn: &Connection,
    task: &mut TaskRecord,
    to: TaskState,
    note: TransitionNote<'_>,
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
    save_task(conn, &mut next)?;
    let mut event = Event::new(
        "state_changed",
        json!({
            "from": from, "to": to, "reason": note.reason, "evidence": note.evidence,
            "error": note.error, "summary": format!("{from} -> {to}"),
        }),
    );
    event.agent = note.agent.map(str::to_owned);
    insert_event(conn, &task.id, &event)?;
    Ok(next)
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
            "SELECT timestamp FROM task_events WHERE task_id = ?1 ORDER BY id DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    // Sem evento ou com data ilegível não dá para afirmar que morreu.
    let last = last.and_then(|t| chrono::DateTime::parse_from_rfc3339(&t).ok());
    Ok(last.is_some_and(|t| Utc::now().signed_duration_since(t) > STALE_AFTER))
}

fn insert_event(conn: &Connection, task_id: &str, event: &Event) -> Result<()> {
    conn.execute(
        "INSERT INTO task_events (task_id, timestamp, type, role, agent, data_json) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            task_id,
            event.timestamp,
            event.kind,
            event.role,
            event.agent,
            dumps(&event.data)?
        ],
    )?;
    Ok(())
}
