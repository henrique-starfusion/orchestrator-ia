//! Sinais de que um teste foi enfraquecido para a suíte passar
//! (`validation/test_integrity.py`). São mecânicos e nunca reprovam sozinhos:
//! obrigam o validador a conferir.

use crate::loops::regex;
use regex::Regex;
use serde::Serialize;
use std::sync::LazyLock;

static TEST_PATH: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)(^|[/\\])(tests?|spec|__tests__)([/\\]|$)|(test_|_test\.|\.test\.|\.spec\.|Tests?\.cs$)",
    )
});
static ASSERT: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)\b(assert\w*|Assert\.\w+|expect\s*\(|should\b|\.Should\(\)|EXPECT_\w+)")
});
static SKIP: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?i)(@pytest\.mark\.skip|@unittest\.skip|pytest\.skip\(|",
        r"\b(it|test|describe)\.skip\s*\(|\bxit\s*\(|\bxdescribe\s*\(|",
        r"\[Ignore|@Ignore|#\[ignore)",
    ))
});
static DOTNET_SKIP: LazyLock<Regex> = LazyLock::new(|| regex(r"\[Skip|\bSkip\s*="));
static XUNIT_SKIP: LazyLock<Regex> = LazyLock::new(|| regex(r"\bAssert\.Skip\s*\("));
static GO_SKIP: LazyLock<Regex> = LazyLock::new(|| regex(r"\b(?:(?:t|b|f|tb)|T\(\))\.Skip\s*\("));
static JS_SKIP: LazyLock<Regex> =
    LazyLock::new(|| regex(r"\b(?:this|t|ctx|context|suite)\.skip\s*\("));

fn skips_test(path: &str, line: &str) -> bool {
    SKIP.is_match(line)
        || match path.rsplit_once('.').map(|(_, ext)| ext) {
            Some("cs") => DOTNET_SKIP.is_match(line) || XUNIT_SKIP.is_match(line),
            Some("fs" | "vb") => DOTNET_SKIP.is_match(line),
            Some("go") => GO_SKIP.is_match(line),
            Some("js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts") => {
                JS_SKIP.is_match(line)
            }
            _ => false,
        }
}
static DECLARATION: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(def\s+test_\w+|\bit\s*\(|\btest\s*\(|\[Fact\]|\[Theory\]|func\s+Test\w+|#\[test\])")
});

pub fn is_test_path(path: &str) -> bool {
    TEST_PATH.is_match(&path.replace('\\', "/"))
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Finding {
    pub kind: &'static str,
    pub path: String,
    pub detail: String,
}

#[derive(Default)]
struct Delta {
    old_path: String,
    path: String,
    /// Já passou do cabeçalho: daqui em diante `---` e `+++` são conteúdo.
    body: bool,
    asserts: (usize, usize),
    declarations: (usize, usize),
    skips: Vec<String>,
}

/// Lê um diff unificado. Só arquivos de teste contam.
pub fn analyze(diff: &str) -> Vec<Finding> {
    let mut files: Vec<Delta> = vec![];
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            files.push(Delta::default());
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        if let Some(path) = line.strip_prefix("+++ ").filter(|_| !file.body) {
            file.body = true;
            let path = path.trim();
            file.path = if path == "/dev/null" {
                file.old_path.clone() // teste apagado por inteiro
            } else {
                path.strip_prefix("b/").unwrap_or(path).to_owned()
            };
        } else if let Some(path) = line.strip_prefix("---").filter(|_| !file.body) {
            let path = path.trim();
            file.old_path = path.strip_prefix("a/").unwrap_or(path).to_owned();
        } else if let Some(added) = line.strip_prefix('+') {
            file.asserts.1 += usize::from(ASSERT.is_match(added));
            file.declarations.1 += usize::from(DECLARATION.is_match(added));
            if skips_test(&file.path, added) {
                file.skips.push(added.trim().chars().take(120).collect());
            }
        } else if let Some(removed) = line.strip_prefix('-') {
            file.asserts.0 += usize::from(ASSERT.is_match(removed));
            file.declarations.0 += usize::from(DECLARATION.is_match(removed));
        }
    }
    let mut findings = vec![];
    for file in files.iter().filter(|f| is_test_path(&f.path)) {
        let mut add = |kind, detail| {
            findings.push(Finding {
                kind,
                path: file.path.clone(),
                detail,
            });
        };
        let (removed, added) = file.asserts;
        if removed > added {
            add(
                "assertions_removed",
                format!("{removed} asserção(ões) removida(s) contra {added} adicionada(s)"),
            );
        }
        if let Some(example) = file.skips.first() {
            add(
                "tests_skipped",
                format!(
                    "{} teste(s) desligado(s), como `{example}`",
                    file.skips.len()
                ),
            );
        }
        let (removed, added) = file.declarations;
        if removed > added {
            add(
                "tests_deleted",
                format!("{removed} caso(s) de teste removido(s) contra {added} adicionado(s)"),
            );
        }
    }
    findings
}
