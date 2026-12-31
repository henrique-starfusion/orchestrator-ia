//! Leitura e edição sem estragar o que já estava no arquivo.

use orchestrator_runtime::{
    documentation, integrity,
    tools::{Access, Toolbox},
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, time::Duration};
use tempfile::TempDir;

struct Project {
    dir: TempDir,
    tools: Toolbox,
}

impl Project {
    fn new(file: &str, content: &[u8]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(file), content).unwrap();
        let tools = Toolbox::new(dir.path(), Access::Write).unwrap();
        Self { dir, tools }
    }
    fn call(&mut self, name: &str, args: Value) -> Result<String, String> {
        let limit = Duration::from_secs(10);
        self.tools.call(name, &args.to_string(), limit)
    }
    fn bytes(&self, file: &str) -> Vec<u8> {
        fs::read(self.dir.path().join(file)).unwrap()
    }
}

#[test]
fn declared_scope_checks_resolved_targets_before_writing() {
    let mut p = Project::new("fora.txt", b"original");
    p.tools = p.tools.with_scope(&["src/auth".into()]);
    for (tool, args) in [
        ("write_file", json!({"path": "fora.txt", "content": "novo"})),
        (
            "replace_in_file",
            json!({"path": "fora.txt", "old_text": "original", "new_text": "novo"}),
        ),
        (
            "write_file",
            json!({"path": "src/authz/a.txt", "content": "novo"}),
        ),
        (
            "write_file",
            json!({"path": "src/../fora.txt", "content": "novo"}),
        ),
    ] {
        let error = p.call(tool, args.clone()).unwrap_err();
        assert!(
            error.contains(args["path"].as_str().unwrap()) && error.contains("scope_needed"),
            "{error}"
        );
        assert_eq!(p.bytes("fora.txt"), b"original");
        assert!(!p.dir.path().join("src/authz").exists());
    }
    p.call(
        "write_file",
        json!({"path": "./src/auth/a.txt", "content": "dentro"}),
    )
    .unwrap();
    let uppercase = p.call(
        "write_file",
        json!({"path": "SRC/AUTH/a.txt", "content": "maiúsculas"}),
    );
    if cfg!(windows) {
        uppercase.unwrap();
        assert_eq!(p.bytes("src/auth/a.txt"), "maiúsculas".as_bytes());
    } else {
        assert!(uppercase.unwrap_err().contains("scope_needed"));
    }
}

#[test]
fn declared_scope_checks_the_target_of_a_symlink() {
    let mut p = Project::new("fora.txt", b"original");
    fs::create_dir(p.dir.path().join("src")).unwrap();
    let target = p.dir.path().join("fora.txt");
    let link = p.dir.path().join("src/link.txt");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &link).unwrap();
    #[cfg(windows)]
    if let Err(error) = std::os::windows::fs::symlink_file(&target, &link) {
        if matches!(error.raw_os_error(), Some(5 | 1314)) {
            return;
        }
        panic!("falha ao criar link: {error}");
    }
    p.tools = p.tools.with_scope(&["src".into()]);
    let error = p
        .call(
            "write_file",
            json!({"path": "src/link.txt", "content": "novo"}),
        )
        .unwrap_err();
    assert!(
        error.contains("src/link.txt")
            && error.contains("fora.txt")
            && error.contains("scope_needed"),
        "{error}"
    );
    assert_eq!(p.bytes("fora.txt"), b"original");
}

#[test]
fn rewriting_keeps_line_endings_and_bom() {
    let mut p = Project::new("a.cs", b"\xef\xbb\xbfum\r\ndois\r\n");
    p.call(
        "write_file",
        json!({"path": "a.cs", "content": "um\ntres\n"}),
    )
    .unwrap();
    assert_eq!(p.bytes("a.cs"), b"\xef\xbb\xbfum\r\ntres\r\n");
    p.call("write_file", json!({"path": "novo.cs", "content": "um\n"}))
        .unwrap();
    assert_eq!(p.bytes("novo.cs"), b"um\n");
}

#[test]
fn replaces_in_files_with_crlf_and_mixed_endings() {
    let replace = |old: &str, new: &str| json!({"path": "a", "old_text": old, "new_text": new});
    let mut p = Project::new("a", b"um\r\ndois\r\n");
    p.call("replace_in_file", replace("um", "um\nmeio"))
        .unwrap();
    p.call("replace_in_file", replace("meio\ndois", "2\n3"))
        .unwrap();
    assert_eq!(p.bytes("a"), b"um\r\n2\r\n3\r\n");

    let mut p = Project::new("a", b"um\r\ndois\ntres\n");
    p.call("replace_in_file", replace("dois\ntres", "2\n3"))
        .unwrap();
    assert_eq!(p.bytes("a"), b"um\r\n2\n3\n");
}

#[test]
fn search_preserves_order_and_reports_truncation() {
    let mut p = Project::new("c.txt", "alvo\n".repeat(300).as_bytes());
    fs::write(p.dir.path().join("b.txt"), "alvo\n".repeat(250)).unwrap();
    fs::write(p.dir.path().join("a.txt"), "sem resultado\n").unwrap();
    let found = p.call("search", json!({"pattern": "alvo"})).unwrap();
    let expected: String = [("b.txt", 250), ("c.txt", 250)]
        .into_iter()
        .flat_map(|(file, count)| (1..=count).map(move |line| format!("{file}:{line}: alvo\n")))
        .collect();
    assert_eq!(
        found,
        format!("{expected}[há mais resultados; restrinja o caminho ou o padrão]\n")
    );
}

/// Fonte antigo em Windows-1252.
#[test]
fn legacy_encoding_is_found_but_never_damaged() {
    let original = b"// fun\xe7\xe3o Calcular\r\n";
    let mut p = Project::new("a.cs", original);
    let found = p.call("search", json!({"pattern": "Calcular"})).unwrap();
    assert!(found.starts_with("a.cs:1:"), "{found}");
    let read = p.call("read_file", json!({"path": "a.cs"})).unwrap();
    assert!(read.starts_with("[não é UTF-8"), "{read}");
    let edit = json!({"path": "a.cs", "old_text": "Calcular", "new_text": "Somar"});
    p.call("replace_in_file", edit).unwrap_err();
    p.call("write_file", json!({"path": "a.cs", "content": "x"}))
        .unwrap_err();
    assert_eq!(p.bytes("a.cs"), original);
}

#[test]
fn only_real_links_can_fail_the_documentation_review() {
    let review = |text: &str| {
        let p = Project::new("a.md", text.as_bytes());
        fs::write(p.dir.path().join("b (1).md"), "").unwrap();
        let files = BTreeSet::from(["a.md".to_owned()]);
        documentation::review(p.dir.path(), &files).validation
    };
    assert_eq!(review("```js\nlista[i](evento)\n```\n"), "passed");
    assert_eq!(review("use `lista[i](evento)` assim"), "passed");
    assert_eq!(review("[ok](b%20(1).md)"), "passed");
    assert_eq!(review("```\ncódigo\n```\n[ruim](sumiu.md)"), "failed");
    assert_eq!(review("[`nome`](sumiu.md)"), "failed");
}

#[test]
fn a_shorter_fence_cannot_close_a_code_block() {
    let fenced = "````md\n```\n[exemplo](sumiu.md)\n```\n````\n";
    let p = Project::new("a.md", fenced.as_bytes());
    let files = BTreeSet::from(["a.md".to_owned()]);
    assert_eq!(
        documentation::review(p.dir.path(), &files).validation,
        "passed"
    );
    fs::write(
        p.dir.path().join("a.md"),
        format!("{fenced}[ruim](sumiu.md)\n"),
    )
    .unwrap();
    assert_eq!(
        documentation::review(p.dir.path(), &files).validation,
        "failed"
    );
}

#[test]
fn skip_findings_distinguish_test_apis_from_iteration() {
    for (path, line, expected) in [
        ("tests/Values.cs", "itens.Skip(1)", false),
        ("tests/Values.cs", "list.Skip(1)", false),
        ("tests/Values.cs", "t.Skip(1)", false),
        ("tests/values.rs", "lines.skip(1)", false),
        ("tests/values.rs", "t.skip(1)", false),
        ("tests/values.rs", ".skip(1)", false),
        ("tests/values.rs", "let skip = 1;", false),
        ("tests/values.rs", "let text = \"[Skip\";", false),
        ("tests/Values.cs", "Skip = \"motivo\")]", true),
        ("tests/Values.cs", "[Skip]", true),
        ("tests/values_test.go", "t.Skip(\"motivo\")", true),
        ("tests/Values.cs", "Assert.Skip(\"motivo\")", true),
        ("tests/values.test.ts", "this.skip()", true),
        ("tests/values.test.ts", "it.skip('caso', run)", true),
        ("tests/Values.cs", "[Fact(Skip = \"motivo\")]", true),
        ("tests/values.rs", "#[ignore]", true),
    ] {
        let diff = format!(
            "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -0,0 +1 @@\n+{line}\n"
        );
        let found = integrity::analyze(&diff);
        assert_eq!(
            found.iter().any(|finding| finding.kind == "tests_skipped"),
            expected,
            "{path}: {line}: {found:?}"
        );
    }
}

#[test]
fn diff_content_is_not_mistaken_for_a_header() {
    let diff = "diff --git a/tests/a.sql b/tests/a.sql\n--- a/tests/a.sql\n+++ b/tests/a.sql\n\
                @@ -1,2 +1 @@\n--- comentário\n+++ i;\n-assert x\n";
    let found = integrity::analyze(diff);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].path, "tests/a.sql");
}

/// Abrir o banco fora do SQLite soltaria as travas que o próprio processo tem nele.
#[test]
fn the_runtime_database_is_neither_read_nor_searched() {
    let mut p = Project::new("notas.txt", b"marca");
    let data = p.dir.path().join(".orchestrator/data");
    fs::create_dir_all(&data).unwrap();
    for name in ["orchestrator.db", "orchestrator.db-shm"] {
        fs::write(data.join(name), "marca").unwrap();
        let path = format!(".orchestrator/data/{name}");
        assert!(p.call("read_file", json!({ "path": path })).is_err());
    }
    let hits = p.call("search", json!({"pattern": "marca"})).unwrap();
    assert!(
        hits.contains("notas.txt") && !hits.contains("orchestrator.db"),
        "{hits}"
    );
}
