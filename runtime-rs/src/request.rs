//! O que chega pela linha de comando ou pelo MCP, transformado em tarefa.

use crate::{
    Error, Result, flow::Models, models::TaskRecord, policies::Policies, repository::Repository,
    state::TaskState, text, workspace::database_path,
};
use std::{fs, path::Path};

pub struct NewTask {
    pub prompt: String,
    pub scope: Vec<String>,
    pub planner: Option<String>,
    pub executor: Option<String>,
    pub validator: Option<String>,
    pub maximum_iterations: Option<i64>,
    pub maximum_duration_seconds: Option<i64>,
}

impl NewTask {
    pub fn into_task(self, project: &Path, policies: &Policies) -> Result<TaskRecord> {
        let prompt = text::repair_mojibake(&self.prompt);
        if prompt.trim().is_empty() {
            return Err(Error::Usage("o pedido está vazio".into()));
        }
        let scope = crate::scope::declare(&self.scope).map_err(|error| {
            let host = crate::ai_host::AiHost::from_env().ok();
            Error::Usage(crate::redact::hide(
                &error,
                host.as_ref().map(crate::ai_host::AiHost::token),
            ))
        })?;
        let mut task = TaskRecord::new(&prompt, &project.to_string_lossy());
        let limits = &mut task.constraints;
        limits.scope = scope;
        limits.maximum_iterations = self
            .maximum_iterations
            .unwrap_or(policies.maximum_iterations);
        limits.maximum_duration_seconds = self
            .maximum_duration_seconds
            .unwrap_or(policies.maximum_duration_seconds);
        if limits.maximum_iterations < 1 || limits.maximum_duration_seconds < 60 {
            return Err(Error::Usage(
                "o mínimo é 1 volta e 60 segundos de prazo".into(),
            ));
        }
        limits.planner = self.planner;
        limits.executor = self.executor;
        limits.validator = self.validator;
        Models::of(limits).check()?;
        Ok(task)
    }
}

/// Abre o banco do projeto, criando a pasta se preciso.
pub fn open(project: &Path) -> Result<Repository> {
    let database = database_path(project);
    if let Some(folder) = database.parent() {
        fs::create_dir_all(folder)?;
    }
    Repository::open(&database)
}

/// Grava a resposta à pergunta de uma tarefa. Quem a executa em seguida a lê do banco.
pub fn answer(repo: &mut Repository, id: &str, message: &str) -> Result<TaskRecord> {
    let mut task = repo.require(id)?;
    if task.status != TaskState::WaitingForUser {
        return Err(Error::Usage(format!(
            "a tarefa {id} está em {}; só se responde a WAITING_FOR_USER",
            task.status
        )));
    }
    if message.trim().is_empty() {
        return Err(Error::Usage("a resposta está vazia".into()));
    }
    let analysis = task.analysis.get_or_insert_default();
    analysis["user_message"] = text::repair_mojibake(message).into();
    repo.save(&mut task)?;
    Ok(task)
}
