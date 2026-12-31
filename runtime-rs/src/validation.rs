//! O veredito de uma rodada: o que dá para conferir por regra
//! (`validation/deterministic.py`) somado ao julgamento de outro modelo.

use crate::{
    models::{AcceptanceCriterion, CriterionKind},
    testing::TestRun,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, path::Path};

/// Começo do problema de uma suíte cortada pelo prazo, que não tem falha para corrigir.
pub(crate) const SUITE_CUT: &str = "Suíte não concluída: ";

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Issue {
    pub id: String,
    #[serde(deserialize_with = "crate::json::name")]
    pub severity: crate::json::Name,
    pub description: String,
}

impl Issue {
    pub fn blocking(id: &str, description: impl Into<String>) -> Self {
        Self {
            id: id.to_owned(),
            severity: "blocking",
            description: description.into(),
        }
    }

    pub fn note(id: &str, description: impl Into<String>) -> Self {
        Self {
            severity: "non_blocking",
            ..Self::blocking(id, description)
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Verdict {
    #[serde(
        rename = "status",
        serialize_with = "status_name",
        deserialize_with = "is_approved"
    )]
    pub approved: bool,
    pub score: f64,
    pub blocking_issues: Vec<Issue>,
    pub non_blocking_issues: Vec<Issue>,
    pub summary: String,
}

fn is_approved<'de, D: serde::Deserializer<'de>>(source: D) -> Result<bool, D::Error> {
    Ok(String::deserialize(source)? == "approved")
}

fn status_name<S: serde::Serializer>(approved: &bool, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(if *approved { "approved" } else { "rejected" })
}

impl Verdict {
    pub fn status(&self) -> &'static str {
        if self.approved {
            "approved"
        } else {
            "rejected"
        }
    }

    /// Reprova. `ceiling` é a maior nota possível com este problema.
    pub fn block(&mut self, issue: Issue, ceiling: f64) {
        self.blocking_issues.push(issue);
        self.approved = false;
        self.score = self.score.min(ceiling);
    }

    pub fn rejected(issue: Issue, summary: &str) -> Self {
        Self {
            approved: false,
            score: 0.0,
            blocking_issues: vec![issue],
            non_blocking_issues: vec![],
            summary: summary.to_owned(),
        }
    }
}

/// Confere critérios e suítes. Grava em `satisfied` o que apurou de cada critério.
pub fn check(
    criteria: &mut [AcceptanceCriterion],
    changed: &BTreeSet<String>,
    tests: &[TestRun],
    project: &Path,
    refused: &[String],
) -> Verdict {
    let mut verdict = Verdict {
        approved: true,
        score: 1.0,
        blocking_issues: vec![],
        non_blocking_issues: vec![],
        summary: String::new(),
    };
    let mut problems = vec![];
    for criterion in criteria {
        criterion.satisfied = satisfied(criterion, changed, tests, project);
        if criterion.satisfied == Some(false) && checks_refused_file(criterion, refused) {
            criterion.satisfied = None;
        }
        if criterion.required && criterion.satisfied == Some(false) {
            problems.push((
                format!("Critério não atendido: {}", criterion.description),
                0.2,
            ));
        }
    }
    for run in tests.iter().filter(|t| t.is_blocking()) {
        problems.push((
            match run.failure_kind {
                Some("not_compared") => format!("{}: {}", run.label(), run.note),
                Some("not_finished") => format!(
                    "{SUITE_CUT}{} (agent_timeout_by_role.tester em policies.json)",
                    run.label()
                ),
                Some("introduced") if !run.new_failures.is_empty() => {
                    let names = run
                        .new_failures
                        .iter()
                        .take(8)
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("Falhas novas em {}: {names}", run.label())
                }
                _ => format!("Teste falhou: {} ({})", run.label(), run.status),
            },
            0.6,
        ));
    }
    for (i, (description, cost)) in problems.into_iter().enumerate() {
        let score = verdict.score - cost;
        verdict.block(
            Issue::blocking(&issue_id(i + 1), description),
            score.max(0.0),
        );
    }
    verdict
}

fn checks_refused_file(criterion: &AcceptanceCriterion, refused: &[String]) -> bool {
    if refused.is_empty() {
        return false;
    }
    let default = match criterion.check.kind {
        CriterionKind::SomaModule => "soma/core.py",
        CriterionKind::DocsExample => "README.md",
        _ => return false,
    };
    let path = criterion
        .check
        .params
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or(default);
    // Só dispense verificações cujo arquivo foi explicitamente deixado de fora.
    let path = crate::scope::normalize(&[path.to_owned()]);
    !path.is_empty() && crate::scope::missing(&path, refused).is_empty()
}

fn issue_id(number: usize) -> String {
    format!("VAL-{number:03}")
}

/// `None`: não dá para saber por regra, o validador decide (bug-051).
fn satisfied(
    criterion: &AcceptanceCriterion,
    changed: &BTreeSet<String>,
    tests: &[TestRun],
    project: &Path,
) -> Option<bool> {
    let params = &criterion.check.params;
    let text = |name: &str, default: &str| {
        let value = params.get(name).and_then(Value::as_str);
        value.unwrap_or(default).to_owned()
    };
    let passed = tests.iter().any(|t| t.status == "passed");
    Some(match criterion.check.kind {
        CriterionKind::SomaModule => {
            let symbol = text("symbol", "soma");
            fs::read_to_string(project.join(text("path", "soma/core.py")))
                .is_ok_and(|code| code.contains(&format!("def {symbol}")))
        }
        CriterionKind::TestsPass => {
            // Sem suíte que tenha rodado, nem aprova nem reprova: o validador julga. O
            // Python reprovava projeto sem testes e aprovava pela mera pasta `tests`.
            if tests.iter().any(TestRun::is_blocking) {
                false
            } else {
                return passed.then_some(true);
            }
        }
        CriterionKind::DocsExample => {
            let must = params.get("must_contain").and_then(Value::as_array);
            let mut must = must
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .peekable();
            let readme = fs::read(project.join(text("path", "README.md")));
            // Sem exigência concreta, faltar README não reprova: o validador julga. No
            // Python, um projeto sem README nunca concluía uma tarefa.
            if readme.is_err() && must.peek().is_none() {
                return None;
            }
            readme.is_ok_and(|bytes| {
                let readme = String::from_utf8_lossy(&bytes).to_lowercase();
                must.all(|word| readme.contains(&word.to_lowercase()))
            })
        }
        CriterionKind::WorkspaceChanges => !changed.is_empty(),
        CriterionKind::Evidence | CriterionKind::Custom => {
            return (!changed.is_empty() || passed).then_some(true);
        }
    })
}

/// O que o modelo validador responde, no esquema de `judgement_format`.
#[derive(Debug, Deserialize)]
pub struct Judgement {
    approved: bool,
    score: f64,
    blocking_issues: Vec<String>,
    #[serde(default)]
    non_blocking_issues: Vec<String>,
    #[serde(default)]
    summary: String,
}

pub fn judgement_format() -> Value {
    let texts = json!({"type": "array", "items": {"type": "string"}});
    json!({
        "type": "json_schema", "name": "veredito", "strict": true,
        "schema": {
            "type": "object", "additionalProperties": false,
            "required": ["approved", "score", "blocking_issues", "non_blocking_issues", "summary"],
            "properties": {
                "approved": {"type": "boolean"},
                "score": {"type": "number", "minimum": 0, "maximum": 1},
                "blocking_issues": texts,
                "non_blocking_issues": texts,
                "summary": {"type": "string"},
            },
        },
    })
}

impl Verdict {
    /// Junta o julgamento. Ele pode reprovar o que as regras aceitaram, nunca o contrário.
    pub fn judge(&mut self, judgement: Judgement, minimum: f64) {
        let score = judgement.score.clamp(0.0, 1.0);
        self.score = self.score.min(score);
        let first = self.blocking_issues.len() + 1;
        for (i, text) in judgement.blocking_issues.iter().enumerate() {
            self.block(Issue::blocking(&issue_id(first + i), text.as_str()), score);
        }
        if self.blocking_issues.is_empty() && (!judgement.approved || score < minimum) {
            // Sem um problema escrito o corretor não teria o que corrigir.
            let text = format!(
                "O validador não aprovou (nota {score}): {}",
                judgement.summary
            );
            self.block(Issue::blocking(&issue_id(1), text), score);
        }
        let notes = judgement.non_blocking_issues.into_iter().enumerate();
        self.non_blocking_issues
            .extend(notes.map(|(i, text)| Issue::note(&format!("OBS-{:03}", i + 1), text)));
        self.summary = judgement.summary;
    }
}
