//! Como está uma tarefa e o que ela entregou, lido do banco: quem consulta não é quem executa.

use crate::{
    Result,
    background::log_path,
    checkpoint::{self, is_interrupted},
    flow::{Models, RESULT_ARTIFACT},
    repository::{Repository, StoredEvent},
    state::TaskState,
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::{path::Path, thread::sleep, time::Duration};

/// Sinal de vida do dono, a cada 30 s: conta para a idade do sinal, não como progresso.
const HEARTBEAT_EVENT: &str = "loop_progress";
const POLL_SECONDS: u32 = 30;

fn summary(event: &StoredEvent) -> String {
    let data = &event.data;
    let field = |name: &str| data[name].as_str().filter(|s| !s.is_empty());
    match event.kind.as_str() {
        "agent_progress" => format!(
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
    let phase = if data["phase"] == "baseline:" {
        "antes da tarefa"
    } else {
        "depois da execução"
    };
    format!("Rodando `{command}` em {dir}, {phase}")
}

fn compact(event: &StoredEvent) -> Value {
    json!({
        "sequence": event.sequence, "timestamp": event.timestamp, "type": event.kind,
        "role": event.role, "agent": event.agent, "summary": summary(event),
    })
}

fn is_progress(event: &StoredEvent) -> bool {
    event.kind != HEARTBEAT_EVENT
}

pub fn status(repo: &Repository, project: &Path, id: &str) -> Result<Value> {
    let task = repo.require(id)?;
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
    let progress: Vec<_> = events.iter().filter(|e| is_progress(e)).collect();
    let progress = &progress[progress.len().saturating_sub(12)..];
    let interrupted = is_interrupted(project, &task);
    let last_transition = events.iter().rfind(|e| e.kind == "state_changed");
    let active_suite = events
        .iter()
        .rfind(|e| matches!(e.kind.as_str(), "test_started" | "test_completed"))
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
    let analysis = task.analysis.unwrap_or_default();

    let message = match (terminal, waiting) {
        _ if interrupted => paused.clone().unwrap_or_else(|| {
            "O processo da tarefa foi encerrado. Continue de onde parou com orchestrator_resume."
                .to_owned()
        }),
        (true, _) => "Terminou. Leia o resultado com orchestrator_result.".to_owned(),
        (_, true) => "Espera uma decisão. Responda com orchestrator_message.".to_owned(),
        _ => match signal_age {
            Some(age) if age > 120 => format!(
                "Sem sinal de vida há {age} s; o normal são 30 s. O processo pode ter caído."
            ),
            _ => active_suite.map_or_else(
                || "Em andamento.".to_owned(),
                |(event, elapsed)| format!("{}, há {elapsed} s.", suite_summary(&event.data)),
            ),
        },
    };
    let mut out = json!({
        "task_id": task.id, "status": task.status, "terminal": terminal, "interrupted": interrupted,
        "message": message,
        "iteration": task.iteration,
        "maximum_iterations": task.constraints.maximum_iterations,
        "models": Models::of(&task.constraints),
        "active_role": active.and_then(|e| e.role.as_deref()),
        "active_model": active.map(|e| &e.data["model"]),
        "active_suite": active_suite.map(|(event, elapsed)| json!({
            "command": event.data["command"],
            "dir": event.data["dir"],
            "before_task": event.data["phase"] == "baseline:",
            "elapsed_seconds": elapsed,
        })),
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
    if waiting {
        out["question"] = analysis["user_question"].clone();
        out["options"] = analysis["user_options"].clone();
    }
    Ok(out)
}

pub fn events(repo: &Repository, id: &str, since: i64, limit: usize) -> Result<Value> {
    repo.require(id)?;
    // O sinal de vida ocupa uma posição na página, mesmo quando fica fora da saída.
    let page = repo.event_page(id, since, limit)?;
    Ok(json!({
        "task_id": id,
        "next_sequence": page.last().map_or(since, |e| e.sequence),
        "events": page.iter().filter(|e| is_progress(e)).map(compact).collect::<Vec<_>>(),
    }))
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
    if let Some(message) = paused {
        out["paused"] = true.into();
        out["message"] = message.into();
        out["error"] = "ai_host_unavailable".into();
    }
    Ok(out)
}
