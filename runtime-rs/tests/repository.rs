use orchestrator_runtime::{
    Error,
    models::{AcceptanceCriterion, CriterionKind, TaskRecord},
    repository::{Repository, TransitionNote},
    state::TaskState,
};
use rusqlite::Connection;

#[test]
fn status_and_event_pages_keep_progress_and_heartbeat_semantics() {
    use orchestrator_runtime::{repository::Event, view};
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    let mut repo = Repository::open(&dir.path().join("o.db")).unwrap();
    let task = TaskRecord::new("acompanhar", "/p");
    repo.create(&task).unwrap();
    let mut started = Event::new("agent_started", json!({"model": "codex/default"}));
    started.role = Some("executor".into());
    repo.add_event(&task.id, &started).unwrap();
    for index in 0..15 {
        repo.add_event(&task.id, &old_signal()).unwrap();
        repo.add_event(
            &task.id,
            &Event::new(
                "agent_progress",
                json!({"tool": "read_file", "target": index.to_string()}),
            ),
        )
        .unwrap();
    }
    // Data futura fixa: o sinal mais recente tem idade zero, sem depender do tempo de execução.
    let mut latest = old_signal();
    latest.timestamp = "2999-01-01T00:00:00+00:00".into();
    repo.add_event(&task.id, &latest).unwrap();
    let status = view::status(&repo, dir.path(), &task.id).unwrap();
    assert_eq!(status["active_role"], "executor");
    assert_eq!(status["active_model"], "codex/default");
    assert_eq!(status["seconds_since_last_signal"], 0);
    let progress = status["progress"].as_array().unwrap();
    assert_eq!(
        progress
            .iter()
            .map(|event| event["sequence"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        (9..=31).step_by(2).collect::<Vec<_>>()
    );

    let page = view::events(&repo, &task.id, 1, 3).unwrap();
    assert_eq!(page["next_sequence"], 4);
    assert_eq!(page["events"].as_array().unwrap().len(), 1);
    assert_eq!(page["events"][0]["sequence"], 3);
    for (since, limit, expected) in [(31, 1, 32), (40, 10, 40), (1, 0, 1)] {
        let page = view::events(&repo, &task.id, since, limit).unwrap();
        assert_eq!(page["next_sequence"], expected);
        assert_eq!(page["events"], json!([]));
    }

    repo.add_event(&task.id, &Event::new("agent_completed", json!({})))
        .unwrap();
    let status = view::status(&repo, dir.path(), &task.id).unwrap();
    assert!(status["active_role"].is_null());
    assert_eq!(status["progress"][11]["type"], "agent_completed");
}

#[test]
fn chain_events_do_not_displace_recent_agent_progress() {
    use orchestrator_runtime::{repository::Event, view};
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    let mut repo = Repository::open(&dir.path().join("o.db")).unwrap();
    let task = TaskRecord::new("acompanhar cadeia", &dir.path().to_string_lossy());
    repo.create(&task).unwrap();
    repo.add_event(&task.id, &Event::new("agent_started", json!({})))
        .unwrap();
    for index in 0..12 {
        repo.add_event(
            &task.id,
            &Event::new(
                "agent_progress",
                json!({"tool": "read_file", "target": index.to_string()}),
            ),
        )
        .unwrap();
    }
    for index in 0..45 {
        repo.add_event(
            &task.id,
            &Event::new("subtask_ready", json!({"subtask_id": index})),
        )
        .unwrap();
    }
    let status = view::status(&repo, dir.path(), &task.id).unwrap();
    let sequences: Vec<_> = status["progress"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["sequence"].as_i64().unwrap())
        .collect();
    assert_eq!(sequences, (2..=13).collect::<Vec<_>>());
}

fn note() -> TransitionNote<'static> {
    TransitionNote::new("teste")
}

#[test]
fn only_one_connection_reserves_the_queue_head_after_the_owner_releases_it() {
    use orchestrator_runtime::{
        checkpoint::Owner,
        repository::{Registration, WhenBusy},
        workspace::database_path,
    };
    use std::sync::Barrier;

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().to_str().unwrap();
    let path = database_path(dir.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&path).unwrap();
    let mut front = TaskRecord::new("frente", project);
    let owner = Owner::claim(dir.path(), &front.id).unwrap();
    repo.admit(&mut front, note()).unwrap();
    let first = TaskRecord::new("primeira", project);
    let mut second = TaskRecord::new("segunda", project);
    for task in [&first, &second] {
        assert!(matches!(
            repo.register(task, WhenBusy::Queue).unwrap(),
            Registration::Queued(_)
        ));
    }
    repo.cancel(&front.id, "teste").unwrap();
    assert!(repo.claim_next(project, "").unwrap().is_none());
    drop(owner);
    assert!(
        matches!(repo.admit(&mut second, note()), Err(Error::WorkspaceBusy { id, .. }) if id == first.id)
    );

    let barrier = Barrier::new(4);
    let winners = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let mut contender = Repository::open(&path).unwrap();
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    contender
                        .claim_next(project, "")
                        .unwrap()
                        .map(|task| task.id)
                })
            })
            .collect();
        threads
            .into_iter()
            .filter_map(|thread| thread.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(winners, vec![first.id]);
}

#[test]
fn serial_project_reports_project_limit_for_scoped_and_unscoped_waiters() {
    use orchestrator_runtime::{
        checkpoint::Owner,
        repository::{Registration, WhenBusy},
        workspace::database_path,
    };

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let project = root.to_str().unwrap();
    let path = database_path(root);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&path).unwrap();
    let mut active = TaskRecord::new("ativa", project);
    active.constraints.scope = vec!["src".into()];
    let _owner = Owner::claim(root, &active.id).unwrap();
    repo.admit(&mut active, note()).unwrap();
    for scope in [vec![], vec!["docs".into()]] {
        let mut task = TaskRecord::new("na fila", project);
        task.constraints.scope = scope;
        let Registration::Queued(registered) = repo.register(&task, WhenBusy::Queue).unwrap()
        else {
            panic!("a tarefa deveria ficar na fila");
        };
        let current = repo.queue_place(&task.id).unwrap().unwrap();
        assert_eq!(registered.wait_reason, Some("project_limit"));
        assert_eq!(current.wait_reason, Some("project_limit"));
        assert_eq!(registered.position, current.position);
    }
}

#[test]
fn a_serial_waiter_keeps_its_turn_and_scoped_claims_share_the_last_slot() {
    use orchestrator_runtime::{
        checkpoint::Owner,
        repository::{Registration, WhenBusy},
        workspace::database_path,
    };
    use std::fs;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let project = root.to_str().unwrap();
    let config = root.join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("policies.json"), r#"{"max_parallel_tasks":2}"#).unwrap();
    let path = database_path(root);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&path).unwrap();
    let scoped = |name: &str, scope: &str| {
        let mut task = TaskRecord::new(name, project);
        task.constraints.scope = vec![scope.into()];
        task
    };
    let mut active = scoped("ativa", "src");
    let _active_owner = Owner::claim(root, &active.id).unwrap();
    repo.admit(&mut active, note()).unwrap();
    let crossing = scoped("sobreposta", "src/sub");
    let serial = TaskRecord::new("serial", project);
    let first = scoped("primeira", "docs");
    let second = scoped("segunda", "tests");
    for (task, reason) in [
        (&crossing, "scope_overlap"),
        (&serial, "undeclared_scope"),
        (&first, "undeclared_scope"),
        (&second, "undeclared_scope"),
    ] {
        let Registration::Queued(place) = repo.register(task, WhenBusy::Queue).unwrap() else {
            panic!("{} não respeitou a fila", task.id);
        };
        assert_eq!(place.wait_reason, Some(reason));
    }
    assert!(repo.claim_next(project, "").unwrap().is_none());
    repo.cancel(&serial.id, "teste").unwrap();
    let start = root.join("claim-start");
    let mut contenders = Vec::new();
    for index in 0..2 {
        contenders.push(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "queue_claim_subprocess"])
                .env("TEST_QUEUE_CLAIM_PROJECT", root)
                .env("TEST_QUEUE_CLAIM_INDEX", index.to_string())
                .spawn()
                .unwrap(),
        );
    }
    let await_ready = || (0..2).all(|index| root.join(format!("claim-ready-{index}")).exists());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !await_ready() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let both_ready = await_ready();
    fs::write(start, []).unwrap();
    for mut child in contenders {
        assert!(child.wait().unwrap().success());
    }
    assert!(both_ready, "os dois processos devem disputar a vaga");
    let winners: Vec<_> = (0..2)
        .map(|index| fs::read_to_string(root.join(format!("claim-result-{index}"))).unwrap())
        .filter(|id| !id.is_empty())
        .collect();
    assert_eq!(winners, vec![first.id]);
    assert_eq!(
        repo.queue_place(&second.id).unwrap().unwrap().wait_reason,
        Some("project_limit")
    );
}

#[test]
fn queue_claim_subprocess() {
    use std::{
        fs,
        path::PathBuf,
        thread,
        time::{Duration, Instant},
    };

    let Some(project) = std::env::var_os("TEST_QUEUE_CLAIM_PROJECT") else {
        return;
    };
    let root = PathBuf::from(project);
    let index = std::env::var("TEST_QUEUE_CLAIM_INDEX").unwrap();
    let mut repo =
        Repository::open(&orchestrator_runtime::workspace::database_path(&root)).unwrap();
    fs::write(root.join(format!("claim-ready-{index}")), []).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !root.join("claim-start").exists() {
        assert!(
            Instant::now() < deadline,
            "o processo pai não liberou a disputa"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let winner = repo
        .claim_next(root.to_str().unwrap(), "")
        .unwrap()
        .map(|task| task.id);
    fs::write(
        root.join(format!("claim-result-{index}")),
        winner.unwrap_or_default(),
    )
    .unwrap();
}

#[test]
fn concurrent_cancel_wins_and_leaves_no_ghost_event() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("o.db");
    let mut first = Repository::open(&path).unwrap();
    let mut second = Repository::open(&path).unwrap();
    let mut task = TaskRecord::new("corrigir o bug", "/p");
    first.create(&task).unwrap();
    first
        .transition(&mut task, TaskState::Analyzing, note())
        .unwrap();

    let mut other = second.require(&task.id).unwrap();
    second
        .transition(&mut other, TaskState::Cancelled, note())
        .unwrap();

    let error = first
        .transition(&mut task, TaskState::RetrievingMemory, note())
        .unwrap_err();
    assert!(matches!(error, Error::AlreadyTerminal { .. }));
    assert_eq!(first.list_events(&task.id).unwrap().len(), 2);

    // Objeto velho em memória também não ressuscita a task.
    task.status = TaskState::Validating;
    first.save(&mut task).unwrap();
    assert_eq!(task.status, TaskState::Cancelled);
    assert_eq!(
        first.require(&task.id).unwrap().status,
        TaskState::Cancelled
    );
}

#[test]
fn a_dead_consolidating_task_releases_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let mut repo = Repository::open(&dir.path().join("o.db")).unwrap();
    let mut lost = TaskRecord::new("tarefa órfã", "/p");
    lost.status = TaskState::Consolidating;
    repo.create(&lost).unwrap();
    repo.add_event(&lost.id, &old_signal()).unwrap();

    let mut next = TaskRecord::new("outra tarefa", "/p");
    repo.admit(&mut next, note()).unwrap();
    assert_eq!(next.status, TaskState::Analyzing);
    assert_eq!(repo.require(&lost.id).unwrap().status, TaskState::Failed);
}

fn old_signal() -> orchestrator_runtime::repository::Event {
    let mut event =
        orchestrator_runtime::repository::Event::new("loop_progress", serde_json::json!({}));
    event.timestamp = "2020-01-01T00:00:00+00:00".into();
    event
}

fn abandoned_task(
    project: &std::path::Path,
    repo: &mut Repository,
    status: TaskState,
    iteration: i64,
) -> TaskRecord {
    let mut task = TaskRecord::new("tarefa anterior", &project.to_string_lossy());
    task.status = status;
    task.iteration = iteration;
    repo.create(&task).unwrap();
    repo.add_event(&task.id, &old_signal()).unwrap();
    task
}

#[test]
fn an_interrupted_planner_keeps_the_project_without_a_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path();
    let mut repo = Repository::open(&project.join("o.db")).unwrap();
    let lost = abandoned_task(project, &mut repo, TaskState::Planning, 0);
    let runs = orchestrator_runtime::workspace::database_path(project).with_file_name("runs");
    std::fs::create_dir_all(&runs).unwrap();
    std::fs::write(runs.join(format!("{}.lock", lost.id)), []).unwrap();
    let next = TaskRecord::new("outra tarefa", &lost.project_path);
    let error = repo
        .register(&next, orchestrator_runtime::repository::WhenBusy::Refuse)
        .unwrap_err()
        .to_string();
    for expected in [&lost.id, "interrompida", "resume", "cancel"] {
        assert!(error.contains(expected), "{error}");
    }
    assert_eq!(repo.require(&lost.id).unwrap().status, TaskState::Planning);
}

#[test]
fn a_live_owner_keeps_the_project_with_an_old_signal() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path();
    let mut repo = Repository::open(&project.join("o.db")).unwrap();
    let running = abandoned_task(project, &mut repo, TaskState::Executing, 1);
    let _owner = orchestrator_runtime::checkpoint::Owner::claim(project, &running.id).unwrap();
    let mut next = TaskRecord::new("outra tarefa", &running.project_path);
    assert!(
        matches!(repo.admit(&mut next, note()), Err(Error::WorkspaceBusy { id, .. }) if id == running.id)
    );
    assert_eq!(
        repo.require(&running.id).unwrap().status,
        TaskState::Executing
    );
}

#[test]
fn a_recent_stopped_task_without_a_checkpoint_requires_cancellation() {
    use orchestrator_runtime::{checkpoint, repository::Event, workspace::database_path};

    for corrupt_checkpoint in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path();
        let mut repo = Repository::open(&project.join("o.db")).unwrap();
        let lost = abandoned_task(project, &mut repo, TaskState::Executing, 1);
        repo.add_event(
            &lost.id,
            &Event::new("loop_progress", serde_json::json!({})),
        )
        .unwrap();
        let runs = database_path(project).with_file_name("runs");
        std::fs::create_dir_all(&runs).unwrap();
        std::fs::write(runs.join(format!("{}.lock", lost.id)), []).unwrap();
        if corrupt_checkpoint {
            std::fs::write(runs.join(format!("{}.json", lost.id)), b"{").unwrap();
        }

        let next = TaskRecord::new("outra tarefa", &lost.project_path);
        let message = repo
            .register(&next, orchestrator_runtime::repository::WhenBusy::Refuse)
            .unwrap_err()
            .to_string();
        for expected in [
            "parou",
            "não dá para retomá-la",
            &format!("cancel {}", lost.id),
        ] {
            assert!(message.contains(expected), "{message}");
        }
        assert!(!message.contains("espere"), "{message}");
        assert_eq!(repo.require(&lost.id).unwrap().status, TaskState::Executing);
        checkpoint::cancel(&mut repo, project, &lost.id, "desisti").unwrap();
        assert_eq!(std::fs::read_dir(runs).unwrap().count(), 0);
        if corrupt_checkpoint {
            let result = orchestrator_runtime::view::result(&repo, &lost.id).unwrap();
            assert_eq!(result["status"], "CANCELLED");
            assert_eq!(
                result["warnings"],
                serde_json::json!([
                    "Não foi possível identificar os arquivos alterados: o ponto de retomada está ilegível."
                ]),
                "{result}"
            );
        }
        repo.register(&next, orchestrator_runtime::repository::WhenBusy::Refuse)
            .unwrap();
    }
}

#[test]
fn stale_tasks_without_a_way_to_resume_leave_no_run_files() {
    for lock_left_behind in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path();
        let mut repo = Repository::open(&project.join("o.db")).unwrap();
        let lost = abandoned_task(project, &mut repo, TaskState::Executing, 1);
        let runs = orchestrator_runtime::workspace::database_path(project).with_file_name("runs");
        std::fs::create_dir_all(&runs).unwrap();
        let suffix = if lock_left_behind { "lock" } else { "json" };
        std::fs::write(runs.join(format!("{}.{suffix}", lost.id)), []).unwrap();
        std::fs::write(runs.join(format!("{}.json.tmp", lost.id)), []).unwrap();
        let mut next = TaskRecord::new("outra tarefa", &lost.project_path);
        if lock_left_behind {
            repo.admit(&mut next, note()).unwrap();
        } else {
            repo.register(&next, orchestrator_runtime::repository::WhenBusy::Refuse)
                .unwrap();
        }
        assert_eq!(repo.require(&lost.id).unwrap().status, TaskState::Cancelled);
        assert_eq!(std::fs::read_dir(&runs).unwrap().count(), 0);
    }
}

#[test]
fn an_interrupted_consolidating_task_can_be_discarded() {
    use orchestrator_runtime::checkpoint::{self, Checkpoint};

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path();
    let mut repo = Repository::open(&project.join("o.db")).unwrap();
    let lost = abandoned_task(project, &mut repo, TaskState::Consolidating, 1);
    Checkpoint::default().save(project, &lost.id).unwrap();
    let runs = orchestrator_runtime::workspace::database_path(project).with_file_name("runs");
    std::fs::write(runs.join(format!("{}.lock", lost.id)), []).unwrap();
    let cancelled = checkpoint::cancel(&mut repo, project, &lost.id, "desisti").unwrap();
    assert_eq!(cancelled.status, TaskState::Failed);
    assert_eq!(cancelled.error.as_deref(), Some("desisti"));
    assert_eq!(std::fs::read_dir(runs).unwrap().count(), 0);
    repo.register(
        &TaskRecord::new("outra tarefa", &lost.project_path),
        orchestrator_runtime::repository::WhenBusy::Refuse,
    )
    .unwrap();
}

#[test]
fn refused_admission_keeps_files_for_tasks_rolled_back_with_the_transaction() {
    use orchestrator_runtime::checkpoint::Checkpoint;

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path();
    let mut repo = Repository::open(&project.join("o.db")).unwrap();
    let lost = abandoned_task(project, &mut repo, TaskState::Executing, 1);
    Checkpoint::default().save(project, &lost.id).unwrap();
    let waiting = abandoned_task(project, &mut repo, TaskState::WaitingForUser, 0);
    let next = TaskRecord::new("outra tarefa", &lost.project_path);
    assert!(
        matches!(repo.register(&next, orchestrator_runtime::repository::WhenBusy::Refuse), Err(Error::WorkspaceBusy { id, .. }) if id == waiting.id)
    );
    assert_eq!(repo.require(&lost.id).unwrap().status, TaskState::Executing);
    assert!(Checkpoint::load(project, &lost.id).unwrap().is_some());
}

#[test]
fn owned_run_with_unreadable_checkpoint_cancels_and_cleans_up() {
    use orchestrator_runtime::{checkpoint, view, workspace::database_path};

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path();
    let db = project.join("o.db");
    let mut repo = Repository::open(&db).unwrap();
    let task = abandoned_task(project, &mut repo, TaskState::Executing, 1);
    let owner = checkpoint::Owner::claim(project, &task.id).unwrap();
    let runs = database_path(project).with_file_name("runs");
    std::fs::write(runs.join(format!("{}.json", task.id)), b"{").unwrap();
    let mut stopped = false;
    let cancelled = checkpoint::cancel_owned_run(&mut repo, project, &task.id, "desisti", || {
        assert_eq!(
            Repository::open(&db)
                .unwrap()
                .require(&task.id)
                .unwrap()
                .status,
            TaskState::Cancelled
        );
        stopped = true;
    })
    .unwrap();
    assert!(stopped);
    assert_eq!(cancelled.status, TaskState::Cancelled);
    drop(checkpoint::clean_owned_run_for_exit(project, &task.id));
    drop(owner);
    assert_eq!(std::fs::read_dir(runs).unwrap().count(), 0);
    let result = view::result(&repo, &task.id).unwrap();
    assert_eq!(
        result["warnings"],
        serde_json::json!([
            "Não foi possível identificar os arquivos alterados: o ponto de retomada está ilegível."
        ])
    );
}

#[test]
fn owned_run_collects_git_changes_after_stopping_children() {
    use orchestrator_runtime::{checkpoint, git_workspace::Baseline, view};

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(project)
            .status()
            .unwrap()
            .success()
    );
    let start = Baseline::capture(project);
    assert!(start.is_available());
    let mut repo = Repository::open(&project.join("o.db")).unwrap();
    let task = abandoned_task(project, &mut repo, TaskState::Executing, 1);
    let owner = checkpoint::Owner::claim(project, &task.id).unwrap();
    let mut saved = checkpoint::Checkpoint::default();
    saved.start = Some(start);
    saved.save(project, &task.id).unwrap();
    checkpoint::cancel_owned_run(&mut repo, project, &task.id, "desisti", || {
        std::fs::write(project.join("last-write.txt"), "final").unwrap();
    })
    .unwrap();
    let result = view::result(&repo, &task.id).unwrap();
    assert!(
        result["changed_files"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("last-write.txt")),
        "{result}"
    );
    drop(checkpoint::clean_owned_run_for_exit(project, &task.id));
    drop(owner);
}

#[test]
fn interrupt_cleanup_only_removes_files_owned_by_this_process() {
    use orchestrator_runtime::{
        checkpoint::{Checkpoint, Owner, clean_owned_run_for_exit},
        workspace::database_path,
    };

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path();
    let owner = Owner::claim(project, "owned").unwrap();
    let runs = database_path(project).with_file_name("runs");
    let foreign_lock = std::fs::File::create(runs.join("foreign.lock")).unwrap();
    foreign_lock.try_lock().unwrap();
    for id in ["owned", "foreign"] {
        Checkpoint::default().save(project, id).unwrap();
        std::fs::write(runs.join(format!("{id}.json.tmp")), []).unwrap();
    }

    drop(clean_owned_run_for_exit(project, "foreign"));
    drop(clean_owned_run_for_exit(project, "owned"));
    drop(owner);
    for suffix in ["lock", "json", "json.tmp"] {
        assert!(!runs.join(format!("owned.{suffix}")).exists());
        assert!(runs.join(format!("foreign.{suffix}")).exists());
    }
}

#[test]
fn admit_can_resume_a_task_with_a_dead_owner() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("o.db");
    let mut first = Repository::open(&path).unwrap();
    let mut second = Repository::open(&path).unwrap();
    let mut task = TaskRecord::new("tarefa órfã", "/p");
    task.status = TaskState::Executing;
    first.create(&task).unwrap();
    first.add_event(&task.id, &old_signal()).unwrap();
    second.admit(&mut task, note()).unwrap();
    assert_eq!(task.status, TaskState::Analyzing);
}

#[test]
fn a_stale_save_preserves_the_state_after_resume() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("o.db");
    let mut first = Repository::open(&path).unwrap();
    let mut second = Repository::open(&path).unwrap();
    let mut task = TaskRecord::new("tarefa em pausa", "/p");
    task.status = TaskState::WaitingForUser;
    first.create(&task).unwrap();
    let mut stale = second.require(&task.id).unwrap();
    first.admit(&mut task, note()).unwrap();
    second.save(&mut stale).unwrap();
    assert_eq!(stale.status, TaskState::Analyzing);
    assert_eq!(
        first.require(&task.id).unwrap().status,
        TaskState::Analyzing
    );
}

#[test]
fn invalid_transition_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut repo = Repository::open(&dir.path().join("o.db")).unwrap();
    let mut task = TaskRecord::new("x", "/p");
    repo.create(&task).unwrap();
    assert!(
        repo.transition(&mut task, TaskState::Testing, note())
            .is_err()
    );
    assert_eq!(task.status, TaskState::Received);
    assert!(repo.list_events(&task.id).unwrap().is_empty());
}

#[test]
fn active_and_queued_are_per_project() {
    let dir = tempfile::tempdir().unwrap();
    let mut repo = Repository::open(&dir.path().join("o.db")).unwrap();
    let mut create = |project: &str, status| {
        let mut task = TaskRecord::new("x", project);
        task.status = status;
        repo.create(&task).unwrap();
        task.id
    };
    let running = create("/a", TaskState::Executing);
    let queued = create("/a", TaskState::Queued);
    create("/b", TaskState::Executing);
    create("/a", TaskState::Completed);
    let ids = |tasks: Vec<TaskRecord>| tasks.into_iter().map(|t| t.id).collect::<Vec<_>>();
    assert_eq!(ids(repo.list_active("/a").unwrap()), [running]);
    assert_eq!(ids(repo.list_queued("/a").unwrap()), [queued]);
}

#[test]
fn refuses_an_older_schema() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("o.db");
    Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE task_events (id INTEGER, task_id TEXT)")
        .unwrap();
    for result in [
        Repository::open(&path).map(|_| ()),
        Repository::open_read_only(&path).map(|_| ()),
    ] {
        let Err(error @ Error::OlderSchema(_)) = result else {
            panic!("esperava recusa do banco antigo");
        };
        let message = error.to_string();
        assert!(message.contains("orchestrator update"), "{message}");
        assert!(message.contains("Python"), "{message}");
        assert!(message.contains("docs/troubleshooting.md"), "{message}");
    }
}

#[test]
fn criteria() {
    assert!(AcceptanceCriterion::new("a", "código bom", CriterionKind::Custom).is_err());
    assert!(AcceptanceCriterion::new("a", "curto", CriterionKind::Custom).is_err());
    let legacy: AcceptanceCriterion =
        serde_json::from_str(r#"{"id":"1","description":"A suite de testes passa"}"#).unwrap();
    assert_eq!(legacy.kind, CriterionKind::TestsPass);
    assert_eq!(legacy.check.kind, CriterionKind::TestsPass);
    let both: AcceptanceCriterion = serde_json::from_str(
        r#"{"id":"1","description":"qualquer","kind":"custom","check":{"kind":"evidence"}}"#,
    )
    .unwrap();
    assert_eq!(both.kind, CriterionKind::Evidence);
}

#[test]
fn orphan_adoption_leaves_recent_and_owned_received_tasks_alone() {
    use orchestrator_runtime::{
        checkpoint::Owner,
        repository::{Registration, WhenBusy},
    };

    for old_and_owned in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().to_str().unwrap();
        let db = dir.path().join("o.db");
        let mut repo = Repository::open(&db).unwrap();
        let received = TaskRecord::new("RECEIVED", project);
        repo.create(&received).unwrap();
        let _owner = if old_and_owned {
            Connection::open(&db)
                .unwrap()
                .execute(
                    "UPDATE tasks SET created_at = '2000-01-01 00:00:00.000000' WHERE id = ?1",
                    [&received.id],
                )
                .unwrap();
            Some(Owner::claim(dir.path(), &received.id).unwrap())
        } else {
            Connection::open(&db)
                .unwrap()
                .execute(
                    "UPDATE tasks SET created_at = '2999-01-01 00:00:00.000000' WHERE id = ?1",
                    [&received.id],
                )
                .unwrap();
            None
        };
        let next = TaskRecord::new("próxima", project);
        let Registration::Queued(place) = repo.register(&next, WhenBusy::Queue).unwrap() else {
            panic!("RECEIVED deveria bloquear o projeto");
        };
        assert_eq!(place.front.unwrap().id, received.id);
        assert!(repo.claim_next(project, "").unwrap().is_none());
        assert_eq!(
            repo.require(&received.id).unwrap().status,
            TaskState::Received
        );
    }
}

#[test]
fn orphans_are_adopted_and_claimed_by_creation_then_insertion_order() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().to_str().unwrap();
    let db = dir.path().join("o.db");
    let mut repo = Repository::open(&db).unwrap();
    let sql = Connection::open(&db).unwrap();
    let mut ids = Vec::new();
    for day in [2, 1, 1] {
        let task = TaskRecord::new("órfã", project);
        repo.create(&task).unwrap();
        sql.execute(
            "UPDATE tasks SET created_at = ?1 WHERE id = ?2",
            rusqlite::params![format!("2000-01-0{day} 00:00:00.000000"), task.id],
        )
        .unwrap();
        ids.push(task.id);
    }
    ids.rotate_left(1);
    for expected in &ids {
        let next = repo.claim_next(project, "").unwrap().unwrap();
        assert_eq!(&next.id, expected);
        repo.cancel(&next.id, "teste").unwrap();
    }
    let mut stmt = sql.prepare("SELECT task_id FROM task_events WHERE json_extract(data_json, '$.reason') = 'orphan_adopted' ORDER BY sequence").unwrap();
    let adopted = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(adopted, ids);
    assert!(repo.claim_next(project, "").unwrap().is_none());
}

#[test]
fn interrupt_cleanup_releases_the_queue_before_process_exit() {
    use orchestrator_runtime::{
        checkpoint::{Owner, clean_owned_run_for_exit},
        repository::{Registration, WhenBusy},
        workspace::database_path,
    };
    use std::{sync::mpsc, time::Duration};

    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let project = path.to_str().unwrap();
        let mut repo = Repository::open(&path.join("o.db")).unwrap();
        let lost = abandoned_task(path, &mut repo, TaskState::Executing, 1);
        let front = TaskRecord::new("Frente", project);
        let owner = Owner::claim(path, &front.id).unwrap();
        let runs = database_path(path).with_file_name("runs");
        std::fs::write(runs.join(format!("{}.lock", lost.id)), []).unwrap();
        repo.create(&front).unwrap();
        let next = TaskRecord::new("Próxima", project);
        assert!(matches!(
            repo.register(&next, WhenBusy::Queue).unwrap(),
            Registration::Queued(_)
        ));
        repo.cancel(&front.id, "teste").unwrap();
        assert!(repo.claim_next(project, "").unwrap().is_none());
        let cleanup = clean_owned_run_for_exit(path, &front.id);
        assert_eq!(repo.claim_next(project, "").unwrap().unwrap().id, next.id);
        assert!(!runs.join(format!("{}.lock", front.id)).exists());
        drop(cleanup);
        drop(owner);
        send.send(()).unwrap();
    });
    receive.recv_timeout(Duration::from_secs(30)).unwrap();
}

#[test]
fn no_queue_reports_finishing_without_suggesting_cancellation() {
    use orchestrator_runtime::{
        checkpoint::Owner,
        repository::{Registration, WhenBusy},
    };

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let project = path.to_str().unwrap();
    let mut repo = Repository::open(&path.join("o.db")).unwrap();
    let mut front = TaskRecord::new("Terminada", project);
    front.status = TaskState::Completed;
    repo.create(&front).unwrap();
    let owner = Owner::claim(path, &front.id).unwrap();
    let next = TaskRecord::new("Próxima", project);
    let error = repo.register(&next, WhenBusy::Refuse).unwrap_err();
    assert!(
        matches!(&error, Error::WorkspaceFinishing { id, status: TaskState::Completed } if id == &front.id)
    );
    assert!(!error.to_string().contains("cancel"));
    assert!(repo.get(&next.id).unwrap().is_none());
    drop(owner);
    assert_eq!(
        repo.register(&next, WhenBusy::Refuse).unwrap(),
        Registration::Ready
    );
}

#[test]
fn no_queue_waits_for_the_owner_of_a_finished_task() {
    use orchestrator_runtime::{
        checkpoint::Owner,
        repository::{Registration, WhenBusy},
    };
    use std::{sync::mpsc, time::Duration};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let database = path.join("o.db");
    let mut repo = Repository::open(&database).unwrap();
    let mut front = TaskRecord::new("Terminada", path.to_str().unwrap());
    front.status = TaskState::Completed;
    repo.create(&front).unwrap();
    let owner = Owner::claim(path, &front.id).unwrap();
    let next = TaskRecord::new("Próxima", &front.project_path);
    let (ready, entered) = mpsc::channel();
    let (send, result) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        ready.send(()).unwrap();
        send.send(repo.register(&next, WhenBusy::Refuse)).unwrap();
    });
    entered.recv_timeout(Duration::from_secs(30)).unwrap();
    let early = result.recv_timeout(Duration::from_millis(200));
    drop(owner);
    assert!(
        matches!(early, Err(mpsc::RecvTimeoutError::Timeout)),
        "{early:?}"
    );
    assert_eq!(
        result
            .recv_timeout(Duration::from_secs(30))
            .unwrap()
            .unwrap(),
        Registration::Ready
    );
    thread.join().unwrap();
}
