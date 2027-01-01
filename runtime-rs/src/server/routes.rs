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

pub(super) struct Activity {
    pub running: BTreeMap<String, usize>,
    pub pending: usize,
    pub ready: Vec<(Arc<Workspace>, String)>,
    pub queued: usize,
}

impl Activity {
    pub fn has_work(&self) -> bool {
        self.pending > 0 || self.running.values().any(|&count| count > 0)
    }
}

impl Engine {
    pub(super) fn activity(&self) -> Activity {
        let workspaces: Vec<_> = self.workspaces.lock().unwrap().values().cloned().collect();
        let mut activity = Activity {
            running: BTreeMap::new(),
            pending: 0,
            ready: Vec::new(),
            queued: 0,
        };
        let mut waiting_for_capacity = 0;
        for workspace in workspaces {
            let path = workspace.root.to_string_lossy();
            let snapshot = (|| -> Result<_> {
                let Some(repo) = Repository::open_read_only_with_timeout(
                    &database_path(&workspace.root),
                    std::time::Duration::from_millis(50),
                )?
                else {
                    return Ok((0, 0, Vec::new(), 0));
                };
                let (running, pending, free, queued) = repo.activity(&path)?;
                let ready = if free && queued > 0 {
                    repo.ready_task_ids(&path)?
                } else {
                    Vec::new()
                };
                Ok((running, pending, ready, queued))
            })();
            let (running, pending, ready, queued) = match snapshot {
                Ok((running, pending, ready, queued)) => {
                    self.activity_cache
                        .lock()
                        .unwrap()
                        .insert(workspace.id.clone(), (running, pending, queued));
                    (running, pending, ready, queued)
                }
                Err(_) => {
                    let held = crate::checkpoint::held_task_ids(&workspace.root)
                        .map_or(0, |ids| ids.len());
                    let (running, pending, queued) = self
                        .activity_cache
                        .lock()
                        .unwrap()
                        .get(&workspace.id)
                        .copied()
                        .unwrap_or_default();
                    (held.max(running), pending, Vec::new(), queued)
                }
            };
            activity.running.insert(workspace.id.clone(), running);
            activity.pending += pending;
            activity.queued += queued;
            if !ready.is_empty() {
                if pending == 0 {
                    waiting_for_capacity += queued;
                }
                activity
                    .ready
                    .extend(ready.into_iter().map(|id| (Arc::clone(&workspace), id)));
            }
        }
        // A ready queue is pending when another project occupies the last slot.
        // With a free slot, try_stop still attempts the head and can stop after a launch failure.
        if activity.running.values().sum::<usize>() >= self.global_limit {
            activity.pending += waiting_for_capacity;
        }
        activity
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
        drop(projects);
        self.publish_queue(AiHost::from_env().is_ok());
        self.scheduler.wake();
        Response(201, registration)
    }

    pub(super) fn websocket_request(
        &self,
        request: &Request,
    ) -> std::result::Result<(Arc<Workspace>, i64, String), Response> {
        let project = self.authenticate(request)?;
        let bad = || Response::error(400, "invalid_request");
        if request.version != 1
            || !request.header_has("upgrade", "websocket")
            || !request.header_has("connection", "upgrade")
        {
            return Err(bad());
        }
        let key = request.header("sec-websocket-key").ok_or_else(bad)?;
        if !data_encoding::BASE64
            .decode(key.as_bytes())
            .is_ok_and(|bytes| bytes.len() == 16)
        {
            return Err(bad());
        }
        let version = request.header("sec-websocket-version").ok_or_else(bad)?;
        if version.is_empty() || !version.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        if version != "13" {
            return Err(Response::error(426, "unsupported_websocket_version"));
        }
        let query = request
            .target
            .split_once('?')
            .map_or("", |(_, query)| query);
        Ok((
            project,
            since_sequence(query)?,
            tungstenite::handshake::derive_accept_key(key.as_bytes()),
        ))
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
        let result = path
            .strip_prefix("/v1/tasks/")
            .and_then(|tail| tail.strip_suffix("/result"))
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
                let Activity {
                    mut running,
                    pending,
                    ..
                } = self.activity();
                let mut activity = json!({"running_global": running.values().sum::<usize>(),
                    "pending": pending + operations, "workspaces": running.len(), "global_limit": self.global_limit});
                if !control && let Some(project) = &project {
                    running.retain(|id, _| id == &project.id);
                }
                if control || project.is_some() {
                    activity["running_by_workspace"] = json!(running);
                }
                return Response(
                    200,
                    json!({
                        "handshake": handshake(&self.fingerprint, &["http", "tasks", "multi_workspace", "workspace_scoped_tokens", "durable_event_replay", "websocket"]),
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
                return match self.try_stop(None) {
                    super::Stop::Active => Response::error(409, "work_active"),
                    super::Stop::Stopping { queued: 0 } => {
                        Response(202, json!({"status": "shutting_down"}))
                    }
                    super::Stop::Stopping { queued } => Response(
                        202,
                        json!({
                            "status": "shutting_down",
                            "queued_tasks": queued,
                            "warning": "As tarefas continuam gravadas na fila. Um novo run ou orchestrator_status retoma a fila."
                        }),
                    ),
                };
            }
            _ => (),
        }
        let get = matches!(method, "GET" | "HEAD");
        let read = get
            && (matches!(path, "/v1/workspaces" | "/v1/tasks" | "/v1/events")
                || task.is_some()
                || result.is_some());
        let write = method == "POST" && (path == "/v1/tasks" || cancel.is_some());
        if !read && !write {
            let known = matches!(
                path,
                "/v1/engine" | "/v1/workspaces" | "/v1/tasks" | "/v1/events" | "/v1/shutdown"
            ) || task.is_some()
                || result.is_some()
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
        if path == "/v1/workspaces" {
            return Response(200, json!({"workspaces": [project.record]}));
        }
        let since = if path == "/v1/events" {
            match since_sequence(query) {
                Ok(since) => since,
                Err(response) => return response,
            }
        } else {
            0
        };
        let load = || -> Result<Value> {
            let repo = Repository::open_read_only(&database_path(&project.root))?;
            if let Some(id) = result.or(task) {
                let repo = repo.ok_or_else(|| Error::TaskNotFound(id.to_owned()))?;
                super::tasks::owned_task(&repo, &project, id)?;
                if result.is_some() {
                    view::result(&repo, id)
                } else {
                    view::status(&repo, &project.root, id)
                }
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

fn since_sequence(query: &str) -> std::result::Result<i64, Response> {
    match query
        .split('&')
        .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
        .rfind(|(key, _)| *key == "since_sequence")
    {
        Some((_, value)) => value
            .trim()
            .parse::<i64>()
            .map(|n| n.max(0))
            .map_err(|_| invalid()),
        None => Ok(0),
    }
}

fn invalid() -> Response {
    Response(
        400,
        json!({"error": "invalid_request", "detail": "parâmetro inválido"}),
    )
}
