//! Especificações da cadeia vertical de estágios, compatíveis com planning/chain.py.

use crate::{loops, state::TaskState};
use serde_json::{Value, json};

pub(crate) struct Spec {
    pub stage: &'static str,
    pub role: &'static str,
    pub description: String,
    pub payload: Value,
}

const SERVICE: &str = "orchestrator_runtime.tasks.service";

pub(crate) fn entry(state: TaskState) -> Option<&'static str> {
    Some(match state {
        TaskState::Analyzing => "analyze",
        TaskState::Planning => "plan",
        TaskState::Executing => "execute",
        TaskState::Testing => "test",
        TaskState::Validating => "validate",
        TaskState::UpdatingDocumentation => "document",
        _ => return None,
    })
}

pub(crate) fn specs(loop_id: Option<&str>) -> Vec<Spec> {
    let script = loop_id.and_then(loops::get);
    let mut specs = Vec::new();
    for (stage, role, label, executor) in [
        (
            "analyze",
            "analyzer",
            "Analisar o pedido e recuperar memória relevante",
            "orchestrator_runtime.planning.analyzer",
        ),
        (
            "plan",
            "planner",
            "Planejar a estratégia e escolher os agentes",
            SERVICE,
        ),
        ("execute", "executor", "Executar a implementação", SERVICE),
        (
            "test",
            "tester",
            "Rodar a suíte determinística",
            "orchestrator_runtime.testing.runner",
        ),
        (
            "validate",
            "validator",
            "Validar de forma independente",
            SERVICE,
        ),
        (
            "document",
            "documenter",
            "Revisar e atualizar a documentação afetada",
            "orchestrator_runtime.documentation.updater",
        ),
    ] {
        if let Some(script) = script {
            let total = script.stages.len();
            if stage == "execute" && total != 0 {
                for (index, text) in (1..).zip(&script.stages) {
                    specs.push(Spec {
                        stage,
                        role,
                        description: format!("/{} {index}/{total}: {text}", script.id),
                        payload: json!({"stage":stage, "loop":script.id, "loop_step":index,
                            "loop_step_total":total, "loop_step_text":text, "executor":executor}),
                    });
                }
            } else {
                specs.push(Spec {
                    stage,
                    role,
                    description: format!("{label} — /{}: {}", script.id, script.title),
                    payload: json!({"stage":stage, "loop":script.id, "executor":executor}),
                });
            }
        } else {
            let mut payload = json!({"stage":stage, "executor":executor});
            if let Some(loop_id) = loop_id.filter(|id| !id.is_empty()) {
                payload["loop"] = json!(loop_id);
            }
            specs.push(Spec {
                stage,
                role,
                description: label.to_owned(),
                payload,
            });
        }
    }
    specs
}
