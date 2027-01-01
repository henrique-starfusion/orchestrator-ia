//! Medianas de operações do runtime com dados fixos e sem custos de preparação.

use orchestrator_runtime::{
    git_workspace::Baseline,
    models::TaskRecord,
    repository::{Event, Repository},
    tools::{Access, Toolbox},
    view,
};
use serde_json::json;
use std::{
    fs,
    hint::black_box,
    process::Command,
    time::{Duration, Instant},
};

fn measure<T>(label: &str, mut operation: impl FnMut() -> T) {
    const REPEATS: usize = 11;
    for _ in 0..3 {
        black_box(operation());
    }
    let mut samples = [Duration::ZERO; REPEATS];
    for sample in &mut samples {
        let start = Instant::now();
        let result = black_box(operation());
        *sample = start.elapsed();
        drop(result);
    }
    samples.sort_unstable();
    println!(
        "{label}: {:.3} ms",
        samples[REPEATS / 2].as_secs_f64() * 1_000.0
    );
}

fn main() {
    let project = tempfile::tempdir().unwrap();
    let mut repo = Repository::open(&project.path().join("bench.db")).unwrap();
    let task = TaskRecord::new("benchmark", &project.path().to_string_lossy());
    repo.create(&task).unwrap();
    for index in 0..20_000 {
        let kind = match index % 20 {
            0 => "agent_started",
            1 => "agent_completed",
            2..=10 => "loop_progress",
            _ => "agent_progress",
        };
        let mut event = Event::new(kind, json!({"tool": "read_file", "target": "source.txt"}));
        event.timestamp = "2020-01-01T00:00:00+00:00".into();
        repo.add_event(&task.id, &event).unwrap();
    }
    measure("status (20 mil eventos)", || {
        view::status(&repo, project.path(), &task.id).unwrap()
    });
    measure("events (50 de 20 mil eventos)", || {
        view::events(&repo, &task.id, 19_900, 50).unwrap()
    });

    let search = tempfile::tempdir().unwrap();
    let contents = "linha com palavra de busca\n".repeat(1_500);
    for index in 0..2_000 {
        fs::write(
            search.path().join(format!("source-{index:04}.txt")),
            &contents,
        )
        .unwrap();
    }
    let mut tools = Toolbox::new(search.path(), Access::ReadOnly).unwrap();
    for (label, pattern) in [("muitos acertos", "palavra"), ("sem acertos", "ausente")] {
        let args = json!({"pattern": pattern}).to_string();
        measure(&format!("search (2 mil arquivos, {label})"), || {
            tools
                .call("search", &args, Duration::from_secs(60))
                .unwrap()
        });
    }

    let worktree = tempfile::tempdir().unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(worktree.path())
            .status()
            .unwrap()
            .success()
    );
    let paths: Vec<_> = (0..500)
        .map(|index| worktree.path().join(format!("dirty-{index:03}.bin")))
        .collect();
    let payload = vec![42; 128 * 1024];
    for path in &paths {
        fs::write(path, &payload).unwrap();
    }
    let baseline = Baseline::capture(worktree.path());
    assert!(baseline.is_available());
    fs::write(&paths[0], b"novo").unwrap();
    assert_eq!(baseline.changes().files.len(), 1);
    measure("changes (500 arquivos sujos)", || baseline.changes());
}
