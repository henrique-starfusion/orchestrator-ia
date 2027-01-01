//! Como está uma tarefa e o que ela entregou, lido do banco: quem consulta não é quem executa.

use crate::{
    Result,
    background::log_path,
    checkpoint::{self, is_interrupted},
    flow::{Models, RESULT_ARTIFACT},
    models::TaskRecord,
    redact,
    repository::{QueuePlace, Repository, StoredEvent},
    state::TaskState,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::Path, thread::sleep, time::Duration};

/// Sinal de vida do dono, a cada 30 s: conta para a idade do sinal, não como progresso.
const HEARTBEAT_EVENT: &str = "loop_progress";
const POLL_SECONDS: u32 = 30;

pub(crate) fn summary(event: &StoredEvent) -> String {
    let data = &event.data;
    let field = |name: &str| data[name].as_str().filter(|s| !s.is_empty());
    match event.kind.as_str() {
        // Eventos de versões anteriores não têm resumo.
        "agent_progress" if field("summary").is_none() => format!(
            "{} {}{}",
            field("tool").unwrap_or_default(),
            field("target").unwrap_or_default(),
            if data["ok"] == false { " (erro)" } else { "" }
        ),
        "agent_started" => format!("usando {}", field("model").unwrap_or_default()),
        "test_started" if field("command").is_some() => suite_summary(data),
        kind => ["summary", "error", "reason", "status"]
            .iter()
            .find_map(|name| field(name))
            .unwrap_or(kind)
            .to_owned(),
    }
}

fn suite_summary(data: &Value) -> String {
    let command = data["command"].as_str().unwrap_or_default();
    let dir = data["dir"]
        .as_str()
        .filter(|dir| !dir.is_empty())
        .unwrap_or(".");
    let phase = if data["repeated"] == true {
        "depois da execução (repetição)"
    } else if data["phase"] == "baseline:" {
        "antes da tarefa"
    } else {
        "depois da execução"
    };
    format!("Rodando `{command}` em {dir}, {phase}")
}

fn compact(event: &StoredEvent) -> Value {
    json!({
        "sequence": event.sequence, "timestamp": event.timestamp, "type": event.kind,
        "role": event.role, "agent": event.agent,
        "summary": redact::hide(&summary(event), None),
    })
}

fn seconds_since(timestamp: &str) -> Option<i64> {
    let then = DateTime::parse_from_rfc3339(timestamp).ok()?;
    Some(Utc::now().signed_duration_since(then).num_seconds().max(0))
}

/// O passo do agente e o da suíte em andamento, ou nulo. Tarefa parada não tem nenhum.
fn steps(task: &TaskRecord, events: &[StoredEvent], interrupted: bool) -> (Value, Value) {
    let running = !task.status.is_terminal()
        && task.status != TaskState::Queued
        && task.status != TaskState::WaitingForUser
        && !interrupted
        && !task.cancel_requested
        && checkpoint::paused(task).is_none();
    if !running {
        return (Value::Null, Value::Null);
    }
    // O que veio antes da última transição é de outra etapa ou de um processo que caiu.
    let since = events
        .iter()
        .rfind(|e| e.kind == "state_changed")
        .map_or(0, |e| e.sequence);
    let last = |kinds: &[&str]| {
        events
            .iter()
            .rfind(|e| e.sequence > since && kinds.contains(&e.kind.as_str()))
    };
    let signal = last(&[HEARTBEAT_EVENT]);
    let step = |event: &StoredEvent, advance: Value| {
        json!({
            "what": redact::hide(&summary(event), None),
            "role": event.role, "model": event.data["model"],
            "started_at": event.timestamp, "seconds": seconds_since(&event.timestamp),
            "advance": advance,
        })
    };

    let agent = last(&[
        "agent_started",
        "agent_progress",
        "agent_repair",
        "agent_completed",
    ]);
    let newer = signal.filter(|s| agent.is_none_or(|e| s.sequence > e.sequence));
    let current = if let Some(signal) = newer {
        let mut found = signal.data["step"].clone();
        if let Some(started) = found["started_at"].as_str().map(str::to_owned) {
            found["seconds"] = json!(seconds_since(&started));
        }
        found
    } else {
        agent
            .filter(|e| {
                e.kind == "agent_repair"
                    || matches!(e.data["phase"].as_str(), Some("started" | "retry"))
            })
            .map_or(Value::Null, |e| step(e, Value::Null))
    };

    let suite = last(&["test_started", "test_completed", "test_waiting"])
        .filter(|e| e.kind == "test_started" && e.data["command"].is_string())
        .map_or(Value::Null, |e| {
            let advance = signal
                .filter(|s| s.sequence > e.sequence)
                .map_or(Value::Null, |s| s.data["suite_step"]["advance"].clone());
            step(e, advance)
        });
    (current, suite)
}

fn is_progress(event: &StoredEvent) -> bool {
    event.kind != HEARTBEAT_EVENT && !event.kind.starts_with("subtask_")
}

pub fn queue_message(place: &QueuePlace) -> String {
    let position = place.position;
    if let Some(limit) = place.global_limit {
        return format!(
            "Na fila: posição {position}, aguardando vaga no teto global de {limit} tarefas."
        );
    }
    let Some(front) = &place.front else {
        return format!(
            "Na fila: posição {position}, sem tarefa na frente. Se não iniciar, um novo `run` ou `orchestrator_status` põe a fila para andar."
        );
    };
    let id = &front.id;
    let action = match front.reason {
        "waiting_for_user" => format!(
            "Espera resposta: use `task resume {id} --message` ou `orchestrator_message`, ou `task cancel {id}`."
        ),
        "interrupted" => format!("Foi interrompida: use `task resume {id}` ou `task cancel {id}`."),
        "paused" => format!(
            "Parou por falta do ai-host: use `task resume {id}` quando ele voltar, ou `task cancel {id}`."
        ),
        "stopped" => format!("Parou sem ponto de retomada: use `task cancel {id}`."),
        "starting" => "Está iniciando.".into(),
        "finishing" => "Está liberando o projeto.".into(),
        "queued" => "Também está na fila.".into(),
        _ => "Está em execução.".into(),
    };
    let reason = match place.wait_reason {
        Some("project_limit") => " Teto de tarefas do projeto atingido.",
        Some("scope_overlap") => " O escopo cruza com o da tarefa indicada.",
        Some("undeclared_scope") => {
            " Uma das tarefas não tem escopo declarado e precisa rodar sozinha."
        }
        _ => "",
    };
    format!(
        "Na fila: posição {position}, tarefa da frente {id} ({}).{reason} {action}",
        front.status
    )
}

pub fn add_scope(out: &mut Value, task: &crate::models::TaskRecord) {
    let (scope, origin) = crate::scope::effective(task);
    let host = crate::ai_host::AiHost::from_env().ok();
    let token = host.as_ref().map(crate::ai_host::AiHost::token);
    out["scope"] = json!(
        scope
            .iter()
            .map(|path| redact::hide(path, token))
            .collect::<Vec<_>>()
    );
    out["scope_origin"] = json!(origin);
}

pub fn add_question(out: &mut Value, task: &crate::models::TaskRecord) {
    if task.status != TaskState::WaitingForUser || crate::repository::resume_pending(task) {
        return;
    }
    let Some(analysis) = &task.analysis else {
        return;
    };
    let host = crate::ai_host::AiHost::from_env().ok();
    let token = host.as_ref().map(crate::ai_host::AiHost::token);
    for (field, key) in [
        ("question", "user_question"),
        ("options", "user_options"),
        ("scope_paths", "user_scope_paths"),
    ] {
        if let Some(value) = analysis.get(key).filter(|value| !value.is_null()) {
            let mut shown = value.clone();
            redact::multiline_value(&mut shown, token);
            out[field] = shown;
        }
    }
}

/// Resposta da inscrição, com a posição observada na própria transação.
pub fn queued_status(task: &crate::models::TaskRecord, place: &QueuePlace) -> Value {
    let mut out = json!({
        "task_id": task.id,
        "status": if crate::repository::resume_pending(task) { task.status } else { TaskState::Queued },
        "terminal": false, "interrupted": false,
        "wait_reason": place.wait_reason,
        "resume_pending": crate::repository::resume_pending(task),
        "queue_position": place.position,
        "blocked_by": place.front.as_ref().map(|front| &front.id),
        "blocked_by_status": place.front.as_ref().map(|front| front.status),
        "blocked_reason": place.global_limit.map(|_| "global_limit").or_else(|| place.front.as_ref().map(|front| front.reason)),
        "message": queue_message(place), "error": null,
        "current_step": null, "current_suite_step": null,
        "chain": [], "current_stage": null,
        "next_poll_after_seconds": POLL_SECONDS,
    });
    add_scope(&mut out, task);
    out
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct StatusCursor {
    version: u8,
    task_id: String,
    state: TaskState,
    #[serde(default)]
    resume_pending: bool,
    iteration: i64,
    stage: Option<String>,
    transition: Option<i64>,
    stage_started: Option<i64>,
    pub(crate) interrupted: bool,
    pub(crate) paused: bool,
}

impl StatusCursor {
    pub(crate) fn decode(text: &str, id: &str) -> Result<Self> {
        serde_json::from_str::<Self>(text)
            .ok()
            .filter(|cursor| cursor.version == 1 && cursor.task_id == id)
            .ok_or_else(|| crate::Error::Usage("cursor inválido para esta tarefa".into()))
    }

    pub(crate) fn ready(&self) -> bool {
        self.state.is_terminal()
            || (self.state == TaskState::WaitingForUser && !self.resume_pending)
            || self.interrupted
            || self.paused
    }
}

pub(crate) fn status_cursor(repo: &Repository, project: &Path, id: &str) -> Result<StatusCursor> {
    let task = repo.require(id)?;
    let interrupted = is_interrupted(project, &task);
    Ok(StatusCursor {
        version: 1,
        task_id: task.id.clone(),
        state: task.status,
        resume_pending: crate::repository::resume_pending(&task),
        iteration: task.iteration,
        stage: repo.current_stage(id)?,
        transition: repo
            .last_event(id, "state_changed")?
            .map(|event| event.sequence),
        stage_started: repo
            .last_event(id, "subtask_started")?
            .map(|event| event.sequence),
        interrupted,
        paused: interrupted && checkpoint::paused(&task).is_some(),
    })
}

pub(crate) fn status_with_cursor(
    repo: &Repository,
    project: &Path,
    id: &str,
    cursor: &StatusCursor,
    details: bool,
) -> Result<Value> {
    let mut out = status_inner(repo, project, id, details)?;
    if !details {
        out["iteration"] = json!(cursor.iteration);
        if out.get("queue_position").is_none() {
            out["queue_position"] = Value::Null;
        }
    }
    let next_action = if cursor.state.is_terminal() {
        "orchestrator_result"
    } else if cursor.state == TaskState::WaitingForUser && !cursor.resume_pending {
        "orchestrator_message"
    } else if cursor.paused || cursor.interrupted {
        if checkpoint::can_recover(project, id, cursor.iteration) {
            "orchestrator_resume"
        } else {
            "orchestrator_cancel"
        }
    } else if matches!(
        out["blocked_reason"].as_str(),
        Some("waiting_for_user" | "paused" | "interrupted" | "stopped")
    ) {
        "Verifique a tarefa da frente indicada na mensagem."
    } else {
        "Chame orchestrator_status com wait_seconds: 50 e este cursor."
    };
    out["next_action"] = json!(next_action);
    out["cursor"] = json!(serde_json::to_string(cursor)?);
    Ok(out)
}

pub fn status(repo: &Repository, project: &Path, id: &str) -> Result<Value> {
    status_inner(repo, project, id, true)
}

fn status_inner(repo: &Repository, project: &Path, id: &str, details: bool) -> Result<Value> {
    let mut task = repo.require(id)?;
    if task.status == TaskState::Queued || crate::repository::resume_pending(&task) {
        if let Some(place) = repo.queue_place(id)? {
            let out = queued_status(&task, &place);
            return Ok(if details { out } else { compact_status(out) });
        }
        task = repo.require(id)?;
    }
    let events = repo.status_events(id)?;
    let terminal = task.status.is_terminal();
    let waiting = task.status == TaskState::WaitingForUser;
    let signal_age = events
        .last()
        .and_then(|e| DateTime::parse_from_rfc3339(&e.timestamp).ok())
        .map(|t| Utc::now().signed_duration_since(t).num_seconds().max(0));
    // O agente que começou e ainda não terminou.
    let active = events
        .iter()
        .rfind(|e| matches!(e.kind.as_str(), "agent_started" | "agent_completed"))
        .filter(|e| e.kind == "agent_started" && !terminal && !waiting);
    // O começo de um passo aparece em `current_step`; aqui ficam os concluídos.
    let progress: Vec<_> = events
        .iter()
        .filter(|e| is_progress(e) && e.data["phase"] != "started")
        .collect();
    let progress = &progress[progress.len().saturating_sub(12)..];
    let interrupted = is_interrupted(project, &task);
    let last_transition = events.iter().rfind(|e| e.kind == "state_changed");
    let last_suite_event = events
        .iter()
        .rfind(|e| {
            matches!(
                e.kind.as_str(),
                "test_started" | "test_completed" | "test_waiting"
            )
        })
        .filter(|e| {
            last_transition.is_none_or(|transition| e.sequence > transition.sequence)
                && !terminal
                && !waiting
                && !interrupted
                && !task.cancel_requested
        });
    let suite_wait = last_suite_event.filter(|e| e.kind == "test_waiting");
    let show_suite_wait = |out: &mut Value| -> Result<()> {
        if let Some(event) = suite_wait {
            out["wait_reason"] = event.data["wait_reason"].clone();
            out["blocked_by"] = event.data["blocked_by"].clone();
            if let Some(owner) = event.data["blocked_by"].as_str() {
                out["blocked_by_status"] = json!(repo.get(owner)?.map(|task| task.status));
            }
        }
        Ok(())
    };
    let active_suite = last_suite_event
        .filter(|e| {
            e.kind == "test_started"
                && e.data["command"]
                    .as_str()
                    .is_some_and(|command| !command.is_empty())
                && last_transition.is_none_or(|transition| e.sequence > transition.sequence)
                && !terminal
                && !waiting
                && !interrupted
                && !task.cancel_requested
        })
        .and_then(|e| {
            let started = DateTime::parse_from_rfc3339(&e.timestamp).ok()?;
            let elapsed = Utc::now()
                .signed_duration_since(started)
                .num_seconds()
                .max(0);
            Some((e, elapsed))
        });
    let paused = checkpoint::paused(&task).filter(|_| interrupted);
    let (step, suite_step) = steps(&task, &events, interrupted);
    let warnings = events
        .iter()
        .rfind(|e| e.kind == "scope_violation")
        .filter(|event| event.data["total"].as_u64().unwrap_or(0) > 0)
        .and_then(|event| event.data["summary"].as_str())
        .into_iter()
        .collect::<Vec<_>>();

    let message = match (terminal, waiting) {
        _ if interrupted && !checkpoint::can_recover(project, id, task.iteration) => {
            "A tarefa parou sem um ponto de retomada utilizável. Encerre-a com orchestrator_cancel."
                .to_owned()
        }
        _ if interrupted => paused.clone().unwrap_or_else(|| {
            "O processo da tarefa foi encerrado. Continue de onde parou com orchestrator_resume."
                .to_owned()
        }),
        (true, _) => "Terminou. Leia o resultado com orchestrator_result.".to_owned(),
        (_, true) => "A decisão é do usuário. Mostre a pergunta e as opções; não responda por ele. Envie a resposta do usuário com orchestrator_message.".to_owned(),
        _ if suite_wait.is_some() => suite_wait.map(summary).unwrap_or_default(),
        _ => match signal_age {
            Some(age) if age > 120 => format!(
                "Sem sinal de vida há {age} s; o normal são 30 s. O processo pode ter caído."
            ),
            _ => active_suite.map_or_else(
                || match (step["what"].as_str(), step["seconds"].as_i64()) {
                    (Some(what), Some(seconds)) => format!("Em andamento: {what}, há {seconds} s."),
                    _ => "Em andamento.".to_owned(),
                },
                |(event, elapsed)| {
                    let suite = redact::hide(&suite_summary(&event.data), None);
                    format!("{suite}, há {elapsed} s.")
                },
            ),
        },
    };
    if !details {
        let mut out = json!({
            "task_id": task.id, "status": task.status, "terminal": terminal,
            "interrupted": interrupted, "paused": paused.is_some(), "message": message,
            "iteration": task.iteration, "current_stage": repo.current_stage(id)?,
            "current_step": if suite_step.is_null() { step } else { suite_step },
            "queue_position": null,
        });
        add_question(&mut out, &task);
        out["warnings"] = json!(warnings);
        add_scope(&mut out, &task);
        show_suite_wait(&mut out)?;
        return Ok(out);
    }
    let chain = repo.list_chain(id)?;
    let current_stage = chain
        .iter()
        .find(|row| row["status"] == "RUNNING")
        .map(|row| row["stage"].clone());
    let mut out = json!({
        "chain": chain, "current_stage": current_stage,
        "task_id": task.id, "status": task.status, "terminal": terminal, "interrupted": interrupted,
        "message": message,
        "iteration": task.iteration,
        "maximum_iterations": task.constraints.maximum_iterations,
        "models": Models::of(&task.constraints),
        "active_role": active.and_then(|e| e.role.as_deref()),
        "active_model": active.map(|e| &e.data["model"]),
        "active_suite": active_suite.map(|(event, elapsed)| json!({
            // Eventos de versões anteriores foram gravados sem ocultar.
            "command": event.data["command"].as_str().map(|text| redact::hide(text, None)),
            "dir": event.data["dir"].as_str().map(|text| redact::hide(text, None)),
            "before_task": event.data["phase"] == "baseline:",
            "elapsed_seconds": elapsed,
        })),
        "current_step": step,
        "current_suite_step": suite_step,
        "last_signal_at": events.last().map(|e| &e.timestamp),
        "seconds_since_last_signal": signal_age,
        "progress": progress.iter().map(|e| compact(e)).collect::<Vec<_>>(),
        "last_score": task.last_score, "error": task.error,
        "started_at": task.created_at, "updated_at": task.updated_at,
        "log": log_path(project, id),
        "next_poll_after_seconds": if terminal || waiting || interrupted { 0 } else { POLL_SECONDS },
    });
    if paused.is_some() {
        out["paused"] = true.into();
        out["error"] = "ai_host_unavailable".into();
    }
    add_question(&mut out, &task);
    out["warnings"] = json!(warnings);
    add_scope(&mut out, &task);
    show_suite_wait(&mut out)?;
    Ok(out)
}

fn compact_status(mut out: Value) -> Value {
    if let Some(fields) = out.as_object_mut() {
        fields.retain(|key, _| {
            matches!(
                key.as_str(),
                "task_id"
                    | "status"
                    | "terminal"
                    | "current_stage"
                    | "current_step"
                    | "queue_position"
                    | "blocked_reason"
                    | "wait_reason"
                    | "resume_pending"
                    | "blocked_by"
                    | "scope"
                    | "scope_origin"
                    | "message"
            )
        });
    }
    out
}

pub fn events(repo: &Repository, id: &str, since: i64, limit: usize) -> Result<Value> {
    let task = repo.require(id)?;
    // O sinal de vida ocupa uma posição na página, mesmo quando fica fora da saída.
    let page = repo.event_page(id, since, limit)?;
    let recent = repo.status_events(id)?;
    let interrupted = is_interrupted(Path::new(&task.project_path), &task);
    let (step, suite_step) = steps(&task, &recent, interrupted);
    Ok(json!({
        "task_id": id,
        "current_step": step,
        "current_suite_step": suite_step,
        "last_signal_at": recent.last().map(|e| &e.timestamp),
        "next_sequence": page.last().map_or(since, |e| e.sequence),
        "events": page.iter().filter(|e| is_progress(e)).map(compact).collect::<Vec<_>>(),
    }))
}

/// Saída de `run --json`, incluindo a tarefa e a pergunta pendente.
pub fn run_result(summary: &crate::flow::Summary, host: &crate::ai_host::AiHost) -> Result<Value> {
    let mut out = serde_json::to_value(summary)?;
    out["task"] = serde_json::to_value(&summary.task)?;
    add_question(&mut out, &summary.task);
    redact::multiline_value(&mut out, Some(host.token()));
    Ok(out)
}

pub fn result(repo: &Repository, id: &str) -> Result<Value> {
    let task = repo.require(id)?;
    let paused = checkpoint::paused(&task);
    let find = || -> Result<_> {
        let list = repo.list_artifacts(id)?;
        Ok(list.into_iter().rfind(|a| {
            a.kind == RESULT_ARTIFACT
                // O resultado de uma parada deixa de valer quando a tarefa é retomada.
                && (paused.is_some() || a.meta.get("paused").is_none())
                && a.meta
                    .get("task_status")
                    .is_none_or(|status| status == task.status.as_str())
        }))
    };
    let mut found = find()?;
    // Quem executa grava o estado final e, logo depois, o resultado.
    for _ in 0..10 {
        if found.is_some() || !task.status.is_terminal() {
            break;
        }
        sleep(Duration::from_millis(100));
        found = find()?;
    }
    // A tarefa pode ter encerrado e gravado o digest enquanto esperávamos pelo artefato.
    let task = if found.is_some() && task.status.is_terminal() {
        repo.require(id)?
    } else {
        task
    };
    let mut out = json!({
        "task_id": task.id, "status": task.status, "terminal": task.status.is_terminal(),
        "error": task.error, "iteration": task.iteration, "last_score": task.last_score,
    });
    // Cancelada antes de terminar, ou executada pelo Python: não há resultado gravado.
    if let Some(last) = found {
        for (key, value) in last.meta.as_object().into_iter().flatten() {
            if key != "task_status" {
                out[key] = value.clone();
            }
        }
    }
    if task.status == TaskState::Cancelled {
        let artifacts = repo.list_artifacts(id)?;
        for key in ["warnings", "changed_files"] {
            let mut values = Vec::new();
            let mut present = false;
            for artifact in artifacts.iter().filter(|artifact| {
                artifact.kind == RESULT_ARTIFACT && artifact.meta["task_status"] == "CANCELLED"
            }) {
                if let Some(items) = artifact.meta[key].as_array() {
                    present = true;
                    for item in items {
                        if !values.contains(item) {
                            values.push(item.clone());
                        }
                    }
                }
            }
            if present {
                out[key] = json!(values);
            }
        }
    }
    if task.status == TaskState::Cancelled && out.get("changed_files").is_none() {
        out["changed_files"] = repo
            .list_artifacts(id)?
            .into_iter()
            .rev()
            .filter(|artifact| artifact.kind == RESULT_ARTIFACT)
            .find_map(|artifact| {
                artifact
                    .meta
                    .get("changed_files")
                    .filter(|files| files.is_array())
                    .cloned()
            })
            .unwrap_or_else(|| json!([]));
    }
    if let Some(digest) = task
        .analysis
        .as_ref()
        .and_then(|analysis| analysis["session_digest"].as_str())
    {
        out["session_digest"] = digest.into();
    }
    if !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        let path = crate::learnings::relative_path(id);
        if std::path::Path::new(&task.project_path)
            .join(&path)
            .is_file()
        {
            out["learning_path"] = path.into();
        }
    }
    if let Some(message) = paused {
        out["paused"] = true.into();
        out["message"] = message.into();
        out["error"] = "ai_host_unavailable".into();
    }
    add_question(&mut out, &task);
    if task.status == TaskState::WaitingForUser {
        out["message"] = "A decisão é do usuário. Mostre a pergunta e as opções; não responda por ele. Envie a resposta do usuário com orchestrator_message.".into();
    }
    add_scope(&mut out, &task);
    Ok(out)
}
