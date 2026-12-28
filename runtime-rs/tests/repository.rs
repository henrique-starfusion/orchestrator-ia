use orchestrator_runtime::{
    Error,
    models::{AcceptanceCriterion, CriterionKind, TaskRecord},
    repository::{Repository, TransitionNote},
    state::TaskState,
};
use rusqlite::Connection;

fn note() -> TransitionNote<'static> {
    TransitionNote::new("teste")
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
    assert!(matches!(
        Repository::open(&path),
        Err(Error::OlderSchema(_))
    ));
    assert!(matches!(
        Repository::open_read_only(&path),
        Err(Error::OlderSchema(_))
    ));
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
