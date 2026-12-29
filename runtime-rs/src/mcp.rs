//! Servidor MCP por stdio, para o Claude e outros clientes usarem o orquestrador direto.
//!
//! Atende as revisões que abrem com `initialize`. Um cliente da revisão de 2026 sonda com
//! `server/discover`, recebe "método desconhecido" e volta ao `initialize`, como a
//! especificação prevê. As ferramentas têm os nomes do servidor em Python (`mcp/server.py`).

use crate::{
    Error, Result,
    ai_host::AiHost,
    background, checkpoint,
    policies::Policies,
    repository::{Registration, Repository, WhenBusy},
    request::{self, NewTask},
    view, workspace,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{BufRead, Write},
    path::{Path, PathBuf},
};

const REVISIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "Orquestrador de tarefas de código: planeja, desenvolve, testa, \
valida com um modelo de outro provedor e corrige. Os arquivos são alterados nesta máquina. \
Chame orchestrator_run, acompanhe com orchestrator_status no intervalo indicado em \
next_poll_after_seconds e leia orchestrator_result no fim. Se o projeto estiver ocupado, a tarefa \
entra na fila por ordem de chegada. orchestrator_status também pode recuperar uma fila parada. \
A tarefa roda em um processo próprio \
e continua mesmo que esta sessão termine; se ainda assim cair, use orchestrator_resume. Se ela \
parar porque o ai-host não respondeu (`paused`), use orchestrator_resume quando ele voltar. \
Só COMPLETED é sucesso.";

/// Atende até o cliente fechar a entrada. `project` é o padrão e o limite de `workspace`.
pub fn serve(project: Option<&str>, input: impl BufRead, mut output: impl Write) -> Result<()> {
    for line in input.split(b'\n') {
        let line = line?;
        if line.trim_ascii().is_empty() {
            continue;
        }
        let reply = match serde_json::from_slice::<Value>(&line) {
            Ok(message) => handle(project, &message),
            Err(e) => {
                Some(json!({"id": null, "error": {"code": -32700, "message": e.to_string()}}))
            }
        };
        if let Some(mut reply) = reply {
            reply["jsonrpc"] = "2.0".into();
            writeln!(output, "{reply}")?;
            output.flush()?;
        }
    }
    Ok(())
}

/// `None` para notificação ou resposta, que não se respondem.
fn handle(project: Option<&str>, message: &Value) -> Option<Value> {
    let id = message.get("id")?;
    let method = message["method"].as_str()?;
    let params = &message["params"];
    let result = match method {
        "initialize" => {
            let asked = params["protocolVersion"].as_str().unwrap_or_default();
            let revision = REVISIONS.iter().find(|r| **r == asked);
            json!({
                "protocolVersion": revision.unwrap_or(&REVISIONS[0]),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "orchestrator-ia", "version": env!("CARGO_PKG_VERSION")},
                "instructions": INSTRUCTIONS,
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or_default();
            match call(project, name, &params["arguments"]) {
                // Erro da ferramenta vai no resultado, para o modelo ler e se corrigir.
                Some(result) => {
                    let (text, failed) = match result {
                        Ok(value) => (value.to_string(), false),
                        Err(error) => (error.to_string(), true),
                    };
                    json!({"content": [{"type": "text", "text": text}], "isError": failed})
                }
                None => {
                    let text = format!("ferramenta desconhecida: {name}");
                    return Some(json!({"id": id, "error": {"code": -32602, "message": text}}));
                }
            }
        }
        _ => {
            let text = format!("método desconhecido: {method}");
            return Some(json!({"id": id, "error": {"code": -32601, "message": text}}));
        }
    };
    Some(json!({"id": id, "result": result}))
}

#[derive(Deserialize)]
struct RunArgs {
    objective: String,
    workspace: Option<String>,
    planner: Option<String>,
    executor: Option<String>,
    validator: Option<String>,
    queue: Option<bool>,
    #[serde(default)]
    constraints: Limits,
}

#[derive(Default, Deserialize)]
struct Limits {
    maximum_iterations: Option<i64>,
    maximum_duration_seconds: Option<i64>,
}

#[derive(Deserialize)]
struct TaskArgs {
    task_id: String,
    workspace: Option<String>,
    #[serde(default)]
    since_sequence: i64,
    limit: Option<usize>,
    #[serde(default)]
    message: String,
    #[serde(default)]
    reason: String,
}

fn tools() -> Value {
    let text = |about: &str| json!({"type": "string", "description": about});
    let workspace = text("Pasta do projeto. O padrão é o projeto em que o servidor foi aberto.");
    let model = |role: &str| {
        text(&format!(
            "{role}: `claude`, `codex` ou um modelo do catálogo."
        ))
    };
    let task = |extra: Value| {
        let mut properties = json!({
            "task_id": text("O id devolvido por orchestrator_run."), "workspace": workspace,
        });
        for (key, value) in extra.as_object().into_iter().flatten() {
            properties[key] = value.clone();
        }
        properties
    };
    let tool = |name: &str, about: &str, read_only: bool, properties: Value, required: Value| {
        json!({
            "name": name, "description": about,
            "inputSchema": {"type": "object", "properties": properties, "required": required},
            "annotations": {"readOnlyHint": read_only},
        })
    };
    json!([
        tool(
            "orchestrator_run",
            "Executa uma tarefa de código do começo ao fim: planeja, desenvolve, testa, valida e \
             corrige. Use para alterar código, corrigir bug, criar teste ou qualquer pedido com \
             critérios de aceitação. Volta logo, com o task_id; a tarefa segue sozinha. Altera \
             arquivos do projeto e não faz commit.",
            false,
            json!({
                "objective": text("O pedido completo, com os critérios de aceitação."),
                "workspace": workspace,
                "planner": model("Quem planeja"),
                "executor": model("Quem desenvolve e corrige"),
                "validator": model("Quem valida. Precisa ser de outro provedor"),
                "queue": {"type": "boolean", "default": true, "description": "Enfileira se o projeto estiver ocupado. Use false para recusar."},
                "constraints": {"type": "object", "properties": {
                    "maximum_iterations": {"type": "integer", "minimum": 1},
                    "maximum_duration_seconds": {"type": "integer", "minimum": 60},
                }},
            }),
            json!(["objective"])
        ),
        tool(
            "orchestrator_status",
            "Estado de uma tarefa, passo em andamento e há quanto tempo ele roda (`current_step` e `current_suite_step`), últimos passos e há quanto tempo ela deu sinal \
             de vida. Traz a pergunta quando a tarefa espera uma decisão e a posição quando está na fila. Pode iniciar a próxima tarefa se a fila estiver parada.",
            false,
            task(json!({})),
            json!(["task_id"])
        ),
        tool(
            "orchestrator_events",
            "Os passos de uma tarefa, a partir de uma posição, com o passo em andamento e o horário do último sinal.",
            true,
            task(json!({
                "since_sequence": {"type": "integer", "description": "next_sequence da chamada anterior."},
                "limit": {"type": "integer", "minimum": 1, "maximum": 500},
            })),
            json!(["task_id"])
        ),
        tool(
            "orchestrator_result",
            "O que a tarefa entregou: relato, arquivos alterados, testes, veredito e avisos.",
            true,
            task(json!({})),
            json!(["task_id"])
        ),
        tool(
            "orchestrator_message",
            "Responde à pergunta de uma tarefa em WAITING_FOR_USER, e ela continua.",
            false,
            task(json!({"message": text("A decisão.")})),
            json!(["task_id", "message"])
        ),
        tool(
            "orchestrator_resume",
            "Continua uma tarefa cujo processo foi encerrado no meio (`interrupted` em \
             orchestrator_status) ou que parou porque o ai-host não respondeu (`paused`), \
             aproveitando o plano e o que já foi alterado.",
            false,
            task(json!({})),
            json!(["task_id"])
        ),
        tool(
            "orchestrator_cancel",
            "Cancela uma tarefa. O que ela já alterou nos arquivos fica.",
            false,
            task(json!({"reason": text("O motivo, para o registro.")})),
            json!(["task_id"])
        ),
        tool(
            "orchestrator_health",
            "Confere o projeto, o banco e o acesso ao ai-host (endereço, certificado e token), \
             sem usar um modelo.",
            true,
            json!({"workspace": workspace}),
            json!([])
        ),
    ])
}

/// `None` se a ferramenta não existe.
fn call(project: Option<&str>, name: &str, arguments: &Value) -> Option<Result<Value>> {
    Some(match name {
        "orchestrator_run" => run(project, arguments),
        "orchestrator_health" => {
            locate(project, arguments["workspace"].as_str()).map(|project| health(&project))
        }
        "orchestrator_status" => on_task(project, arguments, |repo, project, a| {
            repo.require(&a.task_id)?;
            background::advance(project, "");
            view::status(repo, project, &a.task_id)
        }),
        "orchestrator_events" => on_task(project, arguments, |repo, _, a| {
            let limit = a.limit.unwrap_or(100).clamp(1, 500);
            view::events(repo, &a.task_id, a.since_sequence, limit)
        }),
        "orchestrator_result" => on_task(project, arguments, |repo, _, a| {
            view::result(repo, &a.task_id)
        }),
        "orchestrator_message" => on_task(project, arguments, |repo, project, a| {
            AiHost::from_env()?;
            let task = request::answer(repo, &a.task_id, &a.message)?;
            started(repo, project, &task)
        }),
        "orchestrator_resume" => on_task(project, arguments, |repo, project, a| {
            AiHost::from_env()?;
            let task = checkpoint::interrupted(repo, project, &a.task_id)?;
            started(repo, project, &task)
        }),
        "orchestrator_cancel" => on_task(project, arguments, |repo, project, a| {
            let reason = match a.reason.trim() {
                "" => "cancelada pelo cliente MCP",
                reason => reason,
            };
            let task = checkpoint::cancel(repo, project, &a.task_id, reason)?;
            background::advance(project, "");
            Ok(json!({"task_id": task.id, "status": task.status}))
        }),
        _ => return None,
    })
}

fn parse<T: for<'a> Deserialize<'a>>(arguments: &Value) -> Result<T> {
    T::deserialize(arguments).map_err(|e| Error::Usage(e.to_string()))
}

/// Um pedido não leva o servidor para fora do projeto em que ele foi aberto.
fn locate(project: Option<&str>, asked: Option<&str>) -> Result<PathBuf> {
    let Some(asked) = asked.filter(|w| !w.trim().is_empty()) else {
        return workspace::resolve_project(project);
    };
    let asked = workspace::resolve_project(Some(asked))?;
    let limit = workspace::locate(project)?;
    if asked.starts_with(&limit) {
        return Ok(asked);
    }
    Err(Error::Usage(format!(
        "{} fica fora do projeto deste servidor, {}",
        asked.display(),
        limit.display()
    )))
}

fn on_task(
    project: Option<&str>,
    arguments: &Value,
    act: impl FnOnce(&mut Repository, &Path, &TaskArgs) -> Result<Value>,
) -> Result<Value> {
    let args: TaskArgs = parse(arguments)?;
    let project = locate(project, args.workspace.as_deref())?;
    let database = workspace::database_path(&project);
    if !database.is_file() {
        return Err(Error::TaskNotFound(args.task_id));
    }
    act(&mut Repository::open(&database)?, &project, &args)
}

fn run(project: Option<&str>, arguments: &Value) -> Result<Value> {
    let args: RunArgs = parse(arguments)?;
    let project = locate(project, args.workspace.as_deref())?;
    // Antes de gravar a tarefa: sem acesso ao ai-host ela só nasceria para falhar.
    AiHost::from_env()?;
    let request = NewTask {
        prompt: args.objective,
        planner: args.planner,
        executor: args.executor,
        validator: args.validator,
        maximum_iterations: args.constraints.maximum_iterations,
        maximum_duration_seconds: args.constraints.maximum_duration_seconds,
    };
    let task = request.into_task(&project, &Policies::load(&project)?)?;
    let mut repo = request::open(&project)?;
    let when_busy = if args.queue == Some(false) {
        WhenBusy::Refuse
    } else {
        WhenBusy::Queue
    };
    let registered = repo.register(&task, when_busy);
    background::advance(&project, "");
    match registered? {
        Registration::Ready => started(&repo, &project, &task),
        Registration::Queued(place) => Ok(view::queued_status(&task.id, &place)),
    }
}

fn started(repo: &Repository, project: &Path, task: &crate::models::TaskRecord) -> Result<Value> {
    let (task, warning) = background::start(repo, project, task)?;
    Ok(json!({
        "task_id": task.id, "status": task.status, "error": task.error, "warning": warning,
        "models": crate::flow::Models::of(&task.constraints),
        "message": "Acompanhe com orchestrator_status e leia orchestrator_result no fim.",
        "next_poll_after_seconds": 30,
    }))
}

pub fn health(project: &Path) -> Value {
    let database = workspace::database_path(project);
    let database = match Repository::open_read_only(&database) {
        Ok(Some(_)) => json!("ok"),
        Ok(None) => json!("ainda não existe; é criado na primeira tarefa"),
        Err(error) => json!({"error": error.to_string()}),
    };
    let models = AiHost::from_env().and_then(|host| Ok(host.models()?));
    let healthy = models.is_ok() && database.is_string();
    json!({
        "status": if healthy { "healthy" } else { "unavailable" },
        "version": env!("CARGO_PKG_VERSION"), "project": project, "database": database,
        "ai_host": match models {
            Ok(models) => json!({"models": models}),
            Err(error) => json!({"error": error.to_string()}),
        },
    })
}
