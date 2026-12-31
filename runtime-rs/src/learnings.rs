//! Formato de aprendizado compartilhado com `memory/learnings.py`.

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::Path,
};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TestSummary {
    pub command: String,
    pub status: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Learning {
    pub task_id: String,
    pub objective: String,
    pub status: String,
    pub success: bool,
    pub score: Option<f64>,
    pub task_type: String,
    pub strategy: Option<String>,
    pub roles: BTreeMap<String, String>,
    pub decisions: Vec<String>,
    pub skills_used: Vec<String>,
    pub files_touched: Vec<String>,
    pub tests: Vec<TestSummary>,
    pub blockers: Vec<String>,
    pub recommendations: Vec<String>,
    pub documentation: Value,
}

fn head(text: &str, max: usize) -> &str {
    &text[..text.char_indices().nth(max).map_or(text.len(), |(i, _)| i)]
}

fn joined(items: &[String], max: usize, separator: &str) -> String {
    items[..items.len().min(max)].join(separator)
}

pub fn relative_path(id: &str) -> String {
    format!(".orchestrator/memory/learnings/{id}.md")
}

impl Learning {
    fn success_text(&self) -> &str {
        if self.success { "True" } else { "False" }
    }

    fn score_text(&self) -> String {
        self.score
            .map_or_else(|| "None".into(), |s| json!(s).to_string())
    }

    pub fn recommend(&mut self) {
        self.recommendations = vec![if self.success {
            "Tarefa concluída; reutilizar estratégia/skills registradas.".into()
        } else {
            format!(
                "Retomar do estado {}; resolver blockers antes de reexecutar.",
                self.status
            )
        }];
        if !self.blockers.is_empty() {
            self.recommendations.push(format!(
                "Blockers pendentes: {}",
                joined(&self.blockers, 3, "; ")
            ));
        }
    }

    pub fn digest(&self, max: usize) -> String {
        let mut lines = vec![
            format!("task_id: {}", self.task_id),
            format!(
                "status: {} (success={}, score={})",
                self.status,
                self.success_text(),
                self.score_text()
            ),
            format!("objetivo: {}", head(&self.objective, 220)),
        ];
        if let Some(strategy) = self.strategy.as_deref().filter(|s| !s.is_empty()) {
            lines.push(format!("estratégia: {strategy}"));
        }
        if !self.skills_used.is_empty() {
            lines.push(format!("skills: {}", self.skills_used.join(", ")));
        }
        if !self.files_touched.is_empty() {
            let more = if self.files_touched.len() > 12 {
                " …"
            } else {
                ""
            };
            lines.push(format!(
                "arquivos: {}{more}",
                joined(&self.files_touched, 12, ", ")
            ));
        }
        if !self.tests.is_empty() {
            let tests: Vec<_> = self
                .tests
                .iter()
                .take(6)
                .map(|t| format!("{}={}", t.command, t.status))
                .collect();
            lines.push(format!("testes: {}", tests.join("; ")));
        }
        if !self.blockers.is_empty() {
            lines.push(format!("blockers: {}", joined(&self.blockers, 5, " | ")));
        }
        for rec in self.recommendations.iter().take(3) {
            lines.push(format!("next: {rec}"));
        }
        lines.push(format!("learning_path: {}", relative_path(&self.task_id)));
        let digest = lines.join("\n");
        const MARKER: &str = "\n[TRUNCATED]";
        if digest.chars().count() > max {
            format!(
                "{}{}",
                head(&digest, max.saturating_sub(MARKER.len())),
                head(MARKER, max)
            )
        } else {
            digest
        }
    }

    pub fn content(&self) -> String {
        let mut parts = vec![
            format!("learning task={}", self.task_id),
            format!("status={}", self.status),
            format!("success={}", self.success_text()),
            format!("type={}", self.task_type),
            format!("objetivo: {}", self.objective),
        ];
        for (label, items, limit, sep) in [
            ("skills", &self.skills_used, usize::MAX, ", "),
            ("arquivos", &self.files_touched, 20, ", "),
            ("blockers", &self.blockers, 5, " | "),
            ("recomendações", &self.recommendations, usize::MAX, " | "),
        ] {
            if !items.is_empty() {
                parts.push(format!("{label}: {}", joined(items, limit, sep)));
            }
        }
        parts.join("\n")
    }

    pub fn markdown(&self, digest: &str) -> String {
        fn bullets(items: &[String]) -> String {
            if items.is_empty() {
                "- (nenhum)".into()
            } else {
                format!("- {}", items.join("\n- "))
            }
        }
        let tests: Vec<_> = self
            .tests
            .iter()
            .map(|t| format!("`{}` → {}", t.command, t.status))
            .collect();
        format!(
            concat!(
                "# Learning {}\n\n- status: {}\n- success: {}\n- score: {}\n- task_type: {}\n- strategy: {}\n\n",
                "## Objetivo\n\n{}\n\n## Decisões\n\n{}\n\n## Skills usadas\n\n{}\n\n",
                "## Arquivos tocados\n\n{}\n\n## Testes\n\n{}\n\n## Blockers\n\n{}\n\n",
                "## Recomendações\n\n{}\n\n## Digest\n\n```\n{}\n```\n"
            ),
            self.task_id,
            self.status,
            self.success_text(),
            self.score_text(),
            self.task_type,
            self.strategy.as_deref().unwrap_or("None"),
            self.objective,
            bullets(&self.decisions),
            bullets(&self.skills_used),
            bullets(&self.files_touched),
            bullets(&tests),
            bullets(&self.blockers),
            bullets(&self.recommendations),
            digest
        )
    }

    pub fn export(&self, project: &Path, digest: &str) -> Result<()> {
        if self.task_id.is_empty()
            || !self
                .task_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(Error::Workspace(
                "id inválido para exportar aprendizado".into(),
            ));
        }
        let path = project.join(relative_path(&self.task_id));
        atomic_write(&path, ".learning-", self.markdown(digest).as_bytes())?;
        self.update_index(project, digest)
    }

    fn update_index(&self, project: &Path, digest: &str) -> Result<()> {
        // Mantenha o arquivo de trava entre exportações: removê-lo permitiria que
        // dois processos travassem arquivos distintos com o mesmo nome.
        let lock_path =
            crate::workspace::database_path(project).with_file_name("learning-index.lock");
        fs::create_dir_all(lock_path.parent().expect("a trava tem pasta"))?;
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(lock_path)?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(fs::TryLockError::WouldBlock) => {
                    return Err(Error::Workspace(
                        "prazo esgotado ao travar o índice de aprendizados".into(),
                    ));
                }
                Err(fs::TryLockError::Error(error)) => return Err(error.into()),
            }
        }
        let path = &project.join(".orchestrator/memory/index.json");
        let mut index: Value = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => json!({}),
            Err(e) => return Err(e.into()),
        };
        if index.is_array() {
            index = json!({"learnings": index});
        }
        let entries = index
            .as_object_mut()
            .and_then(|obj| {
                obj.entry("learnings")
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
            })
            .ok_or_else(|| {
                Error::Workspace("formato inválido em .orchestrator/memory/index.json".into())
            })?;
        if entries.iter().any(|item| !item.is_object()) {
            return Err(Error::Workspace(
                "entrada inválida em .orchestrator/memory/index.json".into(),
            ));
        }
        entries.retain(|item| item["task_id"].as_str() != Some(&self.task_id));
        entries.insert(0, json!({
            "task_id": self.task_id, "status": self.status, "success": self.success, "score": self.score,
            "objective": head(&self.objective, 200), "path": relative_path(&self.task_id), "digest": digest,
        }));
        entries.truncate(200);
        atomic_write(path, ".index-", &serde_json::to_vec_pretty(&index)?)
    }
}

fn atomic_write(path: &Path, prefix: &str, data: &[u8]) -> Result<()> {
    let parent = path.parent().expect("caminho do aprendizado tem pasta");
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::Builder::new()
        .prefix(prefix)
        .tempfile_in(parent)?;
    temp.write_all(data)?;
    temp.as_file().sync_all()?;
    let mut temp = temp.into_temp_path();
    for attempt in 0..4 {
        match temp.persist(path) {
            Ok(()) => return Ok(()),
            Err(e)
                if cfg!(windows)
                    && attempt < 3
                    && matches!(e.error.kind(), io::ErrorKind::PermissionDenied) =>
            {
                temp = e.path;
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            Err(e) => return Err(e.error.into()),
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn concurrent_exports_preserve_both_learning_records() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path();
        let barrier = Barrier::new(2);
        let learning = |id: &str| Learning {
            task_id: id.into(),
            objective: id.into(),
            status: "COMPLETED".into(),
            success: true,
            score: None,
            task_type: "test".into(),
            strategy: None,
            roles: BTreeMap::new(),
            decisions: vec![],
            skills_used: vec![],
            files_touched: vec![],
            tests: vec![],
            blockers: vec![],
            recommendations: vec![],
            documentation: Value::Null,
        };
        let lock_path =
            crate::workspace::database_path(project).with_file_name("learning-index.lock");
        fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
        let lock = fs::File::create(lock_path).unwrap();
        lock.lock().unwrap();
        let index_path = project.join(".orchestrator/memory/index.json");
        std::thread::scope(|threads| {
            let jobs: Vec<_> = ["primeira", "segunda"]
                .into_iter()
                .map(|id| {
                    let barrier = &barrier;
                    let entry = learning(id);
                    threads.spawn(move || {
                        barrier.wait();
                        entry.export(project, id).unwrap();
                    })
                })
                .collect();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !["primeira", "segunda"]
                .iter()
                .all(|id| project.join(relative_path(id)).is_file())
            {
                assert!(
                    std::time::Instant::now() < deadline,
                    "exportações não gravaram os aprendizados"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let index_written_while_locked = index_path.exists();
            drop(lock);
            for job in jobs {
                job.join().unwrap();
            }
            assert!(!index_written_while_locked);
        });
        let index: Value = serde_json::from_slice(&fs::read(index_path).unwrap()).unwrap();
        let mut ids: Vec<_> = index["learnings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["task_id"].as_str().unwrap())
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, ["primeira", "segunda"]);
    }
}
