use orchestrator_runtime::git_workspace::Baseline;
use std::{fs, path::Path, process::Command};
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=Teste",
            "-c",
            "user.email=teste@example.com",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn repo_at(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    fs::write(dir.join("seed.txt"), "seed\n").unwrap();
    commit(dir, "seed.txt");
}

fn commit(dir: &Path, path: &str) {
    git(dir, &["add", path]);
    git(dir, &["commit", "-q", "-m", path]);
}

fn repo() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    repo_at(dir.path());
    dir
}

fn files(baseline: &Baseline) -> Vec<String> {
    let changes = baseline.changes();
    assert_eq!(changes.warnings, Vec::<String>::new());
    changes.files.into_iter().collect()
}

#[test]
fn committed_work_is_visible() {
    let dir = repo();
    let baseline = Baseline::capture(dir.path());
    fs::write(dir.path().join("entrega.rs"), "a\n").unwrap();
    commit(dir.path(), "entrega.rs");
    assert_eq!(files(&baseline), ["entrega.rs"]);
}

#[test]
fn committed_then_edited_appears_once() {
    let dir = repo();
    let baseline = Baseline::capture(dir.path());
    fs::write(dir.path().join("entrega.rs"), "a\n").unwrap();
    commit(dir.path(), "entrega.rs");
    fs::write(dir.path().join("entrega.rs"), "b\n").unwrap();
    assert_eq!(files(&baseline), ["entrega.rs"]);
}

#[test]
fn uncommitted_work_is_visible() {
    let dir = repo();
    let baseline = Baseline::capture(dir.path());
    fs::write(dir.path().join("novo.txt"), "x").unwrap();
    fs::remove_file(dir.path().join("seed.txt")).unwrap();
    assert_eq!(files(&baseline), ["novo.txt", "seed.txt"]);
}

#[test]
fn previous_dirt_counts_only_when_edited_again() {
    let dir = repo();
    let seed = dir.path().join("seed.txt");
    fs::write(&seed, "sujo antes\n").unwrap();
    let baseline = Baseline::capture(dir.path());
    assert!(files(&baseline).is_empty());
    fs::write(&seed, "sujo pela task\n").unwrap();
    assert_eq!(files(&baseline), ["seed.txt"]);
    fs::write(&seed, "seed\n").unwrap();
    assert_eq!(files(&baseline), ["seed.txt"]);
}

#[test]
fn committing_previous_dirt_is_not_a_delivery() {
    let dir = repo();
    fs::write(dir.path().join("alheio.txt"), "de outro\n").unwrap();
    let baseline = Baseline::capture(dir.path());
    commit(dir.path(), "alheio.txt");
    assert!(files(&baseline).is_empty());
}

#[test]
fn repository_without_commits() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    let baseline = Baseline::capture(dir.path());
    assert!(baseline.is_available());
    assert!(files(&baseline).is_empty());
    fs::write(dir.path().join("primeiro.txt"), "x").unwrap();
    commit(dir.path(), "primeiro.txt");
    assert_eq!(files(&baseline), ["primeiro.txt"]);
}

#[test]
fn rewritten_history_warns_and_keeps_uncommitted_work() {
    let dir = repo();
    fs::write(dir.path().join("b.txt"), "b").unwrap();
    commit(dir.path(), "b.txt");
    let baseline = Baseline::capture(dir.path());
    git(dir.path(), &["commit", "-q", "--amend", "-m", "outro"]);
    fs::write(dir.path().join("novo.txt"), "x").unwrap();
    let changes = baseline.changes();
    assert!(changes.files.iter().eq(["novo.txt"]));
    assert_eq!(changes.warnings.len(), 1);
}

#[test]
fn nested_repositories_follow_the_same_rules() {
    let dir = tempfile::tempdir().unwrap();
    let child = dir.path().join("api");
    repo_at(&child);
    let baseline = Baseline::capture(dir.path());
    fs::write(child.join("main.go"), "x").unwrap();
    commit(&child, "main.go");
    fs::write(child.join("solto.go"), "x").unwrap();
    assert_eq!(files(&baseline), ["api/main.go", "api/solto.go"]);
}

#[test]
fn project_in_a_subfolder_of_the_repository() {
    let dir = repo();
    let project = dir.path().join("sub");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("a.txt"), "1").unwrap();
    commit(dir.path(), "sub/a.txt");
    fs::write(project.join("a.txt"), "2").unwrap();
    let baseline = Baseline::capture(&project);
    fs::write(project.join("a.txt"), "3").unwrap();
    commit(dir.path(), "sub/a.txt");
    fs::write(dir.path().join("fora.txt"), "x").unwrap();
    assert_eq!(files(&baseline), ["../fora.txt", "a.txt"]);
    let diff = baseline.diff(&baseline.changes().files);
    assert!(diff.contains("+++ b/a.txt\n@@ -1 +1 @@\n-1\n"), "{diff}");
}

#[test]
fn new_file_in_an_untracked_folder() {
    let dir = repo();
    fs::create_dir(dir.path().join("pasta")).unwrap();
    fs::write(dir.path().join("pasta/velho.txt"), "x").unwrap();
    let baseline = Baseline::capture(dir.path());
    fs::write(dir.path().join("pasta/novo.txt"), "x").unwrap();
    assert_eq!(files(&baseline), ["pasta/novo.txt"]);
}

#[test]
fn diff_covers_committed_and_loose_work_of_each_repository() {
    let dir = repo();
    let child = dir.path().join("api");
    repo_at(&child);
    let baseline = Baseline::capture(dir.path());
    fs::write(dir.path().join("seed.txt"), "pai\n").unwrap();
    fs::write(child.join("seed.txt"), "filho\n").unwrap();
    commit(&child, "seed.txt");
    let diff = baseline.diff(&baseline.changes().files);
    assert!(diff.contains("+pai") && diff.contains("+filho"), "{diff}");
}

#[test]
fn accented_names_and_renames() {
    let dir = repo();
    let baseline = Baseline::capture(dir.path());
    fs::write(dir.path().join("ação nova.txt"), "x").unwrap();
    git(dir.path(), &["mv", "seed.txt", "semente.txt"]);
    assert_eq!(files(&baseline), ["ação nova.txt", "semente.txt"]);
}

#[test]
fn outside_git() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!Baseline::capture(dir.path()).is_available());
}

/// O diff não pode depender da configuração do git de quem roda.
#[test]
fn the_diff_ignores_user_prefixes_and_keeps_accents() {
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let mut command = std::process::Command::new("git");
        let status = command.args(args).current_dir(dir.path()).status();
        assert!(status.unwrap().success());
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "Teste"]);
    git(&["config", "user.email", "teste@example.com"]);
    git(&["config", "diff.noprefix", "true"]);
    std::fs::write(dir.path().join("ação.txt"), "antes\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "inicial"]);
    let baseline = Baseline::capture(dir.path());
    std::fs::write(dir.path().join("ação.txt"), "depois\n").unwrap();
    let diff = baseline.diff(&baseline.changes().files);
    assert!(diff.contains("+++ b/ação.txt"), "{diff}");
}

/// Abrir o banco fora do SQLite soltaria as travas que o próprio processo tem nele.
#[test]
fn the_runtime_database_is_never_read_as_a_project_file() {
    let dir = repo();
    let data = dir.path().join(".orchestrator/data");
    fs::create_dir_all(&data).unwrap();
    let names = [
        "orchestrator.db",
        "orchestrator.db-wal",
        "orchestrator.db-shm",
    ];
    for name in names {
        fs::write(data.join(name), "antes").unwrap();
    }
    let baseline = Baseline::capture(dir.path());
    for name in names {
        fs::write(data.join(name), "depois").unwrap();
    }
    assert!(files(&baseline).is_empty());
}
