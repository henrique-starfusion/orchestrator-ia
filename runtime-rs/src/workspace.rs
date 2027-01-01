//! Qual projeto atender (`config.py::resolve_default_workspace`).

use crate::{Error, Result};
use std::{
    env,
    path::{Path, PathBuf},
};

fn resolve(path: &str) -> PathBuf {
    let trimmed = path.trim();
    let expanded = match trimmed.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => env::home_dir()
            .map(|home| home.join(rest.trim_start_matches(['/', '\\'])))
            .unwrap_or_else(|| trimmed.into()),
        _ => trimmed.into(),
    };
    // dunce evita o prefixo `\\?\` do Windows, que não casaria com o caminho gravado pelo Python.
    dunce::canonicalize(&expanded)
        .or_else(|_| std::path::absolute(&expanded))
        .unwrap_or(expanded)
}

fn installed(path: &Path) -> bool {
    path.join(".orchestrator").is_dir()
}

/// Ordem: argumento, `ORCHESTRATOR_PROJECT`/`ORCHESTRATOR_WORKSPACE`,
/// `WORKSPACE_FOLDER_PATHS` (Cursor), diretório atual e seus pais.
pub fn resolve_project(explicit: Option<&str>) -> Result<PathBuf> {
    let project = locate(explicit)?;
    if installed(&project) {
        Ok(project)
    } else {
        Err(Error::Workspace(format!(
            ".orchestrator/ ausente em {}. Rode 'orchestrator install' primeiro.",
            project.display()
        )))
    }
}

/// Como `resolve_project`, sem exigir que o orquestrador esteja instalado nele.
pub fn locate(explicit: Option<&str>) -> Result<PathBuf> {
    if let Some(path) = explicit.filter(|p| !p.trim().is_empty()) {
        return Ok(resolve(path));
    }
    let var = |name| {
        env::var(name)
            .ok()
            .filter(|v: &String| !v.trim().is_empty())
    };
    for name in ["ORCHESTRATOR_PROJECT", "ORCHESTRATOR_WORKSPACE"] {
        if let Some(path) = var(name).map(|v| resolve(&v)).filter(|p| installed(p)) {
            return Ok(path);
        }
    }
    if let Some(list) = var("WORKSPACE_FOLDER_PATHS") {
        let separators: &[char] = if cfg!(windows) { &[';'] } else { &[';', ':'] };
        let paths: Vec<_> = list
            .split(separators)
            .filter(|p| !p.trim().is_empty())
            .map(resolve)
            .collect();
        if let Some(path) = paths.iter().find(|p| installed(p)).or(paths.first()) {
            return Ok(path.clone());
        }
    }
    let cwd = resolve(".");
    Ok(cwd
        .ancestors()
        .find(|p| installed(p))
        .unwrap_or(&cwd)
        .to_owned())
}

/// O banco e os auxiliares dele (`-wal`, `-shm`). Em Unix, abrir e fechar um deles fora do
/// SQLite solta as travas do processo inteiro; outro processo então encurta o `-shm` em uso
/// e a tarefa cai com SIGBUS.
pub(crate) fn is_database(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("orchestrator.db"))
}

pub fn database_path(project: &Path) -> PathBuf {
    project
        .join(".orchestrator")
        .join("data")
        .join("orchestrator.db")
}
