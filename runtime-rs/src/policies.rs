//! Limites do fluxo, lidos de `.orchestrator/config/policies.json` (`config.py`).

use crate::{Error, Result, agent::Role};
use serde_json::Value;
use std::{fs, path::Path, time::Duration};

#[derive(Clone, Debug)]
pub struct Policies {
    pub maximum_iterations: i64,
    pub engine_server_idle_timeout_seconds: i64,
    pub max_parallel_tasks: usize,
    pub engine_server_global_max_parallel_tasks: usize,
    pub skill_selection_enabled: bool,
    pub max_skills: usize,
    pub same_issue_repeat_limit: usize,
    pub max_plan_continuations: usize,
    pub minimum_validation_score: f64,
    pub maximum_duration_seconds: i64,
    pub restart_pause: Duration,
    pub context_compaction_enabled: bool,
    pub save_learning_before_compact: bool,
    pub digest_max_chars: usize,
    /// Intervalo do sinal de vida, que também diz o passo em andamento. O runtime Python o usa
    /// para saber que a tarefa tem dono vivo.
    pub heartbeat: Duration,
    /// Planejador, executor, corretor, validador e testes, em segundos.
    timeouts: [(&'static str, u64); 5],
}

impl Default for Policies {
    fn default() -> Self {
        Self {
            maximum_iterations: 3,
            engine_server_idle_timeout_seconds: 1800,
            max_parallel_tasks: 1,
            engine_server_global_max_parallel_tasks: 4,
            skill_selection_enabled: true,
            max_skills: 5,
            same_issue_repeat_limit: 2,
            max_plan_continuations: 5,
            minimum_validation_score: 0.9,
            maximum_duration_seconds: 3600,
            restart_pause: Duration::from_secs(15),
            context_compaction_enabled: true,
            save_learning_before_compact: true,
            digest_max_chars: 1500,
            heartbeat: Duration::from_secs(30),
            timeouts: [
                ("planner", 900),
                ("executor", 2400),
                ("corrector", 2400),
                ("validator", 1200),
                ("tester", 600),
            ],
        }
    }
}

fn task_limit(value: &Value, default: usize, key: &str) -> Result<usize> {
    let invalid = || Error::Workspace(format!("{key} precisa ser conversível para inteiro"));
    let limit = match value {
        Value::Null | Value::Bool(false) => default,
        Value::Bool(true) => 1,
        Value::Number(n) => {
            let n = n.as_f64().ok_or_else(invalid)?;
            if n == 0.0 { default } else { n as usize }
        }
        Value::String(s) if s.is_empty() => default,
        Value::String(s) => s
            .trim()
            .parse::<i128>()
            .map_err(|_| invalid())?
            .clamp(1, usize::MAX as i128) as usize,
        Value::Array(items) if items.is_empty() => default,
        Value::Object(items) if items.is_empty() => default,
        _ => return Err(invalid()),
    };
    Ok(limit.max(1))
}

impl Policies {
    /// Arquivo ausente vale o padrão. Arquivo ilegível é erro: ignorá-lo trocaria
    /// em silêncio os limites que o dono escolheu.
    pub fn load(project: &Path) -> Result<Self> {
        let path = project.join(".orchestrator/config/policies.json");
        let mut policies = Self::default();
        if path.is_file() {
            let bytes = fs::read(&path)?;
            let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
            let raw: Value = serde_json::from_slice(text)
                .map_err(|e| Error::Workspace(format!("{}: {e}", path.display())))?;
            policies.apply(&raw)?;
        }
        // Uma volta com correção precisa caber no prazo da tarefa (bug-104).
        let time = |name| policies.seconds(name) as i64;
        let floor = time("planner")
            + time("executor")
            + time("corrector")
            + 2 * time("validator")
            + time("tester");
        policies.maximum_duration_seconds = policies.maximum_duration_seconds.max(floor);
        Ok(policies)
    }

    fn apply(&mut self, raw: &Value) -> Result<()> {
        const PROJECT: &str = "max_parallel_tasks";
        const GLOBAL: &str = "engine_server_global_max_parallel_tasks";
        self.max_parallel_tasks = task_limit(&raw[PROJECT], 1, PROJECT)?;
        self.engine_server_global_max_parallel_tasks = task_limit(&raw[GLOBAL], 4, GLOBAL)?;
        let compact = &raw["context_compaction"];
        if let Some(enabled) = compact["enabled"].as_bool() {
            self.context_compaction_enabled = enabled;
        }
        if let Some(save) = compact["save_learning_before_compact"].as_bool() {
            self.save_learning_before_compact = save;
        }
        if let Some(max) = compact["digest_max_chars"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n > 0)
        {
            self.digest_max_chars = max;
        }
        let skills = &raw["skill_selection"];
        if let Some(enabled) = skills["enabled"].as_bool() {
            self.skill_selection_enabled = enabled;
        }
        if let Some(max) = skills["max_skills"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
        {
            self.max_skills = max;
        }
        if let Some(n) = raw["engine_server_idle_timeout_seconds"].as_i64() {
            self.engine_server_idle_timeout_seconds = n;
        }
        let positive = |name: &str| raw[name].as_i64().filter(|n| *n > 0);
        if let Some(n) = positive("maximum_iterations") {
            self.maximum_iterations = n;
        }
        if let Some(n) = positive("same_issue_repeat_limit") {
            self.same_issue_repeat_limit = n as usize;
        }
        if let Some(n) = raw["max_plan_continuations"].as_u64() {
            self.max_plan_continuations = n as usize;
        }
        if let Some(n) = raw["minimum_validation_score"].as_f64() {
            self.minimum_validation_score = n;
        }
        if let Some(n) = positive("maximum_duration_seconds") {
            self.maximum_duration_seconds = n;
        }
        for (name, seconds) in &mut self.timeouts {
            // Inteiro ou {"run_timeout": N, "idle_timeout": M}.
            let value = &raw["agent_timeout_by_role"][*name];
            let limit = value.as_u64().or(value["run_timeout"].as_u64());
            if let Some(n) = limit.filter(|n| *n > 0) {
                *seconds = n;
            }
        }
        Ok(())
    }

    fn seconds(&self, name: &str) -> u64 {
        self.timeouts
            .iter()
            .find(|(n, _)| *n == name)
            .map_or(1800, |(_, s)| *s)
    }

    /// Limite de cada suíte, antes e depois da tarefa.
    pub fn suite_timeout(&self) -> Duration {
        Duration::from_secs(self.seconds("tester"))
    }

    /// O que testar e validar uma volta pode levar.
    pub fn checks(&self) -> Duration {
        Duration::from_secs(self.seconds("tester") + self.seconds("validator"))
    }

    pub fn timeout(&self, role: Role) -> Duration {
        Duration::from_secs(self.seconds(role.name()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn project_limit_defaults_to_serial_and_names_invalid_key() {
        let mut policies = Policies::default();
        assert_eq!(policies.max_parallel_tasks, 1);
        for (value, expected) in [
            (json!(null), 1),
            (json!(false), 1),
            (json!(0), 1),
            (json!(-2), 1),
            (json!(" 2 "), 2),
            (json!(3.9), 3),
        ] {
            policies
                .apply(&json!({"max_parallel_tasks": value}))
                .unwrap();
            assert_eq!(policies.max_parallel_tasks, expected);
        }
        let error = policies
            .apply(&json!({"max_parallel_tasks": "2.9"}))
            .unwrap_err();
        assert!(error.to_string().contains("max_parallel_tasks precisa"));
    }

    #[test]
    fn engine_global_limit_uses_python_defaults_and_conversion() {
        assert_eq!(
            Policies::default().engine_server_global_max_parallel_tasks,
            4
        );
        for (value, expected) in [
            (Value::Null, 4),
            (json!(false), 4),
            (json!(true), 1),
            (json!(0), 4),
            (json!(0.0), 4),
            (json!(""), 4),
            (json!(-3), 1),
            (json!(2.9), 2),
            (json!(0.9), 1),
            (json!(" 12 "), 12),
            (json!("0"), 1),
        ] {
            let mut policies = Policies::default();
            policies
                .apply(&json!({"engine_server_global_max_parallel_tasks": value}))
                .unwrap();
            assert_eq!(
                policies.engine_server_global_max_parallel_tasks, expected,
                "{value}"
            );
        }
        for value in [json!("abc"), json!("2.9"), json!([1])] {
            let mut policies = Policies::default();
            assert!(
                policies
                    .apply(&json!({"engine_server_global_max_parallel_tasks": value}))
                    .is_err()
            );
        }
    }
}
