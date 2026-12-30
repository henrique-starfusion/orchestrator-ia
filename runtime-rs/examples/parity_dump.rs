//! Apoio a `parity/check.py`: expõe funções internas para comparar com o Python.

use orchestrator_runtime::{
    analysis, integrity,
    models::TaskRecord,
    repository::{Repository, TransitionNote},
    state::TaskState,
    testing, text,
};
use serde_json::{Value, json};
use std::{env, io, path::Path};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    match args[1].as_str() {
        "states" => {
            let rows: Vec<Value> = TaskState::ALL
                .iter()
                .map(|from| {
                    let to: Vec<_> = TaskState::ALL
                        .iter()
                        .filter(|to| from.check_transition(**to).is_ok())
                        .collect();
                    json!([from, to, from.is_terminal(), from.is_active()])
                })
                .collect();
            println!("{}", Value::from(rows));
        }
        "text" => {
            let input: Vec<String> = serde_json::from_reader(io::stdin())?;
            let rows: Vec<_> = input
                .iter()
                .map(|t| (text::task_preview(t), text::repair_mojibake(t)))
                .collect();
            println!("{}", serde_json::to_string(&rows)?);
        }
        "analysis" => {
            let input: Vec<(String, Vec<String>)> = serde_json::from_reader(io::stdin())?;
            let rows: Vec<_> = input
                .iter()
                .map(|(prompt, entries)| analysis::analyze(prompt, entries))
                .collect();
            println!("{}", serde_json::to_string(&rows)?);
        }
        "learning" => {
            use orchestrator_runtime::learnings::Learning;
            let (mut learning, limit): (Learning, usize) = serde_json::from_reader(io::stdin())?;
            learning.recommend();
            let digest = learning.digest(limit);
            learning.export(Path::new(&args[2]), &digest)?;
            println!(
                "{}",
                json!({
                    "learning": learning,
                    "digest": digest,
                    "markdown": learning.markdown(&digest),
                    "content": learning.content(),
                })
            );
        }
        "read-learning" => {
            let repo = Repository::open(Path::new(&args[2]))?;
            println!("{}", json!(repo.search_memories(&args[3], 3)?));
        }
        "integrity" => {
            let input: Vec<String> = serde_json::from_reader(io::stdin())?;
            let rows: Vec<_> = input.iter().map(|diff| integrity::analyze(diff)).collect();
            println!("{}", serde_json::to_string(&rows)?);
        }
        "suites" => {
            let suites =
                testing::discover(Path::new(&args[2]), &args[3..].iter().cloned().collect());
            println!("{}", serde_json::to_string(&suites)?);
        }
        "write" => {
            let mut repo = Repository::open(Path::new(&args[2]))?;
            let mut task = TaskRecord::new("Criar função de ação", "/projeto");
            task.plan = Some(json!({"etapas": ["a", "b"], "peso": 0.5, "vazio": {}}));
            task.acceptance_criteria = serde_json::from_value(json!([
                {"id": "AC-1", "description": "A suite de testes passa"}
            ]))?;
            repo.create(&task)?;
            repo.transition(
                &mut task,
                TaskState::Analyzing,
                TransitionNote::new("início"),
            )?;
            println!("{}", serde_json::to_string(&task)?);
        }
        "queue" => {
            let mut repo = Repository::open(Path::new(&args[2]))?;
            let mut front = TaskRecord::new("Tarefa da frente", &args[3]);
            repo.admit(&mut front, TransitionNote::new("início"))?;
            let mut ids = vec![front.id];
            for prompt in ["Primeira da fila", "Segunda da fila"] {
                let task = TaskRecord::new(prompt, &args[3]);
                repo.register(&task, orchestrator_runtime::repository::WhenBusy::Queue)?;
                ids.push(task.id);
            }
            println!("{}", serde_json::to_string(&ids)?);
        }
        other => return Err(format!("modo desconhecido: {other}").into()),
    }
    Ok(())
}
