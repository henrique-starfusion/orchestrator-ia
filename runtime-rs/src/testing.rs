//! Suítes do projeto, descobertas pelos arquivos de cada tecnologia
//! (`testing/discovery.py`). Quem decide se passou é o código de saída, não o modelo.

use crate::{
    Result, ai_host, failures,
    json::{self, Name},
    process, redact,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const KEEP_OUTPUT: usize = 8000;
pub(crate) const CAPTURE_CUT_NOTE: &str = "Saída cortada pelo limite de captura; só o começo e o fim foram lidos, sem comparação de falhas.";
const COMPARE_OUTPUT: u64 = 32 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Suite {
    pub command: Vec<String>,
    pub source: String,
    /// Pasta em que roda, relativa ao projeto; vazia na raiz.
    pub dir: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TestRun {
    pub command: String,
    pub exit_code: Option<i32>,
    pub duration_s: f64,
    pub stdout: String,
    pub stderr: String,
    #[serde(default)]
    pub failure_excerpt: String,
    /// `passed`, `failed`, `timeout` ou `skipped`.
    #[serde(deserialize_with = "json::name")]
    pub status: Name,
    pub discovery_source: String,
    /// Pasta em que rodou, relativa ao projeto; vazia na raiz.
    pub dir: String,
    /// `introduced` é falha desta tarefa; `preexisting` já falhava antes dela.
    #[serde(deserialize_with = "json::optional_name")]
    pub failure_kind: Option<Name>,
    #[serde(default)]
    pub failures: Option<Vec<String>>,
    #[serde(default)]
    pub failures_ambiguous: bool,
    /// A lista de testes não explica um total emitido por outra ferramenta.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) unexplained_total: bool,
    #[serde(default)]
    pub new_failures: Vec<String>,
    #[serde(default)]
    pub output_digest: Option<String>,
    #[serde(default)]
    pub note: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) neighbor_writes: Vec<String>,
}

impl TestRun {
    /// Falha que conta contra a tarefa. Suíte já quebrada e ferramenta ausente não contam.
    pub fn is_blocking(&self) -> bool {
        self.status == "timeout"
            || (!matches!(self.status, "passed" | "skipped")
                && self.failure_kind != Some("preexisting"))
    }

    pub(crate) fn append_note(&mut self, note: &str) {
        if !self.note.is_empty() {
            self.note.push(' ');
        }
        self.note.push_str(note);
    }

    fn skipped(suite: &Suite, kind: &'static str, reason: String) -> Self {
        Self {
            command: suite.command.join(" "),
            exit_code: None,
            duration_s: 0.0,
            stdout: String::new(),
            stderr: reason,
            failure_excerpt: String::new(),
            status: "skipped",
            discovery_source: suite.source.clone(),
            dir: suite.dir.clone(),
            failure_kind: Some(kind),
            failures: None,
            failures_ambiguous: false,
            unexplained_total: false,
            new_failures: Vec::new(),
            output_digest: None,
            note: String::new(),
            neighbor_writes: Vec::new(),
        }
    }

    /// `cargo test em runtime`: o comando sozinho se repete num projeto com várias pastas.
    pub fn label(&self) -> String {
        if self.dir.is_empty() {
            self.command.clone()
        } else {
            format!("{} em {}", self.command, self.dir)
        }
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

/// Alvo explícito: o .NET 10 recusa `dotnet test` sem argumento em alguns layouts (bug-062).
fn dotnet_target(names: &[String]) -> Option<&String> {
    [".sln", ".slnx", ".csproj"]
        .iter()
        .find_map(|ext| names.iter().find(|n| n.ends_with(ext)))
}

fn has_python_file(dir: &Path) -> bool {
    dir.is_dir()
        && ignore::WalkBuilder::new(dir)
            .standard_filters(false)
            .build()
            .flatten()
            .any(|e| e.path().extension().is_some_and(|x| x == "py"))
}

fn discover_in(project: &Path, dir: &str) -> Vec<Suite> {
    let path = project.join(dir);
    let names = names(&path);
    let has = |name: &str| path.join(name).is_file();
    let mut suites = vec![];
    let mut add = |command: &[&str], source: &str| {
        suites.push(Suite {
            command: command.iter().map(|s| (*s).to_owned()).collect(),
            source: if dir.is_empty() {
                source.to_owned()
            } else {
                format!("{dir}/{source}")
            },
            dir: dir.to_owned(),
        });
    };
    if has("package.json") {
        add(&["npm", "test"], "package.json");
    }
    // Não varre `**/test_*.py`: em projeto Node isso acharia arquivos de node_modules.
    let python = [
        "pyproject.toml",
        "setup.py",
        "setup.cfg",
        "requirements.txt",
    ]
    .iter()
    .any(|f| has(f))
        || has_python_file(&path.join("tests"))
        || names
            .iter()
            .any(|n| n.starts_with("test_") && n.ends_with(".py"));
    if python {
        if which("pytest").is_some() {
            add(&["pytest", "-q"], "pytest");
        } else {
            add(&["python", "-m", "pytest", "-q"], "python -m pytest");
        }
    }
    if has("Cargo.toml") {
        add(&["cargo", "test"], "Cargo.toml");
    }
    if has("go.mod") {
        // `-short` pula os testes que dependem de rede (bug-054).
        add(&["go", "test", "-short", "./..."], "go.mod");
    }
    if let Some(target) = dotnet_target(&names) {
        add(&["dotnet", "test", target], "dotnet");
    }
    if has("pom.xml") {
        add(&["mvn", "test"], "pom.xml");
    }
    if has("build.gradle") || has("build.gradle.kts") {
        add(&["gradle", "test"], "gradle");
    }
    if fs::read(path.join("Makefile"))
        .is_ok_and(|text| String::from_utf8_lossy(&text).contains("test:"))
    {
        add(&["make", "test"], "Makefile");
    }
    suites
}

const NOISE: &[&str] = &[
    "node_modules",
    "bin",
    "obj",
    "dist",
    "build",
    "out",
    "target",
    "vendor",
    "packages",
    "__pycache__",
    "graphify-out",
];
const MARKERS: &[&str] = &[
    "package.json",
    "pyproject.toml",
    "setup.py",
    "requirements.txt",
    "Cargo.toml",
    "go.mod",
    "pom.xml",
    "build.gradle",
    "Makefile",
];

/// Pastas com tecnologia própria, até dois níveis abaixo da raiz (bug-056).
fn stack_dirs(project: &Path) -> Vec<String> {
    fn walk(project: &Path, dir: &str, depth: usize, found: &mut Vec<String>) {
        for name in names(&project.join(dir)) {
            let child = if dir.is_empty() {
                name.clone()
            } else {
                format!("{dir}/{name}")
            };
            let path = project.join(&child);
            if !path.is_dir()
                || name.starts_with('.')
                || NOISE.contains(&name.to_lowercase().as_str())
                || path.join(".git").exists()
            {
                continue;
            }
            if MARKERS.iter().any(|m| path.join(m).is_file())
                || dotnet_target(&names(&path)).is_some()
                || has_python_file(&path.join("tests"))
            {
                found.push(child);
            } else if depth < 2 {
                walk(project, &child, depth + 1, found);
            }
        }
    }
    let mut found = vec![];
    walk(project, "", 1, &mut found);
    found
}

/// Suítes das subpastas. Fica de fora a tecnologia que a raiz já testa: um
/// `dotnet test App.sln` ou um workspace costuma cobrir os próprios projetos.
fn subfolder_suites(project: &Path, root: &[Suite]) -> Vec<Suite> {
    let covered = |s: &Suite| root.iter().any(|r| r.command[0] == s.command[0]);
    stack_dirs(project)
        .iter()
        .flat_map(|dir| discover_in(project, dir))
        .filter(|s| !covered(s))
        .collect()
}

/// Tudo o que a tarefa pode vir a rodar, para saber o que já falhava antes dela.
/// Repositórios filhos ficam de fora: podem ser muitos, e a tarefa toca poucos.
pub fn discover_all(project: &Path) -> Vec<Suite> {
    let mut suites = discover_in(project, "");
    suites.extend(subfolder_suites(project, &suites));
    suites
}

/// Suítes da raiz, e as dos repositórios filhos e das subpastas que a tarefa tocou.
/// Sem suíte na raiz nem nos filhos, as de todas as subpastas.
pub fn discover(project: &Path, changed: &BTreeSet<String>) -> Vec<Suite> {
    let mut nested: Vec<&str> = changed
        .iter()
        .filter_map(|f| f.split_once('/').map(|(first, _)| first))
        .filter(|first| *first != ".." && project.join(first).join(".git").exists())
        .collect();
    nested.sort_unstable();
    nested.dedup();
    let mut suites = discover_in(project, "");
    let mut below = subfolder_suites(project, &suites);
    suites.extend(nested.iter().flat_map(|dir| discover_in(project, dir)));
    if !suites.is_empty() {
        below.retain(|s| {
            changed
                .iter()
                .any(|f| f.strip_prefix(&s.dir).is_some_and(|f| f.starts_with('/')))
        });
    }
    suites.extend(below);
    suites
}

/// Caminho completo do executável. No Windows acha também `npm.cmd` e afins.
fn which(name: &str) -> Option<PathBuf> {
    let extensions: Vec<String> = if cfg!(windows) {
        env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
            .split(';')
            .map(str::to_owned)
            .collect()
    } else {
        vec![String::new()]
    };
    env::split_paths(&env::var_os("PATH")?)
        .flat_map(|dir| {
            extensions
                .iter()
                .map(move |ext| dir.join(format!("{name}{ext}")))
                .collect::<Vec<_>>()
        })
        .find(|path| is_executable(path))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

pub enum Progress<'a> {
    Started(&'a Suite),
    /// No máximo uma vez por segundo e por saída. O erro devolvido aqui é ignorado.
    Advanced(&'a Advance),
    Finished(&'a mut TestRun),
}

/// Quanto uma suíte em execução já andou. Só para mostrar: o resultado vem da saída completa.
#[derive(Debug, Default)]
pub struct Advance {
    pub passed: usize,
    pub failed: usize,
    /// Pode conter segredos: oculte antes de mostrar.
    pub last_line: String,
    pytest: bool,
    /// O `node:test` repete as falhas no fim.
    repeating: bool,
}

static NODE_RESULT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([✔✖]) .*\(\d[\d.]*ms\)$").unwrap());
static PYTEST_DOTS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([.FEsxX]+)(?:\s+\[\s*\d+%\])?$").unwrap());

impl Advance {
    fn new(command: &[String]) -> Self {
        Self {
            pytest: command.iter().any(|arg| arg == "pytest"),
            ..Self::default()
        }
    }

    fn read(&mut self, lines: &str) {
        for line in lines.split(['\n', '\r']) {
            let line = redact::plain(line);
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with("✖ failing tests") {
                self.repeating = true;
            } else if line.starts_with("test ") && line.ends_with(" ... ok") {
                self.passed += 1;
            } else if line.starts_with("test ") && line.ends_with(" ... FAILED") {
                self.failed += 1;
            } else if self.pytest
                && let Some(found) = PYTEST_DOTS.captures(line)
            {
                self.passed += found[1].matches('.').count();
                self.failed += found[1].matches(['F', 'E']).count();
            } else if !self.repeating
                && let Some(found) = NODE_RESULT.captures(line)
            {
                if &found[1] == "✔" {
                    self.passed += 1;
                } else {
                    self.failed += 1;
                }
            }
            self.last_line = line.to_owned();
        }
    }

    /// A contagem, quando a saída permite, ou a última linha.
    pub fn text(&self) -> String {
        if self.passed + self.failed > 0 {
            format!("passaram {}, falharam {}", self.passed, self.failed)
        } else {
            self.last_line.clone()
        }
    }
}

#[cfg(test)]
#[test]
fn counts_tests_while_the_suite_runs() {
    for (command, output, expected) in [
        (
            "cargo test",
            "running 3 tests\ntest a::b ... ok\ntest c ... \u{1b}[31mFAILED\u{1b}[0m\ntest d ... ignored\n",
            "passaram 1, falharam 1",
        ),
        (
            "pytest -q",
            "..F.s [ 50%]\n.E    [100%]\n",
            "passaram 4, falharam 2",
        ),
        (
            "npm test",
            "✔ um (1.5ms)\n✖ dois (2ms)\n✖ failing tests:\n✖ dois (2ms)\n",
            "passaram 1, falharam 1",
        ),
        ("npm test", "...\r\ncompilando\r\n\r\n", "compilando"),
    ] {
        let command: Vec<String> = command.split(' ').map(str::to_owned).collect();
        let mut advance = Advance::new(&command);
        advance.read(output);
        assert_eq!(advance.text(), expected, "{command:?}");
    }
}

fn effective_suite(project: &Path, suite: &Suite) -> (Suite, Option<Value>) {
    let mut suite = suite.clone();
    let tool = suite.command[0].as_str();
    let package = (tool == "npm").then(|| package_json(&project.join(&suite.dir)));
    if tool == "cargo" && suite.command.get(1).is_some_and(|arg| arg == "test") {
        suite.command.push("--no-fail-fast".into());
    } else if package.as_ref().is_some_and(watches) {
        suite.command.extend(["--".into(), "--watch=false".into()]);
    }
    (suite, package)
}

pub(crate) fn matches_suite(project: &Path, suite: &Suite, run: &TestRun) -> bool {
    let (suite, _) = effective_suite(project, suite);
    run.command == suite.command.join(" ")
        && run.dir == suite.dir
        && run.discovery_source == suite.source
}

pub struct SuiteLimits {
    pub deadline: Instant,
    pub per_suite: Duration,
}

/// Roda as suítes em ordem e compara cada resultado com a execução de base.
pub fn run(
    project: &Path,
    suites: &[Suite],
    baseline: &[TestRun],
    limits: SuiteLimits,
    stop: &AtomicBool,
    token: &str,
    observe: &mut dyn FnMut(Progress<'_>) -> Result<()>,
) -> Result<Vec<TestRun>> {
    let mut runs = vec![];
    for suite in suites {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let (suite, package) = effective_suite(project, suite);
        observe(Progress::Started(&suite))?;
        let remaining = limits.deadline.saturating_duration_since(Instant::now());
        let limit = limits.per_suite.min(remaining);
        let mut advance = Advance::new(&suite.command);
        let mut run = run_suite(
            project,
            &suite,
            package.as_ref(),
            (limit, COMPARE_OUTPUT),
            stop,
            token,
            &mut |lines: &str| {
                advance.read(lines);
                let _ = observe(Progress::Advanced(&advance));
            },
        );
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if run.status == "timeout" {
            run.failure_kind = Some("not_finished");
            let reason = if remaining < limits.per_suite {
                " (prazo restante da tarefa)"
            } else {
                ""
            };
            run.append_note(&format!(
                "Suíte não concluída após {:.2} s. Limite aplicado de {:.2} s{reason}. Ajuste: agent_timeout_by_role.tester em policies.json.",
                run.duration_s,
                limit.as_secs_f64(),
            ));
        } else {
            classify(&mut run, baseline);
        }
        observe(Progress::Finished(&mut run))?;
        runs.push(run);
    }
    Ok(runs)
}

fn classify(run: &mut TestRun, baseline: &[TestRun]) {
    let Some(old) = baseline.iter().find(|old| {
        let old_command = old
            .command
            .strip_suffix(" --no-fail-fast")
            .unwrap_or(&old.command);
        let command = run
            .command
            .strip_suffix(" --no-fail-fast")
            .unwrap_or(&run.command);
        old_command == command && old.dir == run.dir && old.discovery_source == run.discovery_source
    }) else {
        return;
    };
    if !old.neighbor_writes.is_empty() {
        run.append_note(&format!(
            "A suíte de base rodou durante a escrita da(s) tarefa(s) vizinha(s): {}.",
            old.neighbor_writes.join(", "),
        ));
    }
    if run.status != "failed" || run.failure_kind != Some("introduced") || old.status == "passed" {
        return;
    }
    if old.status == "failed" {
        if let (Some(before), Some(after)) = (&old.failures, &run.failures) {
            let old_build_failed = before
                .iter()
                .any(|name| name.starts_with(failures::BUILD_PREFIX));
            run.new_failures = failures::difference(before, after);
            if !run.new_failures.is_empty() {
                if old_build_failed
                    && run
                        .new_failures
                        .iter()
                        .any(|name| !name.starts_with(failures::BUILD_PREFIX))
                {
                    run.append_note("A base não compilava; a compilação pode ter impedido a execução dos testes que agora falham.");
                }
                return;
            }
            if !old.failures_ambiguous
                && !run.failures_ambiguous
                && !old.unexplained_total
                && !run.unexplained_total
            {
                run.failure_kind = Some("preexisting");
                if old_build_failed {
                    run.append_note("A base já não compilava. Os diagnósticos observados não são novos, mas a compilação pode esconder falhas de etapas posteriores.");
                }
                return;
            }
        }
        if old.failures_ambiguous || run.failures_ambiguous {
            run.failure_kind = Some("not_compared");
            run.append_note("A saída da suíte não identifica todas as falhas de forma confiável.");
            return;
        }
        if old.exit_code == run.exit_code
            && run.output_digest.is_some()
            && run.output_digest == old.output_digest
        {
            run.failure_kind = Some("preexisting");
            run.append_note("Não foi possível identificar os testes individuais. A saída normalizada coincide com a execução de base.");
            return;
        }
    }
    run.failure_kind = Some("not_compared");
    run.append_note(if old.status == "timeout" {
        "Não foi possível comparar as falhas porque a suíte de base excedeu o prazo."
    } else {
        "Não foi possível comparar as falhas com a execução de base. Não há uma lista confiável de testes nem saídas equivalentes."
    });
}

#[cfg(test)]
#[test]
fn identical_pytest_collection_errors_are_preexisting() {
    let stdout = "E   ModuleNotFoundError: No module named 'missing_pytest_fixture_module'\n=========================== short test summary info ===========================\nERROR test_collect.py\n!!!!!!!!!!!!!!!!!!! Interrupted: 1 error during collection !!!!!!!!!!!!!!!!!!!!\n1 error in 0.23s\n";
    let args = ["pytest".to_owned()];
    let (failures, failures_ambiguous, unexplained_total) =
        failures::parse_for_comparison(&args, stdout, "");
    let mut run = TestRun {
        command: "pytest".into(),
        exit_code: Some(2),
        duration_s: 0.23,
        stdout: stdout.into(),
        stderr: String::new(),
        failure_excerpt: String::new(),
        status: "failed",
        discovery_source: "pyproject.toml".into(),
        dir: String::new(),
        failure_kind: Some("introduced"),
        failures,
        failures_ambiguous,
        unexplained_total,
        new_failures: Vec::new(),
        output_digest: Some(failures::digest(stdout, "")),
        note: String::new(),
        neighbor_writes: Vec::new(),
    };
    let baseline = run.clone();
    classify(&mut run, &[baseline]);
    assert!(run.failures.is_none());
    assert_eq!(run.failure_kind, Some("preexisting"));
    assert!(!run.is_blocking());
}

#[cfg(test)]
#[test]
fn npm_non_test_errors_are_compared_by_output_and_exit_code() {
    let reports = [
        (
            "Jest",
            "PASS sample.test.js (12 ms)\nTest Suites: 1 passed, 1 total\nTests:       1 passed, 1 total\nTime:        0.25 s, estimated 1 s\n",
            "PASS sample.test.js\nTest Suites: 1 passed, 1 total\nTests:       1 passed, 1 total\nTime:        0.33 s\n",
        ),
        (
            "Vitest",
            " ✓ sample.test.js (1 test) 12ms\n Test Files  1 passed (1)\n      Tests  1 passed (1)\n",
            " ✓ sample.test.js (1 test) 24ms\n Test Files  1 passed (1)\n      Tests  1 passed (1)\n",
        ),
        (
            "node TAP",
            "TAP version 13\n# Subtest: sample\nok 1 - sample\n  ---\n  duration_ms: 12.4\n  ...\n1..1\n# pass 1\n# fail 0\n# duration_ms 45.12\n",
            "TAP version 13\n# Subtest: sample\nok 1 - sample\n  ---\n  duration_ms: 17.8\n  ...\n1..1\n# pass 1\n# fail 0\n# duration_ms 57.34\n",
        ),
        (
            "node spec",
            "✔ sample (12.4ms)\nℹ pass 1\nℹ fail 0\nℹ duration_ms 45.12\n",
            "✔ sample (17.8ms)\nℹ pass 1\nℹ fail 0\nℹ duration_ms 57.34\n",
        ),
    ];
    let run = |stdout: &str, stderr: &str, exit_code| {
        let args = ["npm".to_owned(), "test".to_owned()];
        let (failures, failures_ambiguous, unexplained_total) =
            failures::parse_for_comparison(&args, stdout, stderr);
        TestRun {
            command: args.join(" "),
            exit_code: Some(exit_code),
            duration_s: 0.0,
            stdout: stdout.into(),
            stderr: stderr.into(),
            failure_excerpt: String::new(),
            status: "failed",
            discovery_source: "package.json".into(),
            dir: String::new(),
            failure_kind: Some("introduced"),
            failures,
            failures_ambiguous,
            unexplained_total,
            new_failures: Vec::new(),
            output_digest: Some(failures::digest(stdout, stderr)),
            note: String::new(),
            neighbor_writes: Vec::new(),
        }
    };
    let lint_output = "✔ sample (12.4ms)\nℹ pass 1\nℹ fail 0\nℹ duration_ms 45.12\n\n✖ 1 problem (1 error, 0 warnings)\n";
    let mut current = run(lint_output, "", 1);
    let baseline = [current.clone()];
    classify(&mut current, &baseline);
    assert_eq!(
        current.failure_kind,
        Some("preexisting"),
        "node spec + ESLint"
    );

    let unknown = "Found 2 errors\n";
    for (before, after, code, expected) in [
        (unknown, unknown, 1, "preexisting"),
        (unknown, "Found 3 errors\n", 1, "not_compared"),
        (unknown, unknown, 2, "not_compared"),
    ] {
        let mut current = run(after, "", code);
        classify(&mut current, &[run(before, "", 1)]);
        assert_eq!(
            current.failure_kind,
            Some(expected),
            "{before:?} -> {after:?}, exit {code}"
        );
    }

    let inconsistent = "a.ts(3,1): error TS2304: missing name\nFound 2 errors\n";
    let mut current = run(inconsistent, "", 1);
    classify(&mut current, &[run(inconsistent, "", 1)]);
    assert_eq!(current.failure_kind, Some("not_compared"));

    let failed_test = "FAIL sample.test.js\n  ● sample\nTest Suites: 1 failed, 1 total\nTests: 1 failed, 1 total\n";
    let mut current = run(failed_test, "Found 2 errors\n", 1);
    classify(&mut current, &[run(failed_test, "Found 2 errors\n", 1)]);
    assert_eq!(current.failure_kind, Some("preexisting"));
    assert!(!current.is_blocking());

    let mut current = run(failed_test, "Found 2 errors\n", 2);
    classify(&mut current, &[run(failed_test, "Found 2 errors\n", 1)]);
    assert_eq!(current.failure_kind, Some("not_compared"));

    let mut current = run(failed_test, "Found 5 errors\n", 1);
    classify(&mut current, &[run(failed_test, "Found 1 error\n", 1)]);
    assert_eq!(current.failure_kind, Some("not_compared"));

    let with_new_test = "FAIL sample.test.js\n  ● sample\n  ● outro\nTest Suites: 1 failed, 1 total\nTests: 2 failed, 2 total\n";
    let mut current = run(with_new_test, "Found 2 errors\n", 1);
    classify(&mut current, &[run(failed_test, "Found 2 errors\n", 1)]);
    assert_eq!(current.failure_kind, Some("introduced"));
    assert_eq!(current.new_failures, ["sample.test.js :: outro"]);

    for (tool, before, after) in reports {
        let baseline = [run(before, "coverage: 72%", 1)];
        for (output, error, code, expected) in [
            (before, "coverage: 72%", 1, "preexisting"),
            (after, "coverage: 72%", 1, "preexisting"),
            (after, "coverage: 67%", 1, "not_compared"),
            (after, "coverage: 72%", 2, "not_compared"),
        ] {
            let mut current = run(output, error, code);
            classify(&mut current, &baseline);
            assert_eq!(current.failure_kind, Some(expected), "{tool}");
            assert!(!current.failures_ambiguous, "{tool}");
            assert!(current.failures.is_none(), "{tool}");
        }
    }
}

#[test]
fn dotnet_tests_revealed_after_a_build_failure_are_new() {
    let build = "P.cs(3,1): error CS1002: ; expected\n1 Error(s)\n";
    let test = "  Com falha Amostra.Teste [5 ms]\nCom falha! – Com falha: 1\n";
    let make_run = |output: &str| {
        let args = ["dotnet".to_owned(), "test".to_owned()];
        let (failures, failures_ambiguous, unexplained_total) =
            failures::parse_for_comparison(&args, output, "");
        TestRun {
            command: args.join(" "),
            exit_code: Some(1),
            duration_s: 0.0,
            stdout: output.into(),
            stderr: String::new(),
            failure_excerpt: String::new(),
            status: "failed",
            discovery_source: "dotnet".into(),
            dir: String::new(),
            failure_kind: Some("introduced"),
            failures,
            failures_ambiguous,
            unexplained_total,
            new_failures: Vec::new(),
            output_digest: Some(failures::digest(output, "")),
            note: String::new(),
            neighbor_writes: Vec::new(),
        }
    };
    let mut revealed = make_run(test);
    classify(&mut revealed, &[make_run(build)]);
    assert_eq!(revealed.failure_kind, Some("introduced"));
    assert_eq!(revealed.new_failures, ["Amostra.Teste"]);
    assert!(revealed.note.contains("A base não compilava"));
    assert!(revealed.is_blocking());

    let mixed = format!("{build}{test}");
    let mut unchanged = make_run(&mixed);
    classify(&mut unchanged, &[make_run(&mixed)]);
    assert_eq!(unchanged.failure_kind, Some("preexisting"));
    assert!(!unchanged.is_blocking());

    for summary in [
        "2 Error(s)",
        "Build failed with 2 error(s) in 2.3s",
        "Build failed with 2 error(s) in 2,3s",
        "Build failed with 2 error(s) and 1 warning(s) in 2.3s",
        "Build failed with 2 error(s) and 1 warning(s) in 2,3s",
    ] {
        let bad_total = build.replace("1 Error(s)", summary);
        let mut inconsistent = make_run(&bad_total);
        classify(&mut inconsistent, &[make_run(&bad_total)]);
        assert_eq!(inconsistent.failure_kind, Some("not_compared"), "{summary}");
        assert!(inconsistent.is_blocking(), "{summary}");
    }
}

#[test]
fn compilation_comparison_rejects_unexplained_failures_and_inconsistent_totals() {
    let make_run = |command: &str, stdout: &str, stderr: &str| {
        let args: Vec<_> = command.split_whitespace().map(str::to_owned).collect();
        let (failures, failures_ambiguous, unexplained_total) =
            failures::parse_for_comparison(&args, stdout, stderr);
        TestRun {
            command: command.into(),
            exit_code: Some(1),
            duration_s: 0.0,
            stdout: stdout.into(),
            stderr: stderr.into(),
            failure_excerpt: String::new(),
            status: "failed",
            discovery_source: "fixture".into(),
            dir: String::new(),
            failure_kind: Some("introduced"),
            failures,
            failures_ambiguous,
            unexplained_total,
            new_failures: Vec::new(),
            output_digest: Some(failures::digest(stdout, stderr)),
            note: String::new(),
            neighbor_writes: Vec::new(),
        }
    };
    let net_build = "A.cs(3,1): error CS1002: ; expected [A.csproj]\n1 Error(s)\n";
    let ts_build =
        "a.ts(3,1): error TS2304: missing name\nb.ts(4,1): error TS1005: missing semicolon\n";
    let cases = [
        (
            "dotnet test",
            net_build.to_owned(),
            "The active test run was aborted. Reason: Test host process crashed",
            "not_compared",
            None,
        ),
        (
            "dotnet test",
            net_build.to_owned(),
            "Unhandled exception. System.InvalidOperationException: runner failed",
            "not_compared",
            None,
        ),
        (
            "npm run build",
            ts_build.replace("\nb.ts", "\n./src/styles.scss - Error: Module build failed (from sass-loader): Invalid CSS\nb.ts"),
            "",
            "introduced",
            Some("compilação :: ./src/styles.scss ::  :: Module build failed (from sass-loader): Invalid CSS"),
        ),
        (
            "npx ng build",
            ts_build.replace("\nb.ts", "\n./src/main.ts:5:0-40 - Error: Module not found: missing module\nb.ts"),
            "",
            "introduced",
            Some("compilação :: ./src/main.ts ::  :: Module not found: missing module"),
        ),
        (
            "npx tsc",
            format!("{ts_build}Found 1 error in a.ts:3\n"),
            "",
            "not_compared",
            None,
        ),
        (
            "npx tsc",
            "a.ts(3,1): error TS2304: missing name\nFound 2 errors in the same file, starting at: a.ts:3\n".into(),
            "",
            "not_compared",
            None,
        ),
    ];
    for (command, stdout, stderr, kind, new_failure) in cases {
        let baseline = if command.starts_with("dotnet") {
            net_build
        } else {
            ts_build
        };
        let mut current = make_run(command, &stdout, stderr);
        classify(&mut current, &[make_run(command, baseline, "")]);
        assert_eq!(
            current.failure_kind,
            Some(kind),
            "{command}: {stdout}{stderr}"
        );
        assert!(current.is_blocking(), "{command}: {stdout}{stderr}");
        assert_eq!(
            current.new_failures,
            new_failure.into_iter().collect::<Vec<_>>()
        );
    }
}

#[test]
fn oversized_suite_output_keeps_failure_context_without_comparing() {
    let project = tempfile::tempdir().unwrap();
    let marker_file = tempfile::NamedTempFile::new().unwrap();
    let marker = marker_file.path().file_name().unwrap().to_str().unwrap();
    let script = format!(
        "process.stdout.write('FAIL: primeira ponta\\n' + 'x'.repeat(990) + '{marker}' + 'y'.repeat(7168) + '\\nFAIL: segunda ponta\\n'); process.exitCode = 1;"
    );
    let suite = Suite {
        command: vec!["node".into(), "-e".into(), script],
        source: "regressão".into(),
        dir: String::new(),
    };
    let stop = AtomicBool::new(false);
    let mut run = run_suite(
        project.path(),
        &suite,
        None,
        (Duration::from_secs(30), 2048),
        &stop,
        marker,
        &mut |_| {},
    );
    assert_eq!(run.exit_code, Some(1));
    for expected in [
        "FAIL: primeira ponta",
        "FAIL: segunda ponta",
        "saída cortada",
    ] {
        assert!(
            run.failure_excerpt.contains(expected),
            "{expected}: {}",
            run.failure_excerpt
        );
    }
    assert!(
        run.stdout
            .contains(&format!("{} bytes omitidos", 990 + marker.len() + 7168 + 1))
    );
    assert!(!run.failure_excerpt.contains("xxxxxxxx"));
    assert!(!run.failure_excerpt.contains("yyyyyyyy"));
    assert!(run.failures.is_none());
    assert!(run.output_digest.is_none());
    let baseline = [run.clone()];
    classify(&mut run, &baseline);
    assert_eq!(run.failure_kind, Some("not_compared"));
    assert!(run.note.contains("Saída cortada pelo limite de captura"));
}

fn run_suite(
    project: &Path,
    suite: &Suite,
    package: Option<&Value>,
    (limit, cap): (Duration, u64),
    stop: &AtomicBool,
    token: &str,
    watch: &mut process::Watch<'_>,
) -> TestRun {
    let dir = project.join(&suite.dir);
    let tool = &suite.command[0];
    // Falta de ferramenta ou de dependência é ambiente, não mérito (bug-050, bug-063).
    let Some(program) = which(tool) else {
        let reason = format!("{tool} não está no PATH; teste não executado");
        return TestRun::skipped(suite, "tool_missing", reason);
    };
    // Um package.json sem dependências nunca terá node_modules, e roda assim mesmo.
    let needs_install = |p: &Value| {
        ["dependencies", "devDependencies"]
            .iter()
            .any(|key| p[*key].as_object().is_some_and(|d| !d.is_empty()))
    };
    if package.is_some_and(needs_install) && !dir.join("node_modules").is_dir() {
        let reason = "node_modules ausente; rode `npm install`. Teste não executado".into();
        return TestRun::skipped(suite, "deps_missing", reason);
    }
    let args = &suite.command;
    let mut command = Command::new(program);
    if tool == "dotnet" {
        command.env("DOTNET_CLI_UI_LANGUAGE", "en");
    }
    command
        .args(&args[1..])
        .current_dir(&dir)
        .env("PYTHONPATH", &dir);
    ai_host::hide_credentials(&mut command);
    let started = Instant::now();
    let result = if limit.is_zero() {
        Ok(process::Output {
            code: None,
            timed_out: true,
            stdout: vec![],
            stderr: vec![],
            stdout_cut: None,
            stderr_cut: None,
        })
    } else {
        process::run_bounded(
            &mut command,
            limit.saturating_sub(started.elapsed()),
            cap,
            stop,
            watch,
        )
    };
    let mut run = TestRun {
        command: args.join(" "),
        exit_code: None,
        duration_s: started.elapsed().as_secs_f64(),
        stdout: String::new(),
        stderr: String::new(),
        failure_excerpt: String::new(),
        status: "failed",
        discovery_source: suite.source.clone(),
        dir: suite.dir.clone(),
        failure_kind: Some("introduced"),
        failures: None,
        failures_ambiguous: false,
        unexplained_total: false,
        new_failures: Vec::new(),
        output_digest: None,
        note: String::new(),
        neighbor_writes: Vec::new(),
    };
    match result {
        Err(error) => {
            run.stderr = error.to_string();
            run.failure_kind = Some("environment");
        }
        Ok(output) => {
            run.exit_code = output.code;
            let hide =
                |bytes: &[u8]| redact::multiline(&String::from_utf8_lossy(bytes), Some(token));
            let capture = |bytes: &[u8], cut: Option<process::Cut>| {
                if let Some(cut) = cut {
                    let (head, tail) = bytes.split_at(cut.at);
                    format!(
                        "{}[… saída cortada: {} bytes omitidos …]\n{}",
                        hide(head),
                        cut.omitted,
                        hide(tail)
                    )
                } else {
                    hide(bytes)
                }
            };
            let stdout = capture(&output.stdout, output.stdout_cut);
            let stderr = capture(&output.stderr, output.stderr_cut);
            let cut = output.stdout_cut.is_some() || output.stderr_cut.is_some();
            if cut {
                run.append_note(CAPTURE_CUT_NOTE);
                for (label, cut) in [("stdout", output.stdout_cut), ("stderr", output.stderr_cut)] {
                    if let Some(cut) = cut {
                        run.append_note(&format!("{label}: {} bytes omitidos.", cut.omitted));
                    }
                }
            }
            let tail = |text: &str| {
                let start = text.ceil_char_boundary(text.len().saturating_sub(KEEP_OUTPUT));
                text[start..].to_owned()
            };
            run.stdout = tail(&stdout);
            run.stderr = tail(&stderr);
            if output.success() {
                run.status = "passed";
                run.failure_kind = None;
            } else if output.timed_out {
                run.status = "timeout";
            } else if output.code == Some(5) && args.iter().any(|a| a == "pytest") {
                // O pytest sai com 5 quando não há teste algum para rodar (bug-100).
                run.status = "skipped";
                run.failure_kind = Some("no_tests_collected");
            } else if !cut
                && let (Ok(stdout), Ok(stderr)) = (
                    std::str::from_utf8(&output.stdout),
                    std::str::from_utf8(&output.stderr),
                )
            {
                let stdout = failures::clean(stdout);
                let stderr = failures::clean(stderr);
                (run.failures, run.failures_ambiguous, run.unexplained_total) =
                    failures::parse_for_comparison(args, &stdout, &stderr);
                if let Some(names) = &mut run.failures {
                    for name in names {
                        *name = redact::multiline(name, Some(token));
                    }
                }
                run.output_digest = Some(failures::digest(&stdout, &stderr));
            }
            if matches!(run.status, "failed" | "timeout") {
                run.failure_excerpt = failures::excerpt(&stdout, &stderr, KEEP_OUTPUT);
            }
        }
    }
    run
}

/// `ng test` sem `--watch=false` nunca termina.
fn watches(package: &Value) -> bool {
    package["scripts"]["test"]
        .as_str()
        .is_some_and(|script| script.contains("ng test") && !script.contains("--watch"))
}

fn package_json(dir: &Path) -> Value {
    fs::read(dir.join("package.json"))
        .ok()
        .and_then(|text| {
            let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&text);
            serde_json::from_slice(text).ok()
        })
        .unwrap_or_default()
}
