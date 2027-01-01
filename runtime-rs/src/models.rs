//! Modelos de domínio da tarefa (`tasks/models.py`). A ordem dos campos é a do
//! Python, porque ela aparece no JSON do CLI e no banco.

use crate::{Error, Result, state::TaskState};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub fn now_iso() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%S%.6f+00:00").to_string()
}

pub fn new_task_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..12].to_owned()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CriterionKind {
    SomaModule,
    TestsPass,
    DocsExample,
    WorkspaceChanges,
    #[default]
    Evidence,
    Custom,
}

impl CriterionKind {
    /// Critério legado, gravado antes de existir `kind`.
    pub fn infer(description: &str) -> Self {
        let d = description.to_lowercase();
        let has = |options: &[&str]| options.iter().any(|o| d.contains(o));
        if d.contains("soma") && has(&["função", "funcao", "def ", "(a, b)"]) {
            Self::SomaModule
        } else if d.contains("suite de testes") || (has(&["teste", "test"]) && d.contains("passa"))
        {
            Self::TestsPass
        } else if has(&["readme", "document", "docs"]) {
            Self::DocsExample
        } else if has(&["alterações solicitadas", "alteracoes solicitadas"]) {
            Self::WorkspaceChanges
        } else {
            Self::Evidence
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CriterionCheck {
    pub kind: CriterionKind,
    #[serde(default)]
    pub params: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "RawCriterion")]
pub struct AcceptanceCriterion {
    pub id: String,
    pub description: String,
    pub kind: CriterionKind,
    pub check: CriterionCheck,
    pub verifiable: bool,
    pub required: bool,
    pub satisfied: Option<bool>,
}

#[derive(Deserialize)]
struct RawCriterion {
    id: String,
    description: String,
    kind: Option<CriterionKind>,
    check: Option<CriterionCheck>,
    #[serde(default = "yes")]
    verifiable: bool,
    #[serde(default = "yes")]
    required: bool,
    satisfied: Option<bool>,
}

fn yes() -> bool {
    true
}

impl From<RawCriterion> for AcceptanceCriterion {
    fn from(raw: RawCriterion) -> Self {
        // `check.kind` prevalece sobre `kind` quando os dois existem.
        let check = raw.check.unwrap_or_else(|| CriterionCheck {
            kind: raw
                .kind
                .unwrap_or_else(|| CriterionKind::infer(&raw.description)),
            params: Map::new(),
        });
        Self {
            id: raw.id,
            description: raw.description,
            kind: check.kind,
            check,
            verifiable: raw.verifiable,
            required: raw.required,
            satisfied: raw.satisfied,
        }
    }
}

const VAGUE: &[&str] = &[
    "código bom",
    "codigo bom",
    "solução adequada",
    "solucao adequada",
    "funciona corretamente",
    "works correctly",
    "good code",
];

impl AcceptanceCriterion {
    pub fn new(id: &str, description: &str, kind: CriterionKind) -> Result<Self> {
        let lowered = description.trim().to_lowercase();
        if VAGUE.contains(&lowered.as_str()) || lowered.chars().count() < 8 {
            return Err(Error::VagueCriterion(description.to_owned()));
        }
        Ok(RawCriterion {
            id: id.to_owned(),
            description: description.to_owned(),
            kind: Some(kind),
            check: None,
            verifiable: true,
            required: true,
            satisfied: None,
        }
        .into())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskConstraints {
    pub maximum_iterations: i64,
    pub maximum_duration_seconds: i64,
    pub maximum_cost: Option<f64>,
    pub profile: String,
    pub planner: Option<String>,
    pub executor: Option<String>,
    pub validator: Option<String>,
    pub dry_run: bool,
    /// Caminhos que a task pode tocar, declarados por quem pediu. Vazio = sem declaração.
    pub scope: Vec<String>,
}

impl Default for TaskConstraints {
    fn default() -> Self {
        Self {
            maximum_iterations: 3,
            maximum_duration_seconds: 3600,
            maximum_cost: None,
            profile: "balanced".into(),
            planner: None,
            executor: None,
            validator: None,
            dry_run: false,
            scope: vec![],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TaskRecord {
    pub id: String,
    pub prompt: String,
    pub project_path: String,
    pub task_type: String,
    pub languages: Vec<String>,
    pub risk: String,
    pub complexity: String,
    pub requirements: Vec<String>,
    pub acceptance_criteria: Vec<AcceptanceCriterion>,
    pub constraints: TaskConstraints,
    pub status: TaskState,
    pub plan: Option<Value>,
    pub analysis: Option<Value>,
    pub documentation_review: Option<Value>,
    pub iteration: i64,
    pub last_score: Option<f64>,
    pub cancel_requested: bool,
    pub created_at: String,
    pub updated_at: String,
    pub error: Option<String>,
}

impl TaskRecord {
    pub fn new(prompt: &str, project_path: &str) -> Self {
        let now = now_iso();
        Self {
            id: new_task_id(),
            prompt: prompt.to_owned(),
            project_path: project_path.to_owned(),
            task_type: "implementation".into(),
            languages: vec![],
            risk: "medium".into(),
            complexity: "medium".into(),
            requirements: vec![],
            acceptance_criteria: vec![],
            constraints: TaskConstraints::default(),
            status: TaskState::Received,
            plan: None,
            analysis: None,
            documentation_review: None,
            iteration: 0,
            last_score: None,
            cancel_requested: false,
            created_at: now.clone(),
            updated_at: now,
            error: None,
        }
    }
}
