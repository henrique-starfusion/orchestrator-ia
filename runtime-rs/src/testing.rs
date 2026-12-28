//! Suítes do projeto, descobertas pelos arquivos de cada tecnologia
//! (`testing/discovery.py`). Quem decide se passou é o código de saída, não o modelo.

use crate::{Result, ai_host, process};
use serde::Serialize;
use serde_json::Value;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const SUITE_TIMEOUT: Duration = Duration::from_secs(600);
const KEEP_OUTPUT: u64 = 8000;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Suite {
    pub command: Vec<String>,
    pub source: String,
    /// Pasta em que roda, relativa ao projeto; vazia na raiz.
    pub dir: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct TestRun {
    pub command: String,
    pub exit_code: Option<i32>,
    pub duration_s: f64,
    pub stdout: String,
    pub stderr: String,
    /// `passed`, `failed`, `timeout` ou `skipped`.
    pub status: &'static str,
    pub discovery_source: String,
    /// `introduced` é falha desta tarefa; `preexisting` já falhava antes dela.
    pub failure_kind: Option<&'static str>,
}

impl TestRun {
    /// Falha que conta contra a tarefa. Suíte já quebrada e ferramenta ausente não contam.
    pub fn is_blocking(&self) -> bool {
        !matches!(self.status, "passed" | "skipped") && self.failure_kind != Some("preexisting")
    }

    fn skipped(suite: &Suite, kind: &'static str, reason: String) -> Self {
        Self {
            command: suite.command.join(" "),
            exit_code: None,
            duration_s: 0.0,
            stdout: String::new(),
            stderr: reason,
            status: "skipped",
            discovery_source: suite.source.clone(),
            failure_kind: Some(kind),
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

/// Suítes da raiz e dos repositórios filhos que a tarefa tocou. Sem nenhuma,
/// procura nas subpastas.
pub fn discover<'a>(project: &Path, changed: impl IntoIterator<Item = &'a String>) -> Vec<Suite> {
    let mut nested: Vec<&str> = changed
        .into_iter()
        .filter_map(|f| f.split_once('/').map(|(first, _)| first))
        .filter(|first| *first != ".." && project.join(first).join(".git").exists())
        .collect();
    nested.sort_unstable();
    nested.dedup();
    let mut suites = discover_in(project, "");
    suites.extend(nested.iter().flat_map(|dir| discover_in(project, dir)));
    if suites.is_empty() {
        let dirs = stack_dirs(project);
        suites.extend(dirs.iter().flat_map(|dir| discover_in(project, dir)));
    }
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

/// Roda as suítes em ordem. `finished` recebe cada resultado e pode interromper.
/// `baseline` é o resultado de antes de a tarefa tocar o projeto.
pub fn run(
    project: &Path,
    suites: &[Suite],
    baseline: &[TestRun],
    left: Duration,
    finished: &mut dyn FnMut(&TestRun) -> Result<()>,
) -> Result<Vec<TestRun>> {
    let deadline = Instant::now() + left;
    let mut runs = vec![];
    for suite in suites {
        let limit = SUITE_TIMEOUT.min(deadline.saturating_duration_since(Instant::now()));
        let mut run = run_suite(project, suite, limit);
        let known = |old: &TestRun| {
            old.command == run.command
                && old.discovery_source == run.discovery_source
                && old.exit_code == run.exit_code
                && old.is_blocking()
        };
        if run.is_blocking() && baseline.iter().any(known) {
            run.failure_kind = Some("preexisting");
        }
        finished(&run)?;
        runs.push(run);
    }
    Ok(runs)
}

fn run_suite(project: &Path, suite: &Suite, limit: Duration) -> TestRun {
    let dir = project.join(&suite.dir);
    let tool = &suite.command[0];
    // Falta de ferramenta ou de dependência é ambiente, não mérito (bug-050, bug-063).
    let Some(program) = which(tool) else {
        let reason = format!("{tool} não está no PATH; teste não executado");
        return TestRun::skipped(suite, "tool_missing", reason);
    };
    if tool == "npm" && !dir.join("node_modules").is_dir() {
        let reason = "node_modules ausente; rode `npm install`. Teste não executado".into();
        return TestRun::skipped(suite, "deps_missing", reason);
    }
    let mut args = suite.command.clone();
    if tool == "npm" && watches(&dir) {
        args.extend(["--".into(), "--watch=false".into()]);
    }
    let mut command = Command::new(program);
    command
        .args(&args[1..])
        .current_dir(&dir)
        .env("PYTHONPATH", &dir);
    ai_host::hide_credentials(&mut command);
    let started = Instant::now();
    let result = process::run(&mut command, limit, Some(KEEP_OUTPUT));
    let mut run = TestRun {
        command: args.join(" "),
        exit_code: None,
        duration_s: started.elapsed().as_secs_f64(),
        stdout: String::new(),
        stderr: String::new(),
        status: "failed",
        discovery_source: suite.source.clone(),
        failure_kind: Some("introduced"),
    };
    match result {
        Err(error) => {
            run.stderr = error.to_string();
            run.failure_kind = Some("environment");
        }
        Ok(output) => {
            run.exit_code = output.code;
            run.stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            run.stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            if output.success() {
                run.status = "passed";
                run.failure_kind = None;
            } else if output.timed_out {
                run.status = "timeout";
            } else if output.code == Some(5) && args.iter().any(|a| a == "pytest") {
                // O pytest sai com 5 quando não há teste algum para rodar (bug-100).
                run.status = "skipped";
                run.failure_kind = Some("no_tests_collected");
            }
        }
    }
    run
}

/// `ng test` sem `--watch=false` nunca termina.
fn watches(dir: &Path) -> bool {
    fs::read(dir.join("package.json"))
        .ok()
        .and_then(|text| serde_json::from_slice::<Value>(&text).ok())
        .and_then(|package| package["scripts"]["test"].as_str().map(str::to_owned))
        .is_some_and(|script| script.contains("ng test") && !script.contains("--watch"))
}
