//! Validação e operações HTTP de escrita sobre tarefas do workspace autenticado.

use super::{Engine, host::Workspace, http::Response};
use crate::{
    Error, Result,
    background::{self, SubmitError},
    checkpoint,
    models::TaskRecord,
    repository::{Repository, WhenBusy, workspace_id},
    request::NewTask,
    workspace::database_path,
};
use serde_json::{Value, json};

fn field_error(field: &str, message: &str) -> Response {
    Response(
        422,
        json!({"error":"invalid_request", "details":[{"loc":[field], "msg":message}]}),
    )
}

fn object(body: &[u8]) -> std::result::Result<Value, Response> {
    let value: Value =
        serde_json::from_slice(body).map_err(|_| Response::error(400, "invalid_request"))?;
    if !value.is_object() {
        return Err(field_error("body", "esperado um objeto JSON"));
    }
    Ok(value)
}

fn string(value: &Value, field: &str) -> std::result::Result<Option<String>, Response> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        _ => Err(field_error(field, "esperado texto")),
    }
}

fn limit(value: &Value, field: &str, minimum: i64) -> std::result::Result<Option<i64>, Response> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .filter(|n| *n >= minimum)
            .map(Some)
            .ok_or_else(|| {
                field_error(field, &format!("esperado inteiro de pelo menos {minimum}"))
            }),
    }
}

fn role(value: &Value, field: &str) -> std::result::Result<Option<String>, Response> {
    let model = string(value, field)?;
    if model.as_ref().is_some_and(|model| {
        let mut parts = model.split('/');
        parts.next().is_none_or(str::is_empty)
            || parts.next().is_some_and(str::is_empty)
            || parts.next().is_some()
            || model.chars().any(char::is_whitespace)
    }) {
        return Err(field_error(field, "esperado provedor ou provedor/modelo"));
    }
    Ok(model)
}

fn parse_task(body: &[u8]) -> std::result::Result<NewTask, Response> {
    let value = object(body)?;
    let scope = match value.get("scope") {
        None => Vec::new(),
        Some(value) => serde_json::from_value::<Vec<String>>(value.clone())
            .map_err(|_| field_error("scope", "esperada lista de textos"))?,
    };
    let scope = crate::scope::declare(&scope).map_err(|error| {
        let host = crate::ai_host::AiHost::from_env().ok();
        field_error(
            "scope",
            &crate::redact::hide(&error, host.as_ref().map(crate::ai_host::AiHost::token)),
        )
    })?;
    for (field, default) in [("profile", json!("balanced")), ("dry_run", json!(false))] {
        if value.get(field).is_some_and(|value| value != &default) {
            return Err(field_error(
                field,
                "campo não suportado fora do valor padrão",
            ));
        }
    }
    let prompt = string(&value, "objective")?
        .filter(|text| !text.trim().is_empty() && text.chars().count() <= 100_000)
        .ok_or_else(|| {
            field_error(
                "objective",
                "esperado texto de 1 a 100000 caracteres, não só espaços",
            )
        })?;
    Ok(NewTask {
        prompt,
        scope,
        planner: role(&value, "planner")?,
        executor: role(&value, "executor")?,
        validator: role(&value, "validator")?,
        maximum_iterations: limit(&value, "maximum_iterations", 1)?,
        maximum_duration_seconds: limit(&value, "maximum_duration_seconds", 60)?,
    })
}

pub(super) fn owned_task(repo: &Repository, project: &Workspace, id: &str) -> Result<TaskRecord> {
    let task = repo.require(id)?;
    if workspace_id(&task.project_path) != project.id {
        return Err(Error::TaskNotFound(id.into()));
    }
    Ok(task)
}

fn operation_error(project: &Workspace) -> Response {
    Response(
        500,
        json!({"error":"workspace_operation_failed", "workspace_id":project.id,
        "detail":"não foi possível gravar no banco do workspace"}),
    )
}

impl Engine {
    pub(super) fn create_task(&self, project: &Workspace, body: &[u8]) -> Response {
        let task = match parse_task(body) {
            Ok(task) => task,
            Err(response) => return response,
        };
        let Some(_work) = self.begin_work() else {
            return Response::error(503, "shutting_down");
        };
        let reservation = self.scheduler.admit(self, project);
        let admission = if reservation.is_some() {
            WhenBusy::Queue
        } else {
            WhenBusy::GlobalLimit(self.global_limit)
        };
        let submitted = background::submit_with_admission(&project.root, task, admission, false);
        drop(reservation);
        self.scheduler.wake();
        match submitted {
            Ok(submission) => Response(202, json!(submission.task)),
            Err(SubmitError::Host(_)) => Response(
                503,
                json!({"error":"ai_host_not_configured",
                "detail":"configure o ai-host antes de criar tarefas"}),
            ),
            Err(SubmitError::InvalidTask(_)) => field_error(
                "validator",
                "verifique os papéis: executor e validador precisam usar provedores diferentes",
            ),
            Err(SubmitError::Policies(_)) => Response(
                500,
                json!({"error":"workspace_operation_failed", "workspace_id":project.id,
                "detail":"não foi possível ler .orchestrator/config/policies.json"}),
            ),
            Err(SubmitError::Storage(_)) => operation_error(project),
            Err(SubmitError::AfterRegistration { task_id, error }) => Response(
                500,
                json!({"error":"task_start_failed", "task_id":task_id, "detail":error.to_string()}),
            ),
        }
    }

    pub(super) fn cancel_task(&self, project: &Workspace, id: &str, body: &[u8]) -> Response {
        let reason = if body.is_empty() {
            Ok(None)
        } else {
            object(body).and_then(|value| string(&value, "reason"))
        };
        let reason = match reason {
            Ok(ref reason) => reason
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .unwrap_or("cancel requested by Engine Client"),
            Err(response) => return response,
        };
        let Some(_work) = self.begin_work() else {
            return Response::error(503, "shutting_down");
        };
        let cancelled = || -> Result<_> {
            let database = database_path(&project.root);
            let repo = Repository::open_read_only(&database)?
                .ok_or_else(|| Error::TaskNotFound(id.into()))?;
            owned_task(&repo, project, id)?;
            drop(repo);
            let mut repo = Repository::open(&database)?;
            let task = checkpoint::cancel(&mut repo, &project.root, id, reason)?;
            let task = if task.status.is_terminal() {
                repo.record_cancel_request(id, reason)?
            } else {
                task
            };
            if crate::ai_host::AiHost::from_env().is_err() {
                background::advance(&project.root, "");
            }
            self.scheduler.wake();
            Ok(task)
        };
        match cancelled() {
            Ok(task) => Response(200, json!(task)),
            Err(Error::TaskNotFound(_)) => Response::error(404, "task_not_found"),
            Err(Error::TaskOwned(_)) => Response::error(409, "task_owned"),
            Err(_) => operation_error(project),
        }
    }
}
