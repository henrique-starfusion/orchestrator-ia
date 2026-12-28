//! Tarefas e eventos no SQLite, no mesmo arquivo usado pelo runtime Python
//! (`tasks/repository.py` e `memory/database.py`).

use crate::{
    Error, Result,
    json::dumps,
    models::{TaskRecord, now_iso},
    state::TaskState,
};
use chrono::Utc;
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior, params,
    types::Type,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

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
        if let Some(fresh) = get_task(&tx, &task.id)? {
            task.status = fresh.status;
            task.cancel_requested |= fresh.cancel_requested;
            if task.error.is_none() {
                task.error = fresh.error;
            }
        }
        let from = task.status;
        if from == to {
            return Ok(());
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
        save_task(&tx, &mut next)?;
        let mut event = Event::new(
            "state_changed",
            json!({
                "from": from, "to": to, "reason": note.reason, "evidence": note.evidence,
                "error": note.error, "summary": format!("{from} -> {to}"),
            }),
        );
        event.agent = note.agent.map(str::to_owned);
        insert_event(&tx, &task.id, &event)?;
        tx.commit()?;
        *task = next;
        Ok(())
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
