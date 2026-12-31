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
    #[serde(default)]
    pub new_failures: Vec<String>,
    #[serde(default)]
    pub output_digest: Option<String>,
    #[serde(default)]
    pub note: String,
}

impl TestRun {
    /// Falha que conta contra a tarefa. Suíte já quebrada e ferramenta ausente não contam.
    pub fn is_blocking(&self) -> bool {
        self.status == "timeout"
            || (!matches!(self.status, "passed" | "skipped")
                && self.failure_kind != Some("preexisting"))
    }

    fn append_note(&mut self, note: &str) {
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
            new_failures: Vec::new(),
            output_digest: None,
            note: String::new(),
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

#[derive(Clone, Copy)]
pub enum Progress<'a> {
    Started(&'a Suite),
    /// No máximo uma vez por segundo e por saída. O erro devolvido aqui é ignorado.
    Advanced(&'a Advance),
    Finished(&'a TestRun),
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
        observe(Progress::Finished(&run))?;
        runs.push(run);
    }
    Ok(runs)
}

fn classify(run: &mut TestRun, baseline: &[TestRun]) {
    if run.status != "failed" || run.failure_kind != Some("introduced") {
        return;
    }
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
    if old.status == "passed" {
        return;
    }
    if old.status == "failed" {
        if let (Some(before), Some(after)) = (&old.failures, &run.failures) {
            run.new_failures = failures::difference(before, after);
            if !run.new_failures.is_empty() {
                return;
            }
            if !old.failures_ambiguous && !run.failures_ambiguous {
                run.failure_kind = Some("preexisting");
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
            run.note = "Não foi possível identificar os testes individuais. A saída normalizada coincide com a execução de base.".into();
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
    let (failures, failures_ambiguous) = failures::parse(&args, stdout, "");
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
        new_failures: Vec::new(),
        output_digest: Some(failures::digest(stdout, "")),
        note: String::new(),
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
        let (failures, failures_ambiguous) = failures::parse(&args, stdout, stderr);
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
            new_failures: Vec::new(),
            output_digest: Some(failures::digest(stdout, stderr)),
            note: String::new(),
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
        new_failures: Vec::new(),
        output_digest: None,
        note: String::new(),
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
            let capture = |bytes: &[u8], cut: Option<usize>| {
                if let Some(at) = cut {
                    let (head, tail) = bytes.split_at(at);
                    format!("{}[… saída cortada …]\n{}", hide(head), hide(tail))
                } else {
                    hide(bytes)
                }
            };
            let stdout = capture(&output.stdout, output.stdout_cut);
            let stderr = capture(&output.stderr, output.stderr_cut);
            let cut = output.stdout_cut.is_some() || output.stderr_cut.is_some();
            if cut {
                run.append_note(CAPTURE_CUT_NOTE);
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
                (run.failures, run.failures_ambiguous) = failures::parse(args, &stdout, &stderr);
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
