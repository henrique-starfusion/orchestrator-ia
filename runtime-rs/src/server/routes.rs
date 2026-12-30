//! Rotas do Engine Server. As consultas não avançam a fila nem criam o banco.

use super::{
    Engine,
    host::{RegistrationError, ReservedWorkspace, Workspace, endpoint},
    http::{Request, Response},
};
use crate::{
    Error, Result,
    ai_host::AiHost,
    handshake::handshake,
    redact,
    repository::{Repository, workspace_id},
    view,
    workspace::{database_path, resolve_project},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::Ordering},
};

impl Engine {
    pub(super) fn activity(&self) -> (BTreeMap<String, usize>, usize, Vec<Arc<Workspace>>) {
        let workspaces: Vec<_> = self.workspaces.lock().unwrap().values().cloned().collect();
        let mut running = BTreeMap::new();
        let mut pending = 0;
        let mut startable = Vec::new();
        for workspace in workspaces {
            let path = workspace.root.to_string_lossy();
            let snapshot = (|| -> Result<_> {
                let Some(repo) = Repository::open_read_only(&database_path(&workspace.root))?
                else {
                    return Ok((0, 0, false));
                };
                let (n, waiting, free) = repo.activity(&path)?;
                let ready = free && repo.next_pending_if_idle(&path, "")?.is_some();
                Ok((n, waiting, ready))
            })();
            let (n, waiting, ready) = snapshot.unwrap_or_else(|_| {
                (
                    crate::checkpoint::held_task_ids(&workspace.root).map_or(0, |ids| ids.len()),
                    0,
                    false,
                )
            });
            running.insert(workspace.id.clone(), n);
            pending += waiting;
            if ready {
                startable.push(workspace);
            }
        }
        (running, pending, startable)
    }

    fn authenticate_control(&self, request: &Request) -> std::result::Result<(), Response> {
        let token = request
            .header("x-orchestrator-control-token")
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Response::error(403, "control_token_required"))?;
        let projects = self.workspaces.lock().unwrap();
        if projects
            .get(&self.primary)
            .and_then(|p| p.control.as_ref())
            .is_some_and(|credential| credential.matches(token))
        {
            Ok(())
        } else {
            Err(Response::error(403, "control_token_mismatch"))
        }
    }

    fn authenticate(&self, request: &Request) -> std::result::Result<Arc<Workspace>, Response> {
        let id = request
            .header("x-orchestrator-workspace")
            .unwrap_or_default();
        let project = self
            .workspaces
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| Response::error(403, "workspace_not_registered"))?;
        let token = request
            .header("authorization")
            .and_then(|s| s.strip_prefix("Bearer "))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Response::error(403, "workspace_token_required"))?;
        if !project.credentials.matches(token) {
            return Err(Response::error(403, "workspace_token_scope_mismatch"));
        }
        Ok(project)
    }

    fn register(&self, body: &[u8]) -> Response {
        let Ok(value) = serde_json::from_slice::<Value>(body) else {
            return invalid();
        };
        let Some(path) = value
            .get("path")
            .and_then(Value::as_str)
            .filter(|p| std::path::Path::new(p.trim()).is_absolute())
        else {
            return invalid();
        };
        let Ok(root) = resolve_project(Some(path)) else {
            return invalid();
        };
        let id = workspace_id(&root.to_string_lossy());
        // Serialize registrations without blocking authentication or reads.
        let _registration = self.registration.lock().unwrap();
        if self.stopping.load(Ordering::Acquire) {
            return Response::error(503, "shutting_down");
        }
        if let Some(project) = self.workspaces.lock().unwrap().get(&id).cloned() {
            return Response(201, project.registration());
        }
        let reservation = match ReservedWorkspace::acquire(root) {
            Ok(reservation) => reservation,
            Err(RegistrationError::InUse(address)) => {
                return Response(
                    409,
                    json!({"error": "workspace_in_use", "endpoint": address.map(endpoint)}),
                );
            }
            Err(RegistrationError::Storage(_)) => return Response::error(500, "engine_error"),
        };
        let Ok(project) = reservation.publish(self.address, false) else {
            return Response::error(500, "engine_error");
        };
        let registration = project.registration();
        let mut projects = self.workspaces.lock().unwrap();
        if self.stopping.load(Ordering::Acquire) {
            return Response::error(503, "shutting_down");
        }
        if let Some(existing) = projects.get(&id).cloned() {
            drop(projects);
            return Response(201, existing.registration());
        }
        projects.insert(id, Arc::new(project));
        Response(201, registration)
    }

    pub(super) fn route(&self, request: &Request) -> Response {
        let (path, query) = request
            .target
            .split_once('?')
            .unwrap_or((&request.target, ""));
        let mut response = self.dispatch(request, path, query);
        let ai_host = AiHost::from_env().ok();
        let token = ai_host.as_ref().map(AiHost::token);
        if path == "/v1/events" && response.0 == 200 {
            redact::value(&mut response.1, token);
        } else {
            redact::multiline_value(&mut response.1, token);
        }
        response
    }

    fn dispatch(&self, request: &Request, path: &str, query: &str) -> Response {
        let method = request.method.as_str();
        let task = path
            .strip_prefix("/v1/tasks/")
            .filter(|id| !id.is_empty() && !id.contains('/'));
        let cancel = path
            .strip_prefix("/v1/tasks/")
            .and_then(|tail| tail.strip_suffix("/cancel"))
            .filter(|id| !id.is_empty() && !id.contains('/'));
        match (method, path) {
            ("GET" | "HEAD", "/v1/engine") => {
                let control = request.header("x-orchestrator-control-token").is_some();
                if control && let Err(response) = self.authenticate_control(request) {
                    return response;
                }
                let project = if request.header("authorization").is_some() {
                    match self.authenticate(request) {
                        Ok(project) => Some(project),
                        Err(response) => return response,
                    }
                } else {
                    None
                };
                let operations = *self.work.lock().unwrap();
                let (mut running, pending, _) = self.activity();
                let mut activity = json!({"running_global": running.values().sum::<usize>(),
                    "pending": pending + operations, "workspaces": running.len()});
                if !control && let Some(project) = &project {
                    running.retain(|id, _| id == &project.id);
                }
                if control || project.is_some() {
                    activity["running_by_workspace"] = json!(running);
                }
                return Response(
                    200,
                    json!({
                        "handshake": handshake(&self.fingerprint, &["http", "tasks", "multi_workspace", "workspace_scoped_tokens", "durable_event_replay"]),
                        "activity": activity
                    }),
                );
            }
            ("POST", "/v1/workspaces" | "/v1/shutdown") => {
                if let Err(response) = self.authenticate_control(request) {
                    return response;
                }
                if path == "/v1/workspaces" {
                    return self.register(&request.body);
                }
                if !self.try_stop(None) {
                    return Response::error(409, "work_active");
                }
                return Response(202, json!({"status": "shutting_down"}));
            }
            _ => (),
        }
        let get = matches!(method, "GET" | "HEAD");
        let read = get
            && (matches!(path, "/v1/workspaces" | "/v1/tasks" | "/v1/events") || task.is_some());
        let write = method == "POST" && (path == "/v1/tasks" || cancel.is_some());
        let unavailable = get
            && path == "/v1/events"
            && request
                .header("upgrade")
                .is_some_and(|kind| kind.eq_ignore_ascii_case("websocket"));
        if !read && !write && !unavailable {
            let known = matches!(
                path,
                "/v1/engine" | "/v1/workspaces" | "/v1/tasks" | "/v1/events" | "/v1/shutdown"
            ) || task.is_some()
                || cancel.is_some();
            return if known {
                Response::error(405, "method_not_allowed")
            } else {
                Response::error(404, "not_found")
            };
        }
        let project = match self.authenticate(request) {
            Ok(project) => project,
            Err(response) => return response,
        };
        if write {
            return match cancel {
                Some(id) => self.cancel_task(&project, id, &request.body),
                None => self.create_task(&project, &request.body),
            };
        }
        if unavailable {
            return Response::error(501, "not_implemented");
        }
        if path == "/v1/workspaces" {
            return Response(200, json!({"workspaces": [project.record]}));
        }
        let since = if path == "/v1/events" {
            match query
                .split('&')
                .filter_map(|pair| pair.split_once('='))
                .rfind(|(key, _)| *key == "since_sequence")
                .map(|(_, value)| value.trim().parse::<i64>())
            {
                Some(Ok(since)) => since.max(0),
                Some(Err(_)) => return invalid(),
                None => 0,
            }
        } else {
            0
        };
        let load = || -> Result<Value> {
            let repo = Repository::open_read_only(&database_path(&project.root))?;
            if let Some(id) = task {
                let repo = repo.ok_or_else(|| Error::TaskNotFound(id.to_owned()))?;
                super::tasks::owned_task(&repo, &project, id)?;
                view::status(&repo, &project.root, id)
            } else if path == "/v1/tasks" {
                let tasks = repo.map_or(Ok(Vec::new()), |repo| {
                    repo.workspace_tasks(&project.root.to_string_lossy())
                })?;
                Ok(json!({"tasks": tasks}))
            } else {
                let events = repo.map_or(Ok(Vec::new()), |repo| {
                    repo.workspace_events(&project.id, since)
                })?;
                Ok(json!({"events": events}))
            }
        };
        match load() {
            Ok(value) => Response(200, value),
            Err(Error::TaskNotFound(_)) => Response::error(404, "task_not_found"),
            Err(_) => Response(
                500,
                json!({"error": "workspace_operation_failed", "workspace_id": project.id, "detail": "não foi possível ler o banco do workspace"}),
            ),
        }
    }
}

fn invalid() -> Response {
    Response(
        400,
        json!({"error": "invalid_request", "detail": "parâmetro inválido"}),
    )
}
