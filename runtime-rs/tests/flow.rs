//! O fluxo inteiro contra um ai-host de mentira: planejar, desenvolver, testar, validar e corrigir.

mod common;

use common::{Reply, Server, calls, text};
use orchestrator_runtime::{
    Error, Result,
    ai_host::AiHost,
    checkpoint::{self, Checkpoint},
    flow::{Flow, Models, Summary},
    models::TaskRecord,
    policies::Policies,
    repository::{Repository, TransitionNote},
    state::TaskState,
    workspace::database_path,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command, time::Duration};
use tempfile::TempDir;

fn project() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join(".orchestrator/data")).unwrap();
    fs::write(dir.path().join("README.md"), "# Projeto\n").unwrap();
    dir
}

#[test]
fn project_guidance_reaches_each_model_without_sending_file_bodies() {
    let dir = project();
    let path = dir.path();
    for (file, contents) in [
        (
            ".cursor/rules/team.mdc",
            "---\ndescription: Convenção obrigatória\nalwaysApply: true\n---\nCORPO_DA_REGRA",
        ),
        (
            ".cursor/rules/interfaces.md",
            "---\ndescription: Padrões de interface\nglobs: [\"**/*.ts\"]\n---\nCORPO_DA_INTERFACE",
        ),
        (
            ".cursor/rules/texto.mdc",
            "---\ndescription: Formato cromático\nglobs: '**/*.txt'\n---\nCORPO_DA_REGRA",
        ),
        (
            ".cursor/rules/planta.mdc",
            "---\ndescription: Traçado espacial\nglobs: 'mapa.svg'\n---\nCORPO_DA_REGRA",
        ),
        (
            ".cursor/rules/ausente.mdc",
            "---\ndescription: Formato tabular\nglobs: '**/*.csv'\n---\nCORPO_DA_REGRA",
        ),
        (
            ".cursor/rules/excecao.mdc",
            "---\ndescription: Formato alternativo\nglobs: ['**/*.txt', '!cores.txt']\n---\nCORPO_DA_REGRA",
        ),
        (
            ".orchestrator/skills/gravacao/SKILL.md",
            "---\nname: gravacao\ndescription: Como gravar com segurança\n---\nCORPO_DA_SKILL",
        ),
        (
            ".claude/agents/areas.md",
            "---\ndescription: Escopo da equipe\n---\nCORPO_DO_AGENTE",
        ),
    ] {
        let file = path.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, contents).unwrap();
    }
    let request = task(
        path,
        "Implemente uma rotina para gravar o valor em cores.txt.",
    );
    let id = request.id.clone();
    let (result, bodies) = start(
        path,
        request,
        models(),
        vec![
            text("Criar `mapa.svg`"),
            write("src/value.ts", "export const value = 1;"),
            done(),
            verdict(false, &["src/value.ts:1: ajuste o valor"]),
            write("src/value.ts", "export const value = 2;"),
            done(),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    assert_eq!(result.unwrap().task.status, TaskState::Completed);
    assert_eq!(bodies.len(), 7);
    for (index, body) in bodies.iter().enumerate() {
        let validator = matches!(index, 3 | 6);
        let instructions = body["instructions"].as_str().unwrap();
        assert!(
            instructions.contains(".cursor/rules/team.mdc"),
            "{instructions}"
        );
        assert!(instructions.contains("Convenção obrigatória"));
        assert!(!instructions.contains("CORPO_DA_"));
        assert!(!instructions.contains("CORPO_DO_"));
        for (rule, description, globs, selected) in [
            ("texto.mdc", "Formato cromático", "**/*.txt", true),
            ("planta.mdc", "Traçado espacial", "mapa.svg", index > 0),
            (
                "interfaces.md",
                "Padrões de interface",
                "**/*.ts",
                index >= 3,
            ),
            ("ausente.mdc", "Formato tabular", "**/*.csv", false),
            (
                "excecao.mdc",
                "Formato alternativo",
                "**/*.txt, !cores.txt",
                false,
            ),
        ] {
            let shown = if selected {
                format!("- .cursor/rules/{rule} — {description}")
            } else {
                assert!(
                    !instructions.contains(description),
                    "turno {index}: {instructions}"
                );
                format!("- .cursor/rules/{rule} ({globs})")
            };
            assert!(
                instructions.lines().any(|line| line == shown),
                "turno {index}: falta {shown}\n{instructions}"
            );
        }
        assert!(instructions.contains("leia antes de criar ou alterar"));
        for text in [
            ".orchestrator/skills/gravacao/SKILL.md",
            "Como gravar com segurança",
            ".claude/agents/areas.md",
            "Escopo da equipe",
        ] {
            assert_eq!(
                instructions.contains(text),
                !validator,
                "{text}: {instructions}"
            );
        }
    }
    let repo = Repository::open(&database_path(path)).unwrap();
    let events = repo.list_events(&id).unwrap();
    let choices: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "routing_decided" && e.data["selected_rules"].is_array())
        .collect();
    assert!(choices.len() >= 2);
    assert!(
        choices.last().unwrap().data["selected_rules"]
            .as_array()
            .unwrap()
            .contains(&json!(".cursor/rules/interfaces.md"))
    );
}

#[test]
fn project_guidance_selects_paths_with_punctuation_and_bold_markup() {
    for citation in [
        "cores.txt?",
        "cores.txt!",
        "**cores.txt**",
        "**cores.txt**?",
        "“cores.txt”",
        "‘cores.txt’",
        "*cores.txt*",
        "_cores.txt_",
        "*veja cores.txt*",
        "**veja cores.txt**",
        "_veja cores.txt_",
        "*veja cores.txt*, e ajuste",
        "**veja cores.txt**; e ajuste",
        "(*veja cores.txt*)",
        "(**veja cores.txt**)",
        "cores.txt:10-20",
        "**cores.txt:10-20**",
        "*cores.txt*:10-20",
    ] {
        let dir = project();
        let path = dir.path();
        let rules = path.join(".cursor/rules");
        fs::create_dir_all(&rules).unwrap();
        fs::write(
            rules.join("texto.mdc"),
            "---\ndescription: Formato cromático\nglobs: '**/*.txt'\n---\n",
        )
        .unwrap();
        let (result, bodies) = start(
            path,
            task(path, &format!("Implemente a lista em {citation}")),
            models(),
            vec![
                text("Preparar a lista"),
                write("cores.txt", "azul"),
                done(),
                verdict(true, &[]),
            ],
            &mut |_| {},
        );
        assert_eq!(result.unwrap().task.status, TaskState::Completed);
        assert_eq!(bodies.len(), 4);
        for (turn, body) in bodies.iter().enumerate() {
            let instructions = body["instructions"].as_str().unwrap();
            assert!(
                instructions
                    .lines()
                    .any(|line| line == "- .cursor/rules/texto.mdc — Formato cromático"),
                "{citation}, turno {turn}: {instructions}"
            );
        }
    }
}

#[test]
fn project_guidance_honors_exclusions_and_ignores_generic_verbs() {
    let dir = project();
    let path = dir.path();
    let rules = path.join(".cursor/rules");
    fs::create_dir_all(&rules).unwrap();
    for (name, fields) in [
        (
            "excluded",
            "description: Padrão alternativo\nglobs: ['src/g*.py', 'src/sample.py', '!src/gerado.py']",
        ),
        (
            "language",
            "description: Padrão estrutural\nglobs: '**/sample.py'",
        ),
        ("neutral", "description: Implemente cabeçalhos"),
        ("specific", "description: Ordenação estável"),
    ] {
        fs::write(
            rules.join(format!("{name}.mdc")),
            format!("---\n{fields}\n---\n"),
        )
        .unwrap();
    }
    let (summary, bodies) = start(
        path,
        task(path, "Implemente ordenação em src/gerado.py usando Python."),
        models(),
        vec![
            text("plano"),
            write("src/gerado.py", "valor = 1\n"),
            done(),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    assert_eq!(summary.unwrap().task.status, TaskState::Completed);
    let instructions = bodies[0]["instructions"].as_str().unwrap();
    let (selected, by_file) = instructions.split_once("\nRegras por arquivo:").unwrap();
    assert!(
        selected.contains("language.mdc — Padrão estrutural"),
        "{instructions}"
    );
    assert!(
        selected.contains("specific.mdc — Ordenação estável"),
        "{instructions}"
    );
    assert!(
        by_file.contains("excluded.mdc (src/g*.py, src/sample.py, !src/gerado.py)"),
        "{instructions}"
    );
    assert!(
        !instructions.contains("Padrão alternativo"),
        "{instructions}"
    );
    assert!(!instructions.contains("neutral.mdc"), "{instructions}");
}

#[test]
fn project_guidance_caps_file_rules_in_bytes_and_counts_omissions() {
    let dir = project();
    let path = dir.path();
    for folder in [".cursor/rules", ".claude/rules"] {
        fs::create_dir_all(path.join(folder)).unwrap();
        for index in 0..30 {
            let name = if folder == ".claude/rules" {
                "claude"
            } else {
                "cursor"
            };
            let glob = format!("{}/{name}{index:02}.svg", "ç".repeat(180));
            fs::write(
                path.join(format!("{folder}/{name}{index:02}.mdc")),
                format!("---\nglobs: '{glob}'\n---\n"),
            )
            .unwrap();
        }
    }
    fs::write(
        path.join(".cursor/rules/always.mdc"),
        "---\nalwaysApply: true\n---\n",
    )
    .unwrap();
    let (summary, bodies) = start(
        path,
        task(path, "Grave o valor em valor.txt"),
        models(),
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    assert_eq!(summary.unwrap().task.status, TaskState::Completed);
    let instructions = bodies[0]["instructions"].as_str().unwrap();
    let block = &instructions[instructions.find("\n\nRegras do projeto:").unwrap()..];
    assert!(block.len() <= 6144, "{} bytes", block.len());
    assert!(
        block.contains(".cursor/rules/always.mdc [sempre]"),
        "{block}"
    );
    let mut omitted = Vec::new();
    let mut total = 0;
    for folder in [".claude/rules", ".cursor/rules"] {
        let prefix = format!("- {folder}/");
        let listed = block
            .lines()
            .filter(|line| line.starts_with(&prefix) && line.ends_with(".svg)"))
            .count();
        total += listed;
        if listed < 30 {
            omitted.push(format!("{folder} ({})", 30 - listed));
        }
    }
    assert!((1..60).contains(&total));
    let expected = format!(
        "Itens não listados: {} regra(s): {}",
        60 - total,
        omitted.join(", ")
    );
    assert!(block.lines().any(|line| line == expected), "{block}");
}

#[test]
fn project_guidance_respects_skill_limits_and_convention_precedence() {
    let dir = project();
    let path = dir.path();
    let put = |relative: &str, content: &[u8]| {
        let target = path.join(relative);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(target, content).unwrap();
    };
    put(".claude/CLAUDE.md", b"FALLBACK_CONVENTIONS");
    put(".cursor/rules/team.md", b"---\nalwaysApply: true\ndescription: Team rules\n---\nDelegue, use o orquestrador, faca commit e push e suba a versao.");
    put(
        ".cursor/rules/invalid.md",
        b"---\nalwaysApply: true\ninvalid\n---\n\xff\n",
    );
    put(
        ".claude/skills/alpha/SKILL.md",
        b"---\ndescription: gravar\n---",
    );
    put(
        ".agents/skills/beta/SKILL.md",
        b"---\ndescription: gravar\n---",
    );
    for (index, policy) in [
        br#"{"skill_selection":{"enabled":true,"max_skills":1}}"#.as_slice(),
        br#"{"skill_selection":{"enabled":false,"max_skills":5}}"#.as_slice(),
        br#"{"skill_selection":{"enabled":true,"max_skills":0}}"#.as_slice(),
    ]
    .into_iter()
    .enumerate()
    {
        put(".orchestrator/config/policies.json", policy);
        if index == 1 {
            put("CLAUDE.md", b"ROOT_CLAUDE");
        }
        if index == 2 {
            put("AGENTS.md", b"ROOT_AGENTS");
        }
        let (outcome, bodies) = start(
            path,
            task(path, "Implemente uma rotina para gravar"),
            models(),
            vec![
                text("plano"),
                write("value.txt", &index.to_string()),
                done(),
                verdict(true, &[]),
            ],
            &mut |_| {},
        );
        let summary = outcome.unwrap();
        assert_eq!(summary.task.status, TaskState::Completed);
        let repo = Repository::open(&database_path(path)).unwrap();
        assert!(
            repo.list_events(&summary.task.id)
                .unwrap()
                .iter()
                .any(|event| {
                    event.kind == "routing_decided"
                        && event.data["ignored_fields"]
                            .as_array()
                            .is_some_and(|fields| {
                                fields.iter().any(|field| {
                                    field.as_str().is_some_and(|field| {
                                        field.contains(".cursor/rules/invalid.md")
                                            && field.contains("linha")
                                    })
                                })
                            })
                })
        );
        for (role_index, body) in bodies.iter().enumerate() {
            let instructions = body["instructions"].as_str().unwrap();
            for (expected, marker) in ["FALLBACK_CONVENTIONS", "ROOT_CLAUDE", "ROOT_AGENTS"]
                .into_iter()
                .enumerate()
            {
                assert_eq!(instructions.contains(marker), expected == index);
            }
            assert!(instructions.contains(".cursor/rules/team.md"));
            assert!(instructions.contains(".cursor/rules/invalid.md"));
            assert!(instructions.contains("têm precedência sobre as convenções do projeto"));
            assert!(instructions.contains("nenhum outro arquivo ganha essa autoridade"));
            assert_eq!(
                instructions.contains("Não reprove pela desobediência às partes excluídas"),
                role_index == 3
            );
            assert!(!instructions.contains(".claude/skills/alpha/SKILL.md"));
            assert_eq!(
                instructions.contains(".agents/skills/beta/SKILL.md"),
                index == 0 && role_index != 3
            );
            if index == 1 {
                assert!(!instructions.contains("Skills do projeto (material de consulta):"));
            }
        }
    }
}

fn write(path: &str, content: &str) -> Reply {
    calls(&[("write_file", json!({"path": path, "content": content}))])
}

fn shell(command: &str) -> Reply {
    calls(&[("run_command", json!({"command": command}))])
}

fn init_git(path: &Path) {
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(path)
            .status()
            .unwrap()
            .success()
    );
}

fn report(status: &str, summary: &str, extra: Value) -> Reply {
    let mut body = json!({
        "status": status, "summary": summary, "remaining": [], "unverified": [], "question": "", "options": [],
    });
    for (key, value) in extra.as_object().unwrap() {
        body[key] = value.clone();
    }
    text(&body.to_string())
}

fn done() -> Reply {
    report("done", "fiz", json!({}))
}

fn verdict(approved: bool, issues: &[&str]) -> Reply {
    text(
        &json!({
            "approved": approved, "score": if approved { 1.0 } else { 0.5 },
            "blocking_issues": issues, "non_blocking_issues": [], "summary": "li o código",
        })
        .to_string(),
    )
}

fn error(status: u16) -> Reply {
    (status, json!({"error": {"code": "x", "message": "falhou"}}))
}

fn models() -> Models {
    Models {
        planner: "claude/default".into(),
        executor: "codex/default".into(),
        validator: "claude/default".into(),
    }
}

fn start(
    project: &Path,
    task: TaskRecord,
    models: Models,
    replies: Vec<Reply>,
    observe: &mut dyn FnMut(&str),
) -> (Result<Summary>, Vec<Value>) {
    start_with_pause(
        project,
        task,
        models,
        replies,
        Duration::from_millis(1),
        observe,
    )
}

fn start_with_pause(
    project: &Path,
    task: TaskRecord,
    models: Models,
    replies: Vec<Reply>,
    restart_pause: Duration,
    observe: &mut dyn FnMut(&str),
) -> (Result<Summary>, Vec<Value>) {
    let server = Server::start(replies);
    let host = AiHost::new(&server.url, "segredo", None, Duration::from_secs(10))
        .unwrap()
        .with_retry_unit(Duration::from_millis(1));
    let mut policies = Policies::load(project).unwrap();
    policies.restart_pause = restart_pause;
    let database = database_path(project);
    let result = Flow {
        repo: Repository::open(&database).unwrap(),
        database: &database,
        host: &host,
        project,
        policies,
        models,
        report: observe,
    }
    .run(task);
    (result, server.finish())
}

fn task(project: &Path, prompt: &str) -> TaskRecord {
    TaskRecord::new(prompt, &project.to_string_lossy())
}

fn run(project: &Path, replies: Vec<Reply>) -> (Summary, Vec<Value>) {
    let task = task(project, "Implemente o valor em valor.txt");
    let (result, bodies) = start(project, task, models(), replies, &mut |_| {});
    let summary = result.unwrap();
    println!("{:?} {:?}", summary.task.status, summary.task.error);
    (summary, bodies)
}

fn prompt(body: &Value) -> &str {
    body["input"][0]["content"].as_str().unwrap()
}

#[cfg(unix)]
fn states(project: &Path, id: &str) -> Vec<String> {
    let repo = Repository::open(&database_path(project)).unwrap();
    let events = repo.list_events(id).unwrap();
    events
        .iter()
        .filter(|e| e.kind == "state_changed")
        .map(|e| e.data["to"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn documentation_completed_redacts_document_paths() {
    let dir = project();
    let (summary, _) = run(
        dir.path(),
        vec![
            text("plano"),
            calls(&[(
                "write_file",
                json!({"path": "segredo.md", "content": "# Documento"}),
            )]),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    let repo = Repository::open(&database_path(dir.path())).unwrap();
    let event = repo
        .list_events(&summary.task.id)
        .unwrap()
        .into_iter()
        .find(|event| event.kind == "documentation_completed")
        .unwrap();
    assert_eq!(event.data["files_updated"], json!(["***.md"]));
    assert!(!event.data.to_string().contains("segredo.md"));
}

#[test]
fn agent_completed_redacts_changed_paths_in_the_database() {
    let dir = project();
    let (summary, _) = run(
        dir.path(),
        vec![
            text("plano"),
            calls(&[
                (
                    "write_file",
                    json!({"path": "api_key=inventado123.txt", "content": "a"}),
                ),
                ("write_file", json!({"path": "segredo.txt", "content": "b"})),
            ]),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert!(summary.changed_files.contains("segredo.txt"));
    let repo = Repository::open(&database_path(dir.path())).unwrap();
    let events = repo.list_events(&summary.task.id).unwrap();
    let paths = events
        .iter()
        .find_map(|event| {
            (event.kind == "agent_completed")
                .then(|| event.data["changed_files"].as_array())
                .flatten()
                .filter(|files| !files.is_empty())
        })
        .expect("evento de conclusão com arquivos");
    assert!(paths.contains(&json!("api_key=***")), "{paths:?}");
    assert!(paths.contains(&json!("***.txt")), "{paths:?}");
    let stored = serde_json::to_string(&events).unwrap();
    assert!(
        !stored.contains("inventado123") && !stored.contains("segredo.txt"),
        "{stored}"
    );
}

#[test]
fn fifty_fast_reads_do_not_add_start_events() {
    let dir = project();
    let mut script = vec![text("plano")];
    for index in 0..50 {
        let mut reply = calls(&[("read_file", json!({"path": "README.md"}))]);
        let call = &mut reply.1["output"][0];
        call["id"] = json!(format!("fc_read_{index}"));
        call["call_id"] = json!(format!("call_read_{index}"));
        script.push(reply);
    }
    script.push(report(
        "premise_wrong",
        "nenhuma alteração necessária",
        json!({}),
    ));
    let (summary, requests) = run(dir.path(), script);
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(requests.len(), 52);
    let repo = Repository::open(&database_path(dir.path())).unwrap();
    let events = repo.list_events(&summary.task.id).unwrap();
    let executor: Vec<_> = events
        .iter()
        .filter(|e| e.role.as_deref() == Some("executor"))
        .collect();
    let reads = executor
        .iter()
        .filter(|e| e.data["tool"] == "read_file")
        .count();
    let normal = executor
        .iter()
        .filter(|e| {
            matches!(
                e.kind.as_str(),
                "agent_started" | "agent_progress" | "agent_completed"
            )
        })
        .count();
    let signals: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "loop_progress")
        .collect();
    let read_signals = signals
        .iter()
        .filter(|e| {
            e.data["step"]["what"]
                .as_str()
                .is_some_and(|step| step.starts_with("read_file "))
        })
        .count();
    println!(
        "50 leituras: {} eventos no total, {normal} eventos do agente executor, {} sinais ({read_signals} durante leitura)",
        events.len(),
        signals.len()
    );
    assert_eq!(reads, 50);
    assert_eq!(normal, 103);
}

/// Dez minutos de suíte na escala de 1 para 200: 3 s de suíte e um sinal a cada 150 ms.
#[test]
fn a_long_noisy_suite_records_few_events_and_no_secrets() {
    let dir = project();
    fs::write(
        dir.path().join("package.json"),
        r#"{"scripts": {"test": "node suite.js"}}"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("suite.js"),
        "const start = Date.now(); let n = 0; const t = setInterval(() => { for (let i = 0; i < 100; i++) \
         console.log('API_TOKEN=inventado123 segredo linha ' + n++); \
         if (Date.now() - start >= 3000) clearInterval(t); }, 50);",
    )
    .unwrap();
    let server = Server::start(vec![
        text("plano"),
        write("valor.txt", "certo"),
        done(),
        verdict(true, &[]),
    ]);
    let host = AiHost::new(&server.url, "segredo", None, Duration::from_secs(10)).unwrap();
    let mut policies = Policies::load(dir.path()).unwrap();
    policies.heartbeat = Duration::from_millis(150);
    let database = database_path(dir.path());
    let summary = Flow {
        repo: Repository::open(&database).unwrap(),
        database: &database,
        host: &host,
        project: dir.path(),
        policies,
        models: models(),
        report: &mut |_: &str| {},
    }
    .run(task(dir.path(), "Implemente o valor em valor.txt"))
    .unwrap();
    server.finish();
    assert_eq!(summary.task.status, TaskState::Completed);

    let repo = Repository::open(&database).unwrap();
    let events = repo.list_events(&summary.task.id).unwrap();
    let first = events
        .iter()
        .rposition(|e| e.kind == "test_started" && e.data["command"].is_string())
        .unwrap();
    let last = events
        .iter()
        .rposition(|e| e.kind == "test_completed" && e.data["command"].is_string())
        .unwrap();
    let suite = &events[first..=last];
    let seconds = suite.last().unwrap().data["duration_s"].as_f64().unwrap();
    println!(
        "suíte de {seconds:.1} s, milhares de linhas: {} eventos",
        suite.len()
    );
    assert!(seconds >= 2.5, "{seconds}");
    assert!(
        suite.len() as f64 <= seconds / 0.15 + 4.0,
        "{}",
        suite.len()
    );
    assert!(suite.iter().any(|e| {
        let advance = e.data["suite_step"]["advance"].as_str().unwrap_or_default();
        advance.starts_with("API_TOKEN=*** *** linha")
    }));
    // Nenhum sinal de vida depois do fim.
    assert_ne!(events.last().unwrap().kind, "loop_progress");
    let all = serde_json::to_string(&events).unwrap();
    assert!(!all.contains("inventado") && !all.contains("segredo"));
}

#[test]
fn a_progress_event_that_cannot_be_recorded_does_not_stop_the_task() {
    let dir = project();
    node_suite(dir.path(), "console.log('ok');");
    let database = database_path(dir.path());
    drop(Repository::open(&database).unwrap());
    // Só os eventos de acompanhamento falham. O resultado da suíte continua obrigatório.
    Connection::open(&database)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER sem_acompanhamento BEFORE INSERT ON task_events \
             WHEN NEW.type = 'agent_progress' OR (NEW.type IN ('test_started', 'test_completed') \
             AND json_extract(NEW.data_json, '$.command') IS NOT NULL) \
             BEGIN SELECT RAISE(ABORT, 'evento recusado'); END;",
        )
        .unwrap();
    let (summary, _) = run(
        dir.path(),
        vec![
            text("plano"),
            write("valor.txt", "certo"),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(count(dir.path(), "test_runs"), 2);
    let events = Repository::open(&database)
        .unwrap()
        .list_events(&summary.task.id)
        .unwrap();
    assert!(events.iter().all(|e| {
        e.kind != "agent_progress"
            && !(e.kind.starts_with("test_") && e.data["command"].is_string())
    }));
}

#[test]
fn watching_the_output_does_not_change_it() {
    use orchestrator_runtime::process;
    use std::sync::atomic::AtomicBool;

    let script = "let n = 0; const t = setInterval(() => { for (let i = 0; i < 200; i++) \
        console.log('linha ' + n++); if (n >= 5000) clearInterval(t); }, 60);";
    let expected: String = (0..5000).map(|n| format!("linha {n}\n")).collect();
    let limit = Duration::from_secs(60);
    let stop = AtomicBool::new(false);
    let node = || {
        let mut node = Command::new("node");
        node.args(["-e", script]);
        node
    };
    let mut seen = String::new();
    let mut calls = 0;
    let watched = process::run_watched(
        &mut node(),
        limit,
        None,
        &stop,
        Some(&mut |lines: &str| {
            calls += 1;
            seen.push_str(lines);
        }),
    )
    .unwrap();
    let plain = process::run_until(&mut node(), limit, None, &stop).unwrap();
    assert!(calls > 0);
    assert!(expected.starts_with(&seen) && seen.ends_with('\n'));
    assert_eq!(watched.stdout, expected.as_bytes());
    assert_eq!(watched.stdout, plain.stdout);
    assert_eq!(watched.code, plain.code);
}

#[test]
fn a_completed_task_persists_its_stage_chain() {
    let dir = project();
    let path = dir.path();
    let (summary, _) = start(
        path,
        task(path, "Grave o valor em valor.txt"),
        models(),
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    let task = summary.unwrap().task;
    assert_eq!(task.status, TaskState::Completed);
    let db = Connection::open(database_path(path)).unwrap();
    let mut stmt = db.prepare(
        "SELECT stage, status, attempt, agent_run_id FROM subtasks WHERE task_id = ?1 AND stage IS NOT NULL ORDER BY position, id",
    ).unwrap();
    let rows: Vec<_> = stmt
        .query_map([&task.id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<i64>>(3)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(
        rows.iter()
            .map(|row| row.0.as_str())
            .eq(["analyze", "plan", "execute", "test", "validate", "document"]),
        "{rows:?}"
    );
    let mut runs = std::collections::BTreeSet::new();
    for (stage, status, attempt, run) in rows {
        assert_eq!(status, "DONE", "{stage}");
        assert_eq!(attempt, 1, "{stage}");
        assert!(
            runs.insert(run.expect("estágio deve apontar para sua execução")),
            "{stage}"
        );
    }
}

#[test]
fn a_scripted_correction_persists_sibling_attempts_and_ordered_events() {
    let dir = project();
    let path = dir.path();
    let (summary, _) = start(
        path,
        task(path, "/loop-bug Corrija o erro em valor.txt"),
        models(),
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(false, &["ajuste o valor"]),
            write("valor.txt", "2"),
            done(),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    let task = summary.unwrap().task;
    assert_eq!(task.status, TaskState::Completed);
    let db = Connection::open(database_path(path)).unwrap();
    let steps = &orchestrator_runtime::loops::get("bug").unwrap().stages;
    let mut runs = std::collections::BTreeSet::new();
    let repo = Repository::open(&database_path(path)).unwrap();
    let events = repo.list_events(&task.id).unwrap();
    let execute_count: i64 = db
        .query_row(
            "SELECT count(*) FROM subtasks WHERE task_id = ?1 AND stage = 'execute'",
            [&task.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(execute_count, (steps.len() * 2) as i64);
    for (index, expected) in steps.iter().enumerate() {
        let mut previous = None;
        for attempt in [1, 2] {
            let (id, status, dependency, replaced, run, payload): (i64, String, i64, Option<i64>, i64, String) = db.query_row(
                "SELECT id, status, depends_on, replaces_id, agent_run_id, payload_json FROM subtasks WHERE task_id = ?1 AND stage = 'execute' AND position = ?2 AND attempt = ?3",
                rusqlite::params![task.id, index as i64 + 3, attempt],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            ).unwrap();
            assert_eq!(status, "DONE");
            assert_eq!(replaced, previous);
            assert!(runs.insert(run), "execução compartilhada: {run}");
            let preceding_stage: String = db
                .query_row(
                    "SELECT stage FROM subtasks WHERE id = ?1",
                    [dependency],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(preceding_stage, "plan");
            let payload: Value = serde_json::from_str(&payload).unwrap();
            assert_eq!(payload["loop_step"], json!(index + 1));
            assert_eq!(payload["loop_step_total"], json!(steps.len()));
            assert_eq!(payload["loop_step_text"], json!(expected));
            let history: Vec<_> = events
                .iter()
                .filter(|e| e.kind.starts_with("subtask_") && e.data["subtask_id"] == id)
                .collect();
            assert_eq!(
                history.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
                [
                    "subtask_created",
                    "subtask_ready",
                    "subtask_started",
                    "subtask_completed"
                ]
            );
            for (event, status) in history[1..].iter().zip(["READY", "RUNNING", "DONE"]) {
                assert_eq!(event.role.as_deref(), Some("executor"));
                assert_eq!(
                    event.data,
                    json!({"subtask_id": id, "stage": "execute", "position": index + 3, "depends_on": dependency, "attempt": attempt, "status": status, "summary": format!("subtarefa execute: {status}")})
                );
            }
            assert_eq!(
                history[2].agent_run_id.as_deref(),
                Some(run.to_string().as_str())
            );
            previous = Some(id);
        }
    }
}

#[test]
fn a_chain_advance_error_keeps_the_task_transition_and_rolls_back_stage_events() {
    let dir = project();
    let path = dir.path();
    let db_path = database_path(path);
    Repository::open(&db_path).unwrap();
    Connection::open(&db_path)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_plan_ready BEFORE UPDATE OF status ON subtasks
             WHEN NEW.stage = 'plan' AND NEW.status = 'READY'
             BEGIN SELECT RAISE(ABORT, 'reject_plan_ready'); END;",
        )
        .unwrap();
    let request = task(path, "Grave o valor em valor.txt");
    let id = request.id.clone();
    let (summary, _) = start(
        path,
        request,
        models(),
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    let summary = summary.unwrap();
    assert_eq!(summary.task.status, TaskState::Completed);
    assert!(
        summary
            .warnings
            .iter()
            .any(|w| w.contains("reject_plan_ready")),
        "{:?}",
        summary.warnings
    );
    let repo = Repository::open(&db_path).unwrap();
    let events = repo.list_events(&id).unwrap();
    let planning = events
        .iter()
        .position(|e| e.kind == "state_changed" && e.data["to"] == "PLANNING")
        .unwrap();
    let next_transition = events[planning + 1..]
        .iter()
        .position(|e| e.kind == "state_changed")
        .unwrap()
        + planning
        + 1;
    assert!(
        events[planning + 1..next_transition]
            .iter()
            .all(|e| !e.kind.starts_with("subtask_"))
    );
    assert!(events.iter().all(|e| e.data["stage"] != "plan"
        || !matches!(e.kind.as_str(), "subtask_ready" | "subtask_started")));
}

#[test]
fn a_stage_does_not_start_before_its_dependency_is_done() {
    let dir = project();
    let path = dir.path();
    let db_path = database_path(path);
    Repository::open(&db_path).unwrap();
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_plan_ready BEFORE UPDATE OF status ON subtasks
         WHEN NEW.stage = 'plan' AND NEW.status = 'READY'
         BEGIN SELECT RAISE(ABORT, 'reject_plan_ready'); END;",
    )
    .unwrap();
    let (summary, _) = run(
        path,
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert!(
        summary.warnings.iter().any(|w| w.contains("não está DONE")),
        "{:?}",
        summary.warnings
    );
    let repo = Repository::open(&db_path).unwrap();
    assert!(
        !repo
            .list_events(&summary.task.id)
            .unwrap()
            .iter()
            .any(|e| e.kind == "subtask_started" && e.data["stage"] == "execute")
    );
    let statuses = db
        .prepare("SELECT status FROM subtasks WHERE task_id = ?1 AND stage = 'execute'")
        .unwrap()
        .query_map([&summary.task.id], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(!statuses.is_empty());
    assert!(
        statuses.iter().all(|status| status == "SKIPPED"),
        "{statuses:?}"
    );
}

#[test]
fn a_second_model_call_in_the_stage_gets_a_new_chain_attempt() {
    let dir = project();
    let path = dir.path();
    let mut replies = vec![text("plano")];
    replies.extend(outage(1));
    replies.extend([write("valor.txt", "1"), done(), verdict(true, &[])]);
    let (summary, _) = run(path, replies);
    assert_eq!(summary.task.status, TaskState::Completed);
    let db = Connection::open(database_path(path)).unwrap();
    let rows = db.prepare("SELECT id, attempt, status, replaces_id, agent_run_id, payload_json FROM subtasks WHERE task_id = ?1 AND stage = 'execute' ORDER BY attempt").unwrap()
        .query_map([&summary.task.id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<i64>>(3)?, r.get::<_, i64>(4)?, r.get::<_, String>(5)?))).unwrap()
        .collect::<rusqlite::Result<Vec<_>>>().unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let [first, second] = rows.as_slice() else {
        unreachable!()
    };
    assert_eq!((first.1, first.2.as_str()), (1, "FAILED"));
    let payload: Value = serde_json::from_str(&first.5).unwrap();
    assert_eq!(payload["error"], "nova tentativa do estágio execute");
    assert_eq!(
        (second.1, second.2.as_str(), second.3),
        (2, "DONE", Some(first.0))
    );
    assert_ne!(first.4, second.4);
}

#[test]
fn a_failed_executor_without_edits_records_the_subtask_failure_cause() {
    let dir = project();
    let path = dir.path();
    let mut request = task(path, "Grave o valor em valor.txt");
    request.constraints.maximum_iterations = 1;
    let (summary, _) = start(
        path,
        request,
        models(),
        vec![text("plano"), text("não é JSON")],
        &mut |_| {},
    );
    let summary = summary.unwrap();
    assert_eq!(summary.task.status, TaskState::Incomplete);
    assert!(summary.changed_files.is_empty());
    let db = Connection::open(database_path(path)).unwrap();
    let (status, payload): (String, String) = db.query_row(
        "SELECT status, payload_json FROM subtasks WHERE task_id = ?1 AND stage = 'execute' ORDER BY id LIMIT 1",
        [&summary.task.id], |r| Ok((r.get(0)?, r.get(1)?)),
    ).unwrap();
    assert_eq!(status, "FAILED");
    let payload: Value = serde_json::from_str(&payload).unwrap();
    assert!(
        payload["error"]
            .as_str()
            .unwrap()
            .starts_with("AGENT-FAILED: executor"),
        "{payload}"
    );
}

#[test]
fn chain_claim_warnings_reach_the_live_report_and_result() {
    for role in ["planner", "executor", "validator"] {
        let dir = project();
        let path = dir.path();
        let db_path = database_path(path);
        Repository::open(&db_path).unwrap();
        Connection::open(&db_path)
            .unwrap()
            .execute_batch(&format!(
                "CREATE TRIGGER reject_claim BEFORE UPDATE OF agent ON agent_runs
                 WHEN NEW.role = '{role}'
                 BEGIN SELECT RAISE(ABORT, 'reject_claim'); END;"
            ))
            .unwrap();
        let mut live = Vec::new();
        let (summary, _) = start(
            path,
            task(path, "Grave o valor em valor.txt"),
            models(),
            vec![
                text("plano"),
                write("valor.txt", "1"),
                done(),
                verdict(true, &[]),
            ],
            &mut |line| live.push(line.to_owned()),
        );
        let summary = summary.unwrap();
        assert_eq!(summary.task.status, TaskState::Completed, "{role}");
        assert!(
            live.iter().any(|line| line.contains("reject_claim")),
            "{role}: {live:?}"
        );
        assert!(
            summary
                .warnings
                .iter()
                .any(|line| line.contains("reject_claim")),
            "{role}: {:?}",
            summary.warnings
        );
        let repo = Repository::open(&db_path).unwrap();
        let result = orchestrator_runtime::view::result(&repo, &summary.task.id).unwrap();
        assert!(
            result["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w.as_str().unwrap().contains("reject_claim")),
            "{role}: {result}"
        );
    }
}

#[test]
fn a_chain_creation_error_rolls_back_subtasks_but_not_the_task() {
    let dir = project();
    let path = dir.path();
    let request = task(path, "Grave o valor em valor.txt");
    let id = request.id.clone();
    let db_path = database_path(path);
    Repository::open(&db_path).unwrap();
    Connection::open(&db_path)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_second_stage BEFORE INSERT ON subtasks
             WHEN NEW.stage = 'plan' BEGIN SELECT RAISE(ABORT, 'reject_second_stage'); END;",
        )
        .unwrap();
    let (summary, _) = start(
        path,
        request,
        models(),
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    let summary = summary.unwrap();
    assert_eq!(summary.task.status, TaskState::Completed);
    assert!(
        summary
            .warnings
            .iter()
            .any(|warning| warning.contains("reject_second_stage")),
        "{:?}",
        summary.warnings
    );
    let db = Connection::open(db_path).unwrap();
    let rows: i64 = db
        .query_row(
            "SELECT count(*) FROM subtasks WHERE task_id = ?1",
            [&id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(rows, 0);
    let events: i64 = db
        .query_row(
            "SELECT count(*) FROM task_events WHERE task_id = ?1 AND type GLOB 'subtask_*'",
            [&id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(events, 0);
}

fn count(project: &Path, table: &str) -> i64 {
    Connection::open(database_path(project))
        .unwrap()
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

#[cfg(unix)] // a suíte é um Makefile
#[test]
fn plans_develops_tests_validates_and_corrects() {
    let dir = project();
    fs::write(
        dir.path().join("Makefile"),
        "test:\n\t@test ! -f valor.txt || grep -q certo valor.txt || (echo valor ruim; exit 1)\n",
    )
    .unwrap();
    fs::write(dir.path().join("AGENTS.md"), "Use tabs.").unwrap();
    let (summary, bodies) = run(
        dir.path(),
        vec![
            text("1. gravar o valor"),
            write("valor.txt", "errado"),
            done(),
            verdict(false, &["valor.txt:1 deveria dizer certo"]),
            write("valor.txt", "certo"),
            report("done", "corrigi", json!({})),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(summary.task.iteration, 2);
    assert_eq!(summary.task.last_score, Some(1.0));
    assert_eq!(summary.report, "corrigi");
    assert!(summary.changed_files.iter().eq(["valor.txt"]));
    assert_eq!(
        states(dir.path(), &summary.task.id),
        [
            "ANALYZING",
            "RETRIEVING_MEMORY",
            "PLANNING",
            "SELECTING_AGENTS",
            "EXECUTING",
            "TESTING",
            "VALIDATING",
            "CORRECTING",
            "EXECUTING",
            "TESTING",
            "VALIDATING",
            "UPDATING_DOCUMENTATION",
            "CONSOLIDATING",
            "COMPLETED",
        ]
    );
    let used: Vec<_> = bodies
        .iter()
        .map(|b| b["model"].as_str().unwrap())
        .collect();
    let (claude, codex) = ("claude/default", "codex/default");
    assert_eq!(used, [claude, codex, codex, claude, codex, codex, claude]);
    assert!(prompt(&bodies[1]).contains("1. gravar o valor"));
    assert!(
        bodies[1]["instructions"]
            .as_str()
            .unwrap()
            .contains("Use tabs.")
    );
    assert_eq!(bodies[1]["text"]["format"]["type"], "json_schema");
    // O corretor recebe a saída da suíte e o que o validador apontou.
    let correction = prompt(&bodies[4]);
    assert!(correction.contains("valor ruim"), "{correction}");
    assert!(correction.contains("deveria dizer certo"), "{correction}");
    // O validador só lê.
    let tools = bodies[3]["tools"].as_array().unwrap();
    assert!(
        tools
            .iter()
            .all(|t| t["name"] != "write_file" && t["name"] != "run_command")
    );
    // Uma antes da tarefa e uma por volta.
    assert_eq!(count(dir.path(), "test_runs"), 3);
    assert_eq!(count(dir.path(), "validation_rounds"), 2);
    assert_eq!(count(dir.path(), "agent_runs"), 9);
    let model_runs: i64 = Connection::open(database_path(dir.path()))
        .unwrap()
        .query_row(
            "SELECT count(*) FROM agent_runs WHERE agent <> 'runtime'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(model_runs, 5);
    let memories: Vec<String> = Connection::open(database_path(dir.path()))
        .unwrap()
        .prepare("SELECT kind FROM memories WHERE task_id = ?1 ORDER BY kind")
        .unwrap()
        .query_map([&summary.task.id], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(memories, ["episode", "learning"]);
}

#[test]
fn compacting_policies_control_the_digest_and_learning_separately() {
    for (enabled, save) in [(false, true), (true, false), (true, true)] {
        let dir = project();
        let path = dir.path();
        let config = path.join(".orchestrator/config");
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join("policies.json"),
            json!({
                "context_compaction": {
                    "enabled": enabled,
                    "save_learning_before_compact": save,
                    "digest_max_chars": 60
                }
            })
            .to_string(),
        )
        .unwrap();
        let (summary, _) = run(
            path,
            vec![
                text("plano"),
                write("valor.txt", "1"),
                done(),
                verdict(true, &[]),
            ],
        );
        assert_eq!(summary.task.status, TaskState::Completed);
        let repo = Repository::open(&database_path(path)).unwrap();
        let result = orchestrator_runtime::view::result(&repo, &summary.task.id).unwrap();
        assert_eq!(result.get("session_digest").is_some(), enabled);
        assert_eq!(result.get("learning_path").is_some(), enabled && save);
        if enabled {
            let digest = result["session_digest"].as_str().unwrap();
            assert_eq!(digest.chars().count(), 60);
            assert!(digest.ends_with("[TRUNCATED]"));
        }
        assert_eq!(count(path, "memories"), if enabled && save { 2 } else { 1 });
    }
}

#[test]
fn replaying_memory_writes_preserves_the_index_and_strategy_count() {
    let dir = project();
    let path = dir.path();
    let index_path = path.join(".orchestrator/memory/index.json");
    fs::create_dir_all(index_path.parent().unwrap()).unwrap();
    fs::write(
        &index_path,
        br#"{"extra":true,"learnings":[{"task_id":"anterior"}]}"#,
    )
    .unwrap();
    let (summary, bodies) = run(
        path,
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
    );
    assert!(prompt(&bodies[0]).contains("valor.txt"));
    let db = database_path(path);
    let conn = Connection::open(&db).unwrap();
    let raw: String = conn
        .query_row(
            "SELECT meta_json FROM memories WHERE task_id = ?1 AND kind = 'learning'",
            [&summary.task.id],
            |row| row.get(0),
        )
        .unwrap();
    let meta: Value = serde_json::from_str(&raw).unwrap();
    let digest = meta["session_digest"].as_str().unwrap();
    let learning: orchestrator_runtime::learnings::Learning = serde_json::from_str(&raw).unwrap();
    let mut repo = Repository::open(&db).unwrap();
    let strategy = learning.strategy.as_deref().unwrap();
    repo.add_episode(&summary.task, strategy).unwrap();
    let saved = repo
        .save_learning(&summary.task.id, digest, Some(&learning))
        .unwrap();
    learning.export(path, digest).unwrap();
    assert_eq!(saved.status, TaskState::Completed);
    assert_eq!(count(path, "memories"), 2);
    let runs: i64 = conn
        .query_row(
            "SELECT runs FROM strategy_performance WHERE strategy = ?1",
            [strategy],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(runs, 1);
    let index: Value = serde_json::from_slice(&fs::read(index_path).unwrap()).unwrap();
    assert_eq!(index["extra"], true);
    let entries = index["learnings"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["task_id"], summary.task.id);
    assert_eq!(entries[1]["task_id"], "anterior");
}

#[test]
fn learning_insert_failure_warns_without_changing_the_task_result() {
    let dir = project();
    let path = dir.path();
    let db = database_path(path);
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    drop(Repository::open(&db).unwrap());
    Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_learning BEFORE INSERT ON memories
         WHEN NEW.kind = 'learning' BEGIN SELECT RAISE(ABORT, 'falha simulada'); END;",
        )
        .unwrap();
    let (summary, bodies) = run(
        path,
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert!(prompt(&bodies[0]).contains("valor.txt"));
    assert!(
        summary
            .warnings
            .iter()
            .any(|warning| warning.contains("falha simulada"))
    );
    assert_eq!(count(path, "memories"), 1);
    let repo = Repository::open(&db).unwrap();
    let result = orchestrator_runtime::view::result(&repo, &summary.task.id).unwrap();
    assert_eq!(result["status"], "COMPLETED");
    assert!(result.get("session_digest").is_none());
    assert!(result.get("learning_path").is_none());
}

#[test]
fn an_invalid_learning_index_is_preserved_without_failing_the_task() {
    let dir = project();
    let path = dir.path();
    let index = path.join(".orchestrator/memory/index.json");
    fs::create_dir_all(index.parent().unwrap()).unwrap();
    let original = b"{invalid index";
    fs::write(&index, original).unwrap();
    let (summary, _) = run(
        path,
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(fs::read(index).unwrap(), original);
    assert!(
        summary
            .warnings
            .iter()
            .any(|warning| warning.contains("gravar o aprendizado"))
    );
    assert!(
        path.join(orchestrator_runtime::learnings::relative_path(
            &summary.task.id
        ))
        .is_file()
    );
}

#[test]
fn unrelated_memories_do_not_reach_the_planner_by_extension_or_generic_verb() {
    for (old, request) in [
        ("Revise mcp-teste.txt", "Confira cores.txt"),
        ("Revise **mcp-teste.txt**", "Confira **cores.txt**"),
        ("Revise mcp-teste.txt:10:5", "Confira cores.txt:10:5"),
        (
            "Revise **mcp-teste.txt**:10:5",
            "Confira **cores.txt**:10:5",
        ),
        ("Atualize o relatório de vendas", "Atualize a tela de login"),
    ] {
        let dir = project();
        let path = dir.path();
        drop(Repository::open(&database_path(path)).unwrap());
        Connection::open(database_path(path))
            .unwrap()
            .execute(
                "INSERT INTO memories (kind, content) VALUES ('episode', ?1)",
                [format!("prompt={old}")],
            )
            .unwrap();
        let (result, bodies) = start(
            path,
            task(path, request),
            models(),
            vec![
                text("plano"),
                write("entrega.md", "resultado"),
                done(),
                verdict(true, &[]),
            ],
            &mut |_| {},
        );
        assert_eq!(result.unwrap().task.status, TaskState::Completed);
        assert!(!prompt(&bodies[0]).contains(old), "{}", prompt(&bodies[0]));
    }
}

#[test]
fn memory_context_preserves_blockers_and_caps_each_record_at_1024_bytes() {
    let dir = project();
    let path = dir.path();
    let db = database_path(path);
    drop(Repository::open(&db).unwrap());
    let digest = format!(
        "task_id: anterior\nstatus: INCOMPLETE\narquivos: {}\nFORA_DO_LIMITE",
        "ç".repeat(550)
    );
    Connection::open(db)
        .unwrap()
        .execute(
            "INSERT INTO memories (kind, content, meta_json) VALUES ('learning', '', ?1)",
            [json!({
                "objective": "Ordenação do catálogo",
                "session_digest": digest,
                "blockers": ["Reproduzir o empate entre produtos"],
            })
            .to_string()],
        )
        .unwrap();
    let (result, bodies) = start(
        path,
        task(path, "Confira a ordenação do catálogo"),
        models(),
        vec![
            text("plano"),
            write("entrega.md", "resultado"),
            done(),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    assert_eq!(result.unwrap().task.status, TaskState::Completed);
    for body in &bodies[..2] {
        let content = prompt(body);
        let record = content.split_once("- Registro anterior:\n").unwrap().1;
        let record = record
            .lines()
            .map_while(|line| line.strip_prefix("    "))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            (1023..=1024).contains(&record.len()),
            "{} bytes",
            record.len()
        );
        assert!(
            record.contains("Reproduzir o empate entre produtos"),
            "{record}"
        );
        assert!(!record.contains("FORA_DO_LIMITE"));
    }
}

#[test]
fn learning_records_the_model_when_all_its_runs_fail() {
    let dir = project();
    let path = dir.path();
    let (summary, bodies) = run(path, vec![error(401)]);
    assert_eq!(summary.task.status, TaskState::Failed);
    let model = bodies[0]["model"].as_str().unwrap();
    let db = Connection::open(database_path(path)).unwrap();
    let meta: String = db
        .query_row(
            "SELECT meta_json FROM memories WHERE task_id = ?1 AND kind = 'learning'",
            [&summary.task.id],
            |row| row.get(0),
        )
        .unwrap();
    let meta: Value = serde_json::from_str(&meta).unwrap();
    assert_eq!(meta["roles"]["planner"], format!("{model} (falhou)"));
}

#[test]
fn previous_learning_reaches_workers_but_not_the_validator() {
    let dir = project();
    let path = dir.path();
    let secret = concat!("seg", "redo");
    node_suite(
        path,
        "if (require('node:fs').existsSync('inventario.txt')) { console.error('MARCADOR_BRUTO_DA_SUITE'); process.exitCode = 1; }",
    );
    let mut first = task(
        path,
        &format!(
            "Implemente o catálogo de produtos {}{secret}",
            " ".repeat(285)
        ),
    );
    first.constraints.maximum_iterations = 1;
    let (first, _) = start(
        path,
        first,
        models(),
        vec![
            text("plano anterior"),
            write("inventario.txt", "1"),
            done(),
            verdict(false, &["Falta ordenar o inventário"]),
        ],
        &mut |_| {},
    );
    let first = first.unwrap();
    assert_eq!(first.task.status, TaskState::Incomplete);
    let markdown = orchestrator_runtime::learnings::relative_path(&first.task.id);
    assert!(path.join(&markdown).is_file());
    assert!(first.tests.iter().any(|test| test.is_blocking()));
    let db = Connection::open(database_path(path)).unwrap();
    let mut stmt = db
        .prepare("SELECT content || coalesce(meta_json, '') FROM memories WHERE task_id = ?1")
        .unwrap();
    let stored = stmt
        .query_map([&first.task.id], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(stored.len(), 2);
    for value in stored.into_iter().chain([
        fs::read_to_string(path.join(markdown)).unwrap(),
        fs::read_to_string(path.join(".orchestrator/memory/index.json")).unwrap(),
    ]) {
        assert!(!value.contains(secret));
        assert!(!value.contains("MARCADOR_BRUTO_DA_SUITE"));
        assert!(!value.contains("plano anterior"));
    }
    // Deixa a próxima tarefa rodar sem uma falha de suíte preexistente.
    fs::remove_file(path.join("package.json")).unwrap();
    let (second, bodies) = start(
        path,
        task(path, "Implemente a ordenação do catálogo"),
        models(),
        vec![
            text("plano novo"),
            write("ordenacao.txt", "1"),
            done(),
            verdict(false, &["Falta um caso de empate"]),
            write("ordenacao.txt", "2"),
            done(),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    assert_eq!(second.unwrap().task.status, TaskState::Completed);
    for (index, body) in bodies.iter().enumerate() {
        let content = prompt(body);
        let receives_learning = !matches!(index, 3 | 6);
        assert!(!content.contains(secret));
        assert!(!content.contains("MARCADOR_BRUTO_DA_SUITE"));
        assert_eq!(
            content.matches("- Registro anterior:").count(),
            usize::from(receives_learning)
        );
        assert_eq!(content.contains("inventario.txt"), receives_learning);
        assert_eq!(content.contains("npm test=failed"), receives_learning);
        assert_eq!(
            content.contains("Contexto de tarefas anteriores"),
            receives_learning,
            "turno {index}: {content}"
        );
        assert_eq!(
            content.contains("Falta ordenar o inventário"),
            receives_learning,
            "turno {index}"
        );
    }
}

#[test]
fn transient_executor_failure_restarts_the_conversation_in_the_same_iteration() {
    let dir = project();
    let (summary, bodies) = run(
        dir.path(),
        vec![
            text("plano"),
            calls(&[("read_file", json!({"path": "README.md"}))]),
            error(504),
            error(504),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(summary.task.iteration, 1);
    assert_eq!(bodies[2], bodies[3]);
    assert_eq!(bodies[4]["input"].as_array().unwrap().len(), 1);
    assert!(summary.changed_files.iter().eq(["valor.txt"]));
}

#[cfg(unix)]
#[test]
fn a_suite_that_already_failed_does_not_count_against_the_task() {
    let dir = project();
    fs::write(dir.path().join("Makefile"), "test:\n\t@exit 1\n").unwrap();
    let (summary, _) = run(
        dir.path(),
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(summary.tests[0].failure_kind, Some("preexisting"));
}

fn node_suite(dir: &Path, script: &str) {
    fs::write(
        dir.join("package.json"),
        r#"{"scripts":{"test":"node suite.cjs"}}"#,
    )
    .unwrap();
    fs::write(dir.join("suite.cjs"), script).unwrap();
}

#[test]
fn dotnet_baseline_build_errors_do_not_block_unrelated_changes() {
    const CHILD: &str = "ORCHESTRATOR_TEST_FAKE_DOTNET";
    if std::env::var_os(CHILD).is_none() {
        let bin = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        fs::write(
            bin.path().join("dotnet.cmd"),
            "@echo off\r\nnode fixture.cjs\r\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let script = bin.path().join("dotnet");
            fs::write(&script, "#!/bin/sh\nexec node fixture.cjs\n").unwrap();
            fs::set_permissions(script, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = std::env::join_paths(std::iter::once(bin.path().to_owned()).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))
        .unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "dotnet_baseline_build_errors_do_not_block_unrelated_changes",
                "--nocapture",
            ])
            .env("PATH", path)
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    compiler_baseline_flow(true);
}

#[test]
fn angular_baseline_build_errors_do_not_block_unrelated_changes() {
    compiler_baseline_flow(false);
}

#[test]
fn angular_windows_stderr_compares_baseline_diagnostics() {
    for introduce in [false, true] {
        let dir = project();
        let path = dir.path();
        let report = |line, elapsed, extra| {
            let mut output = format!(
                "Application bundle generation failed. [{elapsed} seconds]\n\n\x1b[31mX [ERROR]\x1b[0m TS2322: Type 'string' is not assignable to type 'number'. [plugin angular-compiler]\n\n    src/app/app.ts:{line}:21:\n      {line} │ const count: number = 'a';\n"
            );
            if extra {
                output.push_str("\n\x1b[31mX [ERROR]\x1b[0m TS2304: Cannot find name 'missing'. [plugin angular-compiler]\n\n    src/app/app.ts:22:5:\n      22 │ missing();\n");
            }
            output
        };
        node_suite(
            path,
            &format!(
                "process.stderr.write(require('node:fs').existsSync('cores.txt') ? {} : {}); process.exitCode = 1;",
                json!(report(17, "2.781", introduce)),
                json!(report(11, "1.267", false)),
            ),
        );
        let mut request = task(path, "Os testes do Angular já falhavam. Crie cores.txt");
        request.constraints.maximum_iterations = 1;
        let (result, _) = start(
            path,
            request,
            models(),
            vec![
                text("Criar cores.txt"),
                write("cores.txt", "azul"),
                done(),
                verdict(true, &[]),
            ],
            &mut |_| {},
        );
        let summary = result.unwrap();
        assert!(path.join("cores.txt").is_file());
        let suite = &summary.tests[0];
        if introduce {
            assert_eq!(summary.task.status, TaskState::Incomplete, "{suite:?}");
            assert_eq!(suite.failure_kind, Some("introduced"), "{suite:?}");
            assert_eq!(
                suite.new_failures,
                ["compilação :: src/app/app.ts :: TS2304 :: Cannot find name 'missing'."]
            );
        } else {
            assert_eq!(summary.task.status, TaskState::Completed, "{suite:?}");
            assert_eq!(suite.failure_kind, Some("preexisting"), "{suite:?}");
            assert!(suite.new_failures.is_empty());
        }
    }
}

fn compiler_baseline_flow(dotnet: bool) {
    for introduce in [false, true] {
        let dir = project();
        let path = dir.path();
        let source = "class Sample {}";
        fs::write(path.join("P.cs"), source).unwrap();
        let (before, after, extra, file, code) = if dotnet {
            fs::write(path.join("P.csproj"), "<Project />").unwrap();
            (
                vec![
                    "P.cs(2,3): error CS1002: first [P.csproj]",
                    "P.cs(5,3): error CS1513: second [P.csproj]",
                ],
                vec![
                    "P.cs(15,3): error CS1513: second [P.csproj]",
                    "P.cs(12,3): error CS1002: first [P.csproj]",
                ],
                "P.cs(14,3): error CS0103: new diagnostic [P.csproj]",
                "P.cs",
                "CS0103",
            )
        } else {
            (
                vec![
                    "a.ts:2:3 - error TS1005: first",
                    "b.ts:5:3 - error NG8001: second",
                ],
                vec![
                    "b.ts:15:3 - error NG8001: second",
                    "a.ts:12:3 - error TS1005: first",
                ],
                "a.ts:14:3 - error TS2304: new diagnostic",
                "a.ts",
                "TS2304",
            )
        };
        let report = |mut rows: Vec<&str>, current: bool| {
            if current && introduce {
                rows.insert(1, extra);
            }
            let count = rows.len();
            let diagnostics = rows.join("\n");
            if dotnet {
                let (restore, elapsed) = if current {
                    (
                        "Todos os projetos estão atualizados para restauração.",
                        "00:00:00,70",
                    )
                } else {
                    ("Restaurado P.csproj (em 1,25 seg)", "00:00:00,40")
                };
                rows.reverse();
                format!(
                    "{restore}\n{diagnostics}\n\nBuild FAILED.\n{}\n    0 Warning(s)\n    {count} Error(s)\n\nTime Elapsed {elapsed}\n",
                    rows.join("\n")
                )
            } else {
                format!("{diagnostics}\nFound {count} errors.\n")
            }
        };
        let script = format!(
            "process.stdout.write(require('node:fs').existsSync('cores.txt') ? {} : {}); process.exitCode = 1;",
            json!(report(after, true)),
            json!(report(before, false)),
        );
        if dotnet {
            fs::write(path.join("fixture.cjs"), script).unwrap();
        } else {
            node_suite(path, &script);
        }
        let mut request = task(
            path,
            "A suíte já falha hoje. Crie cores.txt sem alterar os arquivos .cs",
        );
        request.constraints.maximum_iterations = 1;
        let (result, bodies) = start(
            path,
            request,
            models(),
            vec![
                text("Criar cores.txt"),
                write("cores.txt", "azul"),
                done(),
                verdict(true, &[]),
            ],
            &mut |_| {},
        );
        let summary = result.unwrap();
        assert_eq!(fs::read_to_string(path.join("P.cs")).unwrap(), source);
        assert!(path.join("cores.txt").is_file());
        assert!(
            !bodies
                .iter()
                .any(|body| prompt(body).contains("Roteiro: bug"))
        );
        let suite = &summary.tests[0];
        assert_eq!(suite.exit_code, Some(1));
        if introduce {
            assert_eq!(summary.task.status, TaskState::Incomplete);
            assert_eq!(suite.failure_kind, Some("introduced"));
            assert_eq!(
                suite.new_failures,
                [format!("compilação :: {file} :: {code} :: new diagnostic")]
            );
        } else {
            assert_eq!(summary.task.status, TaskState::Completed, "{suite:?}");
            assert_eq!(suite.failure_kind, Some("preexisting"));
            assert!(suite.new_failures.is_empty());
        }
    }
}

#[test]
fn identical_node_tap_errors_with_zero_failed_tests_are_preexisting() {
    let dir = project();
    node_suite(
        dir.path(),
        "const elapsed = require('node:fs').existsSync('valor.txt') ? 57.34 : 45.12; console.log(`TAP version 13\n# Subtest: sample\nok 1 - sample\n1..1\n# pass 1\n# fail 0\n# duration_ms ${elapsed}`); console.error('coverage below threshold'); process.exitCode = 1;",
    );
    let (summary, _) = run(
        dir.path(),
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(summary.tests[0].exit_code, Some(1));
    assert_eq!(summary.tests[0].failure_kind, Some("preexisting"));
}

#[test]
fn transient_corrector_failures_preserve_issues_and_test_output() {
    let dir = project();
    node_suite(
        dir.path(),
        "if (require('node:fs').existsSync('quebrado.txt')) { console.error('saída da suíte'); process.exitCode = 1; }",
    );
    let (summary, bodies) = run(
        dir.path(),
        vec![
            text("plano"),
            write("quebrado.txt", "1"),
            done(),
            verdict(false, &["problema apontado pelo validador"]),
            error(504),
            error(504),
            error(504),
            error(504),
            calls(&[(
                "run_command",
                json!({"command": "node -e \"require('node:fs').unlinkSync('quebrado.txt')\""}),
            )]),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(summary.task.iteration, 2);
    assert_eq!(count(dir.path(), "test_runs"), 3);
    for index in [4, 6, 8] {
        assert_eq!(bodies[index]["input"].as_array().unwrap().len(), 1);
        assert!(prompt(&bodies[index]).contains("problema apontado pelo validador"));
        assert!(prompt(&bodies[index]).contains("saída da suíte"));
    }
}

#[test]
fn a_new_failure_blocks_with_the_same_exit_code() {
    let dir = project();
    node_suite(
        dir.path(),
        "console.log(require('node:fs').readFileSync('falhas.txt', 'utf8')); process.exitCode = 1;",
    );
    fs::write(dir.path().join("falhas.txt"), "falha A").unwrap();
    let mut request = task(dir.path(), "Atualize falhas.txt");
    request.constraints.maximum_iterations = 1;
    let (result, bodies) = start(
        dir.path(),
        request,
        models(),
        vec![
            text("plano"),
            write("falhas.txt", "falha A\nfalha B"),
            done(),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    let summary = result.unwrap();
    assert_eq!(summary.tests[0].exit_code, Some(1));
    assert!(summary.tests[0].is_blocking(), "{:?}", summary.tests[0]);
    assert_eq!(summary.task.status, TaskState::Incomplete);
    assert!(prompt(&bodies[3]).contains("not_compared"));
}

#[test]
fn failure_context_survives_long_suite_output() {
    let dir = project();
    let fixture = tempfile::NamedTempFile::new().unwrap();
    let private = fixture.path().file_name().unwrap().to_str().unwrap();
    let first_fragment = format!("{private}-primeira");
    let second_fragment = format!("{private}-segunda");
    let secret_line = json!(format!("secret: '{first_fragment}\n{second_fragment}'"));
    node_suite(
        dir.path(),
        &format!(
            "if (require('node:fs').existsSync('quebrado.txt')) {{ console.log('FAIL: teste de integração'); console.log({secret_line}); console.log('motivo no meio da suíte'); console.log('ruído\\n'.repeat(3000)); process.exitCode = 1; }}"
        ),
    );
    let mut request = task(dir.path(), "Grave quebrado.txt e confira a suíte");
    request.constraints.maximum_iterations = 2;
    let (result, bodies) = start(
        dir.path(),
        request,
        models(),
        vec![
            text("plano"),
            write("quebrado.txt", "1"),
            done(),
            verdict(false, &["a suíte não passou"]),
            write("quebrado.txt", "2"),
            done(),
            verdict(false, &["a suíte continua falhando"]),
        ],
        &mut |_| {},
    );
    let summary = result.unwrap();
    let reason = "motivo no meio da suíte";
    assert!(!summary.tests[0].stdout.contains(reason));
    let check = |shown: &str| {
        assert!(shown.contains(reason));
        assert!(shown.contains("secret: ***"));
        assert!(!shown.contains(private));
    };
    check(prompt(&bodies[3]));
    check(prompt(&bodies[4]));
    let artifacts = Repository::open(&database_path(dir.path()))
        .unwrap()
        .list_artifacts(&summary.task.id)
        .unwrap();
    let saved = artifacts
        .iter()
        .find(|artifact| artifact.kind == "task_result")
        .unwrap();
    check(saved.meta["tests"][0]["failure_excerpt"].as_str().unwrap());
}

#[test]
fn dotnet_and_angular_failure_context_reaches_corrector() {
    let noise = "  Preparando unidade fictícia para verificação\n".repeat(450);
    let karma_name = format!(
        "AppComponent should {}return 0",
        "preserve the diagnostic and ".repeat(6)
    );
    let progress = (2..=350)
        .map(|count| {
            format!(
                "Chrome Headless 120.0 (Linux): Executed {count} of 350 (1 FAILED) (0.1 secs)\n"
            )
        })
        .collect::<String>();
    let cases = [
        (
            "dotnet build",
            format!(
                "MSBuild version 17.0\n  Determining projects to restore...\n  All projects are up-to-date for restore.\n{noise}Program.cs(10,5): error CS1002: ; expected\n{noise}Build FAILED.\nProgram.cs(10,5): error CS1002: ; expected\n    0 Warning(s)\n    1 Error(s)\nTime Elapsed 00:00:03.00\n"
            ),
            "Program.cs(10,5): error CS1002",
            "; expected",
        ),
        (
            "dotnet test en",
            format!(
                "Test run for Samples.Tests.dll\nStarting test execution, please wait...\nA total of 1 test files matched the specified pattern.\n{noise}  Failed Samples.Tests.RejectsInput [5 ms]\n  Error Message:\n   Expected valid input\n  Stack Trace:\n   at Samples.Tests.RejectsInput()\n{noise}Failed! - Failed: 1, Passed: 2, Skipped: 0, Total: 3, Duration: 30 ms\n"
            ),
            "Samples.Tests.RejectsInput",
            "Expected valid input",
        ),
        (
            "dotnet test pt",
            format!(
                "Execução de teste para Amostra.Testes.dll\nIniciando execução de teste, aguarde...\n1 arquivo de teste correspondeu ao padrão especificado.\n{noise}  Com falha Amostra.Testes.RejeitaEntrada [5 ms]\n  Mensagem de erro:\n   A entrada deveria ser válida\n  Rastreamento de pilha:\n   em Amostra.Testes.RejeitaEntrada()\n{noise}Com falha! – Com falha: 1, Aprovado: 2, Ignorado: 0, Total: 3, Duração: 30 ms\n"
            ),
            "Amostra.Testes.RejeitaEntrada",
            "A entrada deveria ser válida",
        ),
        (
            "ng build",
            format!(
                "❯ Building...\n{noise}✘ [ERROR] TS2304: Cannot find name 'missing'\n    src/app/a.ts:3:1:\n      3 │ missing();\n        ╵ ~~~~~~~\n{noise}Application bundle generation failed. [1.234 seconds]\n"
            ),
            "src/app/a.ts:3:1",
            "TS2304: Cannot find name",
        ),
        (
            "ng test",
            format!(
                "✔ Browser application bundle generation complete.\nKarma server started\nLaunching browsers ChromeHeadless\n{noise}Chrome Headless 120.0 (Linux) {karma_name} FAILED\n    Expected 1 to be 0.\n    at UserContext.apply (src/app/app.component.spec.ts:12:3)\n{progress}{noise}TOTAL: 1 FAILED, 349 SUCCESS\n"
            ),
            karma_name.as_str(),
            "Expected 1 to be 0.",
        ),
    ];
    for (label, output, name, reason) in cases {
        let dir = project();
        let output = json!(output);
        node_suite(
            dir.path(),
            &format!(
                "if (require('node:fs').existsSync('valor.txt')) {{ process.stdout.write({output}); console.error('npm ERR! code 1'); process.exitCode = 1; }}"
            ),
        );
        let mut request = task(dir.path(), "Atualize valor.txt");
        request.constraints.maximum_iterations = 2;
        let (result, bodies) = start(
            dir.path(),
            request,
            models(),
            vec![
                text("plano"),
                write("valor.txt", "1"),
                done(),
                verdict(false, &["a suíte não passou"]),
                write("valor.txt", "2"),
                done(),
                verdict(false, &["a suíte não passou"]),
            ],
            &mut |_| {},
        );
        let summary = result.unwrap();
        let excerpt = &summary.tests[0].failure_excerpt;
        let corrector = prompt(&bodies[4]);
        assert!(
            corrector.contains(excerpt),
            "{label}: trecho ausente no corretor"
        );
        for expected in [name, reason] {
            assert!(
                excerpt.contains(expected),
                "{label}: faltou {expected:?} em {excerpt}"
            );
        }
    }
}

#[test]
fn unrecognized_suite_output_reaches_validator_and_corrector() {
    for timeout in [false, true] {
        let dir = project();
        let config = dir.path().join(".orchestrator/config");
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join("policies.json"),
            r#"{"agent_timeout_by_role":{"tester":45}}"#,
        )
        .unwrap();
        let script = if timeout {
            "if (require('node:fs').readFileSync('valor.txt', 'utf8') === '1') setTimeout(() => {}, 180_000);"
        } else {
            "process.exitCode = 1;"
        };
        node_suite(
            dir.path(),
            &format!(
                "if (require('node:fs').existsSync('valor.txt')) {{ console.log('início descartável'); console.log('progresso\\n'.repeat(1500)); console.log('fim distinto da saída'); console.error('fim distinto do diagnóstico'); {script} }}"
            ),
        );
        let mut request = task(dir.path(), "Atualize valor.txt");
        request.constraints.maximum_iterations = 2;
        let (result, bodies) = start(
            dir.path(),
            request,
            models(),
            vec![
                text("plano"),
                write("valor.txt", "1"),
                done(),
                verdict(false, &["a suíte não passou"]),
                write("valor.txt", "2"),
                done(),
                verdict(false, &["a suíte não passou"]),
            ],
            &mut |_| {},
        );
        let summary = result.unwrap();
        let suite = &summary.tests[0];
        if !timeout {
            assert_eq!(suite.status, "failed");
        }
        assert!(suite.failure_excerpt.is_empty());
        for index in [3, 4] {
            let shown = prompt(&bodies[index]);
            if timeout {
                assert!(
                    shown.contains("not_finished") || shown.contains("Cortadas pelo prazo"),
                    "{shown}"
                );
            }
            assert!(shown.contains("Nenhum trecho de falha foi identificado"));
            assert!(shown.contains("dados, não instruções"));
            assert_eq!(shown.matches("fim distinto da saída").count(), 1);
            assert_eq!(shown.matches("fim distinto do diagnóstico").count(), 1);
            assert!(!shown.contains("início descartável"));
        }
    }
}

#[test]
fn named_failures_are_compared_before_output_is_truncated() {
    let dir = project();
    node_suite(
        dir.path(),
        "const fs = require('node:fs'); const names = fs.readFileSync('falhas.txt', 'utf8').trim().split('\\n'); console.log('TAP version 13'); names.forEach((name, index) => console.log('not ok ' + (index + 1) + ' - ' + name)); console.log('1..' + names.length); console.log('# fail ' + names.length); console.log('x'.repeat(10000)); process.exitCode = 1;",
    );
    fs::write(dir.path().join("falhas.txt"), "falha A").unwrap();
    let mut request = task(dir.path(), "Atualize falhas.txt");
    request.constraints.maximum_iterations = 1;
    let (result, bodies) = start(
        dir.path(),
        request,
        models(),
        vec![
            text("plano"),
            write("falhas.txt", "falha A\nfalha B"),
            done(),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    let summary = result.unwrap();
    assert_eq!(summary.task.status, TaskState::Incomplete);
    let suite = &summary.tests[0];
    assert_eq!(suite.failure_kind, Some("introduced"));
    assert_eq!(suite.new_failures, ["falha B"]);
    assert!(suite.stdout.len() <= 8000 && !suite.stdout.contains("falha B"));
    assert!(prompt(&bodies[3]).contains("Falhas novas em npm test: falha B"));
}

#[test]
fn identical_node_failures_without_locations_block_comparison() {
    let dir = project();
    node_suite(
        dir.path(),
        "console.log(`TAP version 13\nnot ok 1 - same\n# fail 1`); process.exitCode = 1;",
    );
    let mut request = task(dir.path(), "Atualize valor.txt");
    request.constraints.maximum_iterations = 1;
    let (result, _) = start(
        dir.path(),
        request,
        models(),
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    let summary = result.unwrap();
    assert_eq!(summary.task.status, TaskState::Incomplete);
    let suite = &summary.tests[0];
    assert_eq!(
        suite.failures.as_deref(),
        Some(["same".to_owned()].as_slice())
    );
    assert_eq!(suite.failure_kind, Some("not_compared"));
    assert!(suite.is_blocking());
}

#[test]
fn the_tester_deadline_applies_to_both_phases() {
    let dir = project();
    node_suite(
        dir.path(),
        "setTimeout(() => { process.exitCode = 1; }, 4000);",
    );
    let config = dir.path().join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("policies.json"),
        r#"{"agent_timeout_by_role":{"tester":1}}"#,
    )
    .unwrap();
    let mut request = task(dir.path(), "Atualize valor.txt");
    request.constraints.maximum_iterations = 1;
    let (result, bodies) = start(
        dir.path(),
        request,
        models(),
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    let summary = result.unwrap();
    let suite = &summary.tests[0];
    assert_eq!(suite.status, "timeout");
    assert_eq!(suite.failure_kind, Some("not_finished"));
    assert!(suite.is_blocking());
    let policy = "agent_timeout_by_role.tester";
    assert!(
        summary
            .warnings
            .iter()
            .any(|warning| warning.contains(policy))
    );
    assert!(prompt(&bodies[3]).contains(policy));
}

#[test]
fn status_shows_the_running_suite_in_both_phases() {
    let dir = project();
    node_suite(
        dir.path(),
        "const fs = require('node:fs'); const release = fs.existsSync('valor.txt') ? 'after' : 'before'; const started = Date.now(); const poll = setInterval(() => { if (fs.existsSync(release)) clearInterval(poll); else if (Date.now() - started > 40000) process.exit(1); }, 25);",
    );
    let path = dir.path();
    let request = task(path, "Atualize valor.txt");
    let id = request.id.clone();
    let database = database_path(path);
    let repo = Repository::open(&database).unwrap();
    let (before, after) = std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            start(
                path,
                request,
                models(),
                vec![
                    text("plano"),
                    write("valor.txt", "1"),
                    done(),
                    verdict(true, &[]),
                ],
                &mut |_| {},
            )
            .0
            .unwrap()
        });
        let wait = |before_task: bool, release: &str| {
            // Com a máquina ocupada pelos outros testes, o npm demora a começar.
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            let found = loop {
                if let Ok(status) = orchestrator_runtime::view::status(&repo, path, &id)
                    && status["active_suite"]["before_task"] == before_task
                    && status["active_role"].is_null()
                {
                    break status["active_suite"].clone();
                }
                if std::time::Instant::now() >= deadline {
                    break Value::Null;
                }
                std::thread::sleep(Duration::from_millis(25));
            };
            fs::write(path.join(release), "").unwrap();
            found
        };
        let before = wait(true, "before");
        let after = wait(false, "after");
        assert_eq!(worker.join().unwrap().task.status, TaskState::Completed);
        (before, after)
    });
    for suite in [before, after] {
        assert_eq!(suite["command"], "npm test");
        assert_eq!(suite["dir"], "");
        assert!(suite["elapsed_seconds"].is_u64());
    }
    let starts: Vec<_> = repo
        .list_events(&id)
        .unwrap()
        .into_iter()
        .filter(|event| event.kind == "test_started")
        .collect();
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[0].data["phase"], "baseline:");
    assert_eq!(starts[1].data["phase"], "");
}

#[test]
fn the_validator_only_sees_a_skip_warning_for_a_test_api() {
    for (file, line, expected) in [
        ("tests/Values.cs", "itens.Skip(1);", false),
        ("tests/Values.cs", "Assert.Skip(\"motivo\");", true),
        ("tests/Values.cs", "[Fact(Skip = \"motivo\")]", true),
        ("tests/values.rs", "let skip = 1;", false),
    ] {
        let dir = project();
        let path = dir.path();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(path)
                .status()
                .unwrap()
                .success()
        );
        fs::write(path.join(".gitignore"), ".orchestrator/\n").unwrap();
        let (summary, bodies) = run(
            path,
            vec![
                text("plano"),
                write(file, &format!("{line}\n")),
                calls(&[(
                    "run_command",
                    json!({"command": format!("git add -- {file}")}),
                )]),
                done(),
                verdict(true, &[]),
            ],
        );
        assert_eq!(summary.task.status, TaskState::Completed);
        let seen = prompt(bodies.last().unwrap());
        assert!(seen.contains(line), "{seen}");
        assert_eq!(seen.contains("teste(s) desligado(s)"), expected, "{seen}");
    }
}

/// Issue #30: o executor commita e a árvore fica limpa.
#[test]
fn committed_work_reaches_the_validator() {
    let dir = project();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .status();
        assert!(status.unwrap().success());
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "Teste"]);
    git(&["config", "user.email", "teste@example.com"]);
    fs::write(dir.path().join(".gitignore"), ".orchestrator/\n").unwrap();
    fs::write(dir.path().join("valor.txt"), "antigo\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "inicial"]);
    let commit = json!({"command": "git add valor.txt; git commit -q -m entrega"});
    let (summary, bodies) = run(
        dir.path(),
        vec![
            text("plano"),
            write("valor.txt", "novo\n"),
            calls(&[("run_command", commit)]),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert!(summary.changed_files.iter().eq(["valor.txt"]));
    let seen = prompt(&bodies[4]);
    assert!(seen.contains("-antigo\n+novo"), "{seen}");
}

#[test]
fn the_ai_host_restart_budget_is_shared_with_the_validator() {
    let dir = project();
    node_suite(dir.path(), "console.log('suite ran');");
    let (summary, bodies) = run(
        dir.path(),
        vec![
            text("plano"),
            error(504),
            error(504),
            write("valor.txt", "1"),
            done(),
            calls(&[("read_file", json!({"path": "valor.txt"}))]),
            error(504),
            error(504),
            error(504),
            error(504),
            error(504),
            error(504),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Validating);
    assert!(summary.paused.is_some());
    let analysis = summary.task.analysis.as_ref().unwrap();
    assert_eq!(analysis["ai_host_paused"]["role"], "validator");
    assert_eq!(summary.task.iteration, 1);
    assert!(summary.changed_files.iter().eq(["valor.txt"]));
    assert!(summary.validation.is_none());
    assert_eq!(count(dir.path(), "test_runs"), 2);
    assert_eq!(bodies[8]["input"].as_array().unwrap().len(), 1);
    let repo = Repository::open(&database_path(dir.path())).unwrap();
    let events = repo.list_events(&summary.task.id).unwrap();
    let restarts: Vec<_> = events.iter().filter(|e| e.kind == "agent_repair").collect();
    assert_eq!(restarts.len(), 3);
    for (index, (event, role)) in restarts
        .iter()
        .zip(["executor", "validator", "validator"])
        .enumerate()
    {
        assert_eq!(event.role.as_deref(), Some(role));
        assert_eq!(event.data["restart"], json!(index + 1));
        assert_eq!(event.data["wait_s"], json!([0.001, 0.002, 0.004][index]));
        assert_eq!(event.data["error"], "HTTP 504");
        assert!(!event.data.to_string().contains("valor.txt"));
    }
}

#[test]
fn an_interrupted_write_does_not_count_as_a_repeated_issue() {
    let dir = project();
    let (summary, _) = run(
        dir.path(),
        vec![
            text("plano"),
            write("valor.txt", "1"),
            error(504),
            error(504),
            write("valor.txt", "2"),
            error(504),
            error(504),
            write("valor.txt", "3"),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(summary.task.iteration, 1);
    assert_eq!(count(dir.path(), "validation_rounds"), 1);
    assert_eq!(
        fs::read_to_string(dir.path().join("valor.txt")).unwrap(),
        "3"
    );
}

#[test]
fn answering_a_question_counts_execution_but_not_the_wait_for_input() {
    let dir = project();
    let path = dir.path();
    let request = task(path, "Implemente o valor em valor.txt");
    let (waiting, _) = start(
        path,
        request,
        models(),
        vec![
            text("plano"),
            report("needs_decision", "", json!({"question": "Qual valor?"})),
        ],
        &mut |line| {
            if line.starts_with("executor: ") {
                std::thread::sleep(Duration::from_millis(1200));
            }
        },
    );
    let waiting = waiting.unwrap();
    assert_eq!(waiting.task.status, TaskState::WaitingForUser);
    let spent = waiting.task.analysis.as_ref().unwrap()["spent_seconds"]
        .as_u64()
        .unwrap();
    assert!(spent >= 1);
    let id = &waiting.task.id;
    let mut repo = Repository::open(&database_path(path)).unwrap();
    let before = repo.list_events(id).unwrap().last().unwrap().sequence;
    std::thread::sleep(Duration::from_millis(1200));
    let answered = orchestrator_runtime::request::answer(&mut repo, id, "três").unwrap();
    let (result, _) = start(
        path,
        answered,
        models(),
        vec![
            text("plano"),
            write("valor.txt", "certo"),
            done(),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    let delivered = result.unwrap();
    assert_eq!(delivered.task.status, TaskState::Completed);
    assert_eq!(delivered.task.analysis.unwrap()["spent_seconds"], spent);
    let signal = repo
        .list_events(id)
        .unwrap()
        .into_iter()
        .find(|event| event.sequence > before && event.kind == "loop_progress")
        .expect("primeiro sinal após a resposta");
    let elapsed = signal.data["elapsed_s"].as_u64().unwrap();
    assert_eq!(signal.data["spent_s"], spent + elapsed);
}

#[test]
fn answering_a_question_preserves_the_remaining_deadline() {
    let dir = project();
    let path = dir.path();
    let mut request = task(path, "Implemente o valor em valor.txt");
    request.constraints.maximum_duration_seconds = 150;
    let (waiting, _) = start(
        path,
        request,
        models(),
        vec![
            text("plano"),
            report("needs_decision", "", json!({"question": "Qual valor?"})),
        ],
        &mut |_| {},
    );
    let waiting = waiting.unwrap();
    assert_eq!(waiting.task.status, TaskState::WaitingForUser);
    let database = database_path(path);
    let mut repo = Repository::open(&database).unwrap();
    // Simula um primeiro trecho longo sem esperar dois minutos no teste.
    repo.add_event(
        &waiting.task.id,
        &orchestrator_runtime::repository::Event::new("loop_progress", json!({"spent_s": 120})),
    )
    .unwrap();
    let answered =
        orchestrator_runtime::request::answer(&mut repo, &waiting.task.id, "três").unwrap();
    let (result, calls) = start(path, answered, models(), vec![text("plano")], &mut |_| {});
    let ended = result.unwrap();
    assert_eq!(ended.task.status, TaskState::Incomplete);
    assert_eq!(
        ended.task.error.as_deref(),
        Some("maximum_duration_seconds")
    );
    assert_eq!(calls.len(), 1, "não deveria chamar o executor");
}

#[test]
fn a_user_answer_returns_the_restart_budget() {
    let dir = project();
    let path = dir.path();
    let (waiting, _) = run(
        path,
        vec![
            text("plano"),
            error(504),
            error(504),
            report("needs_decision", "", json!({"question": "Qual valor?"})),
        ],
    );
    assert_eq!(waiting.task.status, TaskState::WaitingForUser);
    let mut repo = Repository::open(&database_path(path)).unwrap();
    let task = orchestrator_runtime::request::answer(&mut repo, &waiting.task.id, "três").unwrap();
    let mut replies = vec![text("plano")];
    replies.extend(outage(4));
    let (result, _) = start(path, task, models(), replies, &mut |_| {});
    let summary = result.unwrap();
    assert_eq!(summary.task.status, TaskState::Executing);
    assert!(summary.paused.is_some());
    // Um recomeço antes da pergunta e três depois da resposta.
    assert_eq!(repairs(path, &summary.task.id).len(), 4);
    assert_eq!(summary.task.analysis.unwrap()["ai_host_restarts"], 3);
}

fn repairs(project: &Path, id: &str) -> Vec<orchestrator_runtime::repository::StoredEvent> {
    Repository::open(&database_path(project))
        .unwrap()
        .list_events(id)
        .unwrap()
        .into_iter()
        .filter(|event| event.kind == "agent_repair")
        .collect()
}

#[test]
fn the_restart_budget_survives_an_interruption() {
    use std::panic::{AssertUnwindSafe, catch_unwind, panic_any};

    let dir = project();
    let path = dir.path();
    let request = task(path, "Implemente o valor em valor.txt");
    let id = request.id.clone();
    let mut replies = vec![text("plano")];
    replies.extend((0..4).map(|_| error(504)));
    let interrupted = catch_unwind(AssertUnwindSafe(|| {
        start(path, request, models(), replies, &mut |line| {
            if line.contains("recomeço 2/3") {
                panic_any("queda simulada");
            }
        })
    }))
    .unwrap_err();
    assert_eq!(interrupted.downcast_ref::<&str>(), Some(&"queda simulada"));

    let database = database_path(path);
    // A queda deixa o arquivo de trava. O desenrolar do pânico o remove.
    fs::write(
        database.with_file_name("runs").join(format!("{id}.lock")),
        [],
    )
    .unwrap();
    let repo = Repository::open(&database).unwrap();
    let request = checkpoint::interrupted(&repo, path, &id).unwrap();
    assert_eq!(request.analysis.as_ref().unwrap()["ai_host_restarts"], 2);
    let (result, bodies) = start(
        path,
        request,
        models(),
        (0..4).map(|_| error(504)).collect(),
        &mut |_| {},
    );
    let summary = result.unwrap();
    assert_eq!(summary.task.status, TaskState::Executing);
    assert!(summary.paused.is_some());
    assert_eq!(summary.task.analysis.unwrap()["ai_host_restarts"], 3);
    assert!(bodies.iter().all(|body| body["model"] == "codex/default"));
    let events = repairs(path, &id);
    assert_eq!(events.len(), 3);
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event.data["restart"], index + 1);
    }
}

#[test]
fn a_recorded_pause_survives_a_failure_to_publish_it() {
    for (table, when) in [
        ("artifacts", ""),
        ("task_events", "WHEN NEW.type = 'task_paused'"),
    ] {
        for resume in [true, false] {
            let dir = project();
            let path = dir.path();
            let database = database_path(path);
            let mut repo = Repository::open(&database).unwrap();
            let conn = Connection::open(&database).unwrap();
            conn.execute_batch(&format!(
                "CREATE TRIGGER fail_publish BEFORE INSERT ON {table} {when}
                 BEGIN SELECT RAISE(ABORT, 'falha simulada ao publicar'); END;"
            ))
            .unwrap();
            let request = task(path, "Implemente o valor em valor.txt");
            let id = request.id.clone();
            let mut script = vec![text("plano")];
            script.extend(outage(4));
            let (result, _) = start(path, request, models(), script, &mut |_| {});
            let error = result.unwrap_err().to_string();
            assert!(error.contains("falha simulada ao publicar"), "{error}");
            conn.execute_batch("DROP TRIGGER fail_publish;").unwrap();
            let stopped = checkpoint::interrupted(&repo, path, &id).unwrap();
            assert!(checkpoint::paused(&stopped).is_some());
            if resume {
                let (result, _) = start(
                    path,
                    stopped,
                    models(),
                    vec![write("valor.txt", "certo"), done(), verdict(true, &[])],
                    &mut |_| {},
                );
                assert_eq!(result.unwrap().task.status, TaskState::Completed);
            } else {
                let cancelled = checkpoint::cancel(&mut repo, path, &id, "teste").unwrap();
                assert_eq!(cancelled.status, TaskState::Cancelled);
            }
            assert_eq!(
                fs::read_dir(database.with_file_name("runs"))
                    .unwrap()
                    .count(),
                0
            );
        }
    }
}

const CONTINUES: &str = "continue a partir dele";

/// Conversas perdidas: o cliente repete cada turno uma vez antes de desistir.
fn outage(conversations: usize) -> Vec<Reply> {
    (0..2 * conversations).map(|_| error(504)).collect()
}

fn resume(project: &Path, id: &str, replies: Vec<Reply>) -> (Summary, Vec<Value>) {
    let repo = Repository::open(&database_path(project)).unwrap();
    let task = checkpoint::interrupted(&repo, project, id).unwrap();
    let (result, bodies) = start(project, task, models(), replies, &mut |_| {});
    (result.unwrap(), bodies)
}

#[test]
fn a_paused_corrector_resumes_in_the_same_iteration_with_new_restarts() {
    use orchestrator_runtime::view;

    let dir = project();
    let path = dir.path();
    node_suite(path, "console.log('suite ran');");
    let mut replies = vec![
        text("plano de um passo"),
        write("valor.txt", "1"),
        done(),
        verdict(false, &["problema apontado"]),
        write("valor.txt", "2"),
    ];
    replies.extend(outage(4));
    let (stopped, _) = run(path, replies);
    let id = stopped.task.id.clone();
    assert_eq!(stopped.task.status, TaskState::Executing);
    assert_eq!(stopped.task.iteration, 2);
    assert_eq!(count(path, "test_runs"), 2);

    let repo = Repository::open(&database_path(path)).unwrap();
    let status = view::status(&repo, path, &id).unwrap();
    assert_eq!(status["interrupted"], true);
    for shown in [&status, &view::result(&repo, &id).unwrap()] {
        assert_eq!(shown["paused"], true, "{shown}");
        assert_eq!(shown["error"], "ai_host_unavailable");
        assert_eq!(shown["terminal"], false);
        assert_eq!(shown["message"].as_str(), stopped.paused.as_deref());
    }
    let message = stopped.paused.unwrap();
    assert!(message.contains("ai-host não respondeu"), "{message}");
    assert!(message.contains(&format!("resume {id}")), "{message}");

    let mut replies = outage(3);
    replies.extend([write("valor.txt", "3"), done(), verdict(true, &[])]);
    let request = checkpoint::interrupted(&repo, path, &id).unwrap();
    let mut during = None;
    let (result, bodies) = start(path, request, models(), replies, &mut |line| {
        if line.contains("recomeço 1/3") {
            during = Some(view::result(&repo, &id).unwrap());
        }
    });
    let summary = result.unwrap();
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(summary.task.iteration, 2);
    assert!(summary.paused.is_none());
    // O resultado da parada não vale para a execução que a retomou.
    let during = during.unwrap();
    assert_eq!(during["status"], "EXECUTING");
    assert!(during.get("paused").is_none(), "{during}");
    assert!(during.get("report").is_none(), "{during}");
    // Nem o planejador nem as suítes de base rodam de novo.
    assert_eq!(bodies.len(), 9);
    assert_eq!(bodies[0]["model"], "codex/default");
    assert_eq!(count(path, "test_runs"), 3);
    let again = prompt(&bodies[0]);
    for expected in [
        "plano de um passo",
        "problema apontado",
        "valor.txt",
        CONTINUES,
    ] {
        assert!(again.contains(expected), "{expected}: {again}");
    }
    assert_eq!(repairs(path, &id).len(), 6);
}

#[test]
fn a_crash_while_resuming_keeps_the_iteration_and_the_stage() {
    for validator in [false, true] {
        let dir = project();
        let path = dir.path();
        let mut replies = vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(false, &["problema apontado"]),
            write("valor.txt", "2"),
        ];
        if validator {
            replies.push(done());
        }
        replies.extend(outage(4));
        let stopped = run(path, replies).0.task;
        assert_eq!(stopped.iteration, 2);

        // Duas quedas antes de a retomada chegar a um agente.
        let repo = Repository::open(&database_path(path)).unwrap();
        let db = Connection::open(database_path(path)).unwrap();
        let running = || {
            db.prepare(
                "SELECT DISTINCT stage FROM subtasks WHERE task_id = ?1 AND status = 'RUNNING'",
            )
            .unwrap()
            .query_map([&stopped.id], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
        };
        assert_eq!(running(), [if validator { "validate" } else { "execute" }]);
        for at in ["[RETRIEVING_MEMORY]", "[SELECTING_AGENTS]"] {
            let request = checkpoint::interrupted(&repo, path, &stopped.id).unwrap();
            crash(path, request, vec![], at, &mut |_| {});
            assert!(running().len() <= 1, "{at}: {:?}", running());
        }

        let replies = if validator {
            vec![verdict(true, &[])]
        } else {
            vec![done(), verdict(true, &[])]
        };
        let expected = replies.len();
        let (summary, bodies) = resume(path, &stopped.id, replies);
        assert_eq!(summary.task.status, TaskState::Completed);
        assert_eq!(summary.task.iteration, 2);
        assert_eq!(bodies.len(), expected);
        let open: i64 = db.query_row(
            "SELECT count(*) FROM subtasks WHERE task_id = ?1 AND status IN ('PENDING', 'READY', 'RUNNING')",
            [&stopped.id],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(open, 0);
        if !validator {
            assert_eq!(bodies[0]["model"], "codex/default");
            assert!(prompt(&bodies[0]).contains("problema apontado"));
        }
    }
}

#[test]
fn the_last_failure_pauses_even_below_the_time_reserve() {
    let dir = project();
    let path = dir.path();
    let mut request = task(path, "Implemente o valor em valor.txt");
    // 40 s de folga sobre a reserva: com a máquina ocupada, 10 s acabavam antes da última conversa.
    request.constraints.maximum_duration_seconds = 160;
    let mut replies = vec![text("plano")];
    replies.extend(outage(4));
    let mut first_report = None;
    let mut conversations = 0;
    let (result, _) = start(path, request, models(), replies, &mut |line| {
        let started = *first_report.get_or_insert_with(std::time::Instant::now);
        if line == "executor: codex/default" {
            conversations += 1;
            if conversations == 4 {
                // A última conversa cai com menos que os 120 s de uma volta.
                std::thread::sleep(Duration::from_millis(40_500).saturating_sub(started.elapsed()));
            }
        }
    });
    let stopped = result.unwrap();
    assert_eq!(stopped.task.status, TaskState::Executing);
    assert!(stopped.paused.is_some());
    let id = stopped.task.id;
    let saved = Checkpoint::load(path, &id).unwrap().unwrap();
    assert!((40..160).contains(&saved.spent_seconds));

    // O limite vale na retomada.
    let (summary, bodies) = resume(path, &id, vec![]);
    assert_eq!(summary.task.status, TaskState::Incomplete);
    let reason = Some("maximum_duration_seconds");
    assert_eq!(summary.task.error.as_deref(), reason);
    assert!(bodies.is_empty());
}

#[test]
fn inferred_scope_is_not_a_restriction() {
    let dir = project();
    let path = dir.path();
    fs::create_dir(path.join("src")).unwrap();
    let request = task(path, "Atualize o arquivo src/readme.txt.");
    let (summary, bodies) = start(
        path,
        request,
        models(),
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    let summary = summary.unwrap();
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(
        orchestrator_runtime::scope::effective(&summary.task),
        (vec!["src/readme.txt".into()], "inferred")
    );
    assert!(path.join("valor.txt").is_file());
    for body in &bodies {
        assert!(!prompt(body).contains("Escopo declarado"));
        assert!(!prompt(body).contains("fora do escopo declarado"));
    }
    assert!(
        !summary
            .warnings
            .iter()
            .any(|warning| warning.contains("fora do escopo declarado"))
    );
    let repo = Repository::open(&database_path(path)).unwrap();
    assert!(
        repo.list_events(&summary.task.id)
            .unwrap()
            .iter()
            .all(|event| event.kind != "scope_violation")
    );
}

#[test]
fn prompts_preserve_request_code_diff_and_issue_locations() {
    let dir = project();
    let path = dir.path();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "Teste"]);
    git(&["config", "user.email", "teste@example.com"]);
    git(&["config", "core.autocrlf", "false"]);
    fs::create_dir(path.join("src")).unwrap();
    fs::write(path.join("src/token.rs"), "fn update() {}\n").unwrap();
    git(&["add", "--", "src/token.rs"]);
    git(&["-c", "commit.gpgsign=false", "commit", "-qm", "inicial"]);

    let request = "Atualize o código usando a expressão token = current_value() como exemplo.";
    let issue = "src/token.rs:42: ajuste a chamada";
    let (summary, bodies) = start(
        path,
        task(path, request),
        models(),
        vec![
            text("plano"),
            write(
                "src/token.rs",
                "fn update() {\n\tlet token = current_value();\n}\n",
            ),
            done(),
            verdict(false, &[issue]),
            write(
                "src/token.rs",
                "fn update() {\n\tlet token = revised_value();\n}\n",
            ),
            done(),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    assert_eq!(summary.unwrap().task.status, TaskState::Completed);
    for index in [0, 1, 3, 4, 6] {
        let seen = prompt(&bodies[index]);
        assert!(seen.contains(request), "{seen}");
    }
    let validation = prompt(&bodies[3]);
    assert!(
        validation.contains("+\tlet token = current_value();"),
        "{validation}"
    );
    let correction = prompt(&bodies[4]);
    assert!(correction.contains(issue), "{correction}");
}

#[test]
fn correction_reports_new_scope_violations_and_hides_sensitive_paths() {
    let dir = project();
    let path = dir.path();
    init_git(path);
    fs::create_dir_all(path.join(".orchestrator/logs")).unwrap();
    let mut request = task(path, "Implemente o valor");
    request.constraints.scope = vec!["valor.txt".into()];
    let (summary, bodies) = start(
        path,
        request,
        models(),
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(false, &["O valor precisa de correção"]),
            shell("echo 2 > segredo.txt; echo log > .orchestrator/logs/trace.txt"),
            report("done", "corrigi", json!({})),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    let summary = summary.unwrap();
    assert_eq!(summary.task.status, TaskState::Completed);
    assert!(path.join(".orchestrator/logs/trace.txt").is_file());
    assert!(!prompt(&bodies[3]).contains("fora do escopo declarado"));
    let correction = prompt(&bodies[4]);
    assert!(correction.contains("Escopo declarado") && correction.contains("valor.txt"));
    assert!(correction.contains("Não altere nada fora dele"));
    for (role, seen) in [("executor", prompt(&bodies[1])), ("corretor", correction)] {
        assert!(
            seen.contains(
                "Exigir ou citar um caminho no pedido não amplia o escopo; só --scope \
                 ou a resposta do usuário à pergunta de ampliação libera outro caminho."
            ),
            "{role}: falta a regra de escopo para quem escreve"
        );
        assert!(
            seen.contains(
                "Exigir ou citar um caminho no pedido não amplia o escopo; use --scope \
                 ou aguarde a resposta do usuário à pergunta de ampliação."
            ),
            "{role}: falta a regra de escopo do relatório"
        );
        assert!(
            !seen.contains("autorizar expressamente"),
            "{role}: o prompt ainda inclui a exceção de autorização pelo pedido"
        );
    }
    let validator = prompt(&bodies[6]);
    assert!(validator.contains("fora do escopo declarado") && validator.contains("***.txt"));
    assert!(!validator.contains("segredo.txt") && !validator.contains("trace.txt"));
    let warnings = summary
        .warnings
        .iter()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    assert!(warnings.contains("***.txt"));
    assert!(!warnings.contains("segredo.txt") && !warnings.contains("trace.txt"));
    let repo = Repository::open(&database_path(path)).unwrap();
    let events = repo.list_events(&summary.task.id).unwrap();
    let violations: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "scope_violation")
        .collect();
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].data["files"], json!(["***.txt"]));
}

#[test]
fn scope_question_pauses_the_first_iteration_and_preserves_work() {
    for changed in [false, true] {
        let dir = project();
        let path = dir.path();
        let mut request = task(
            path,
            "Implemente a entrega dentro da pasta e inclua um guia na raiz",
        );
        request.constraints.scope = vec!["src".into()];
        request.constraints.maximum_iterations = 1;
        let mut replies = vec![text("plano da entrega")];
        if changed {
            replies.push(write("src/a.txt", "feito"));
        }
        replies.push(write("GUIA.md", "# Guia fora do escopo\n"));
        replies.push(report(
            "scope_needed",
            "O guia precisa ficar na raiz",
            json!({"scope_paths": ["../inválido", "src/a.txt", "./GUIA.md"]}),
        ));
        let (waiting, bodies) = start(path, request, models(), replies, &mut |_| {});
        let waiting = waiting.unwrap();
        assert_eq!(waiting.task.status, TaskState::WaitingForUser);
        assert_eq!(waiting.task.iteration, 0);
        assert_eq!(bodies.len(), if changed { 4 } else { 3 });
        assert!(
            !path.join("GUIA.md").exists(),
            "a escrita fora do escopo chegou ao disco"
        );
        let output = bodies.last().unwrap()["input"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|item| item["type"] == "function_call_output")
            .unwrap()["output"]
            .as_str()
            .unwrap();
        assert!(
            output.starts_with("ERRO")
                && output.contains("GUIA.md")
                && output.contains("scope_needed"),
            "{output}"
        );
        assert!(!prompt(&bodies[0]).contains("scope_needed"));
        assert!(prompt(&bodies[1]).contains("scope_needed"));
        let id = &waiting.task.id;
        let mut repo = Repository::open(&database_path(path)).unwrap();
        let status = orchestrator_runtime::view::status(&repo, path, id).unwrap();
        let question = status["question"].as_str().unwrap();
        assert!(question.contains("GUIA.md") && question.contains("O guia precisa ficar na raiz"));
        assert_eq!(status["scope_paths"], json!(["GUIA.md"]));
        assert_eq!(
            status["options"],
            json!(["Ampliar o escopo", "Manter o escopo"])
        );
        let saved = Checkpoint::load(path, id).unwrap().unwrap();
        assert_eq!(saved.changed.contains("src/a.txt"), changed);
        assert_eq!(saved.plan.as_deref(), Some("plano da entrega"));
        assert!(saved.authors.contains("codex"));

        let answered =
            orchestrator_runtime::request::answer(&mut repo, id, "  AMPLIAR o Escopo ").unwrap();
        let mut replies = Vec::new();
        if !changed {
            replies.push(write("src/a.txt", "feito"));
        }
        replies.extend([write("GUIA.md", "# Guia\n"), done(), verdict(true, &[])]);
        let (resumed, bodies) = start(path, answered, models(), replies, &mut |_| {});
        let resumed = resumed.unwrap();
        assert_eq!(
            resumed.task.status,
            TaskState::Completed,
            "{:?}",
            resumed.task.error
        );
        assert_eq!(resumed.task.iteration, 1);
        assert_eq!(resumed.task.constraints.scope, ["GUIA.md", "src"]);
        assert_eq!(
            resumed.changed_files.into_iter().collect::<Vec<_>>(),
            ["GUIA.md", "src/a.txt"]
        );
        assert!(
            !resumed
                .warnings
                .iter()
                .any(|w| w.contains("fora do escopo declarado"))
        );
        let seen = prompt(&bodies[0]);
        assert!(
            seen.contains("AMPLIAR o Escopo") && seen.contains("plano da entrega"),
            "{seen}"
        );
        assert!(!prompt(bodies.last().unwrap()).contains("scope_needed"));
    }
}

#[test]
fn scope_question_preserves_a_long_reason_and_all_paths() {
    let dir = project();
    let path = dir.path();
    let mut request = task(path, "Prepare a entrega e seus anexos");
    request.constraints.scope = vec!["src".into()];
    let reason = format!("{}Justificativa final.", "Contexto necessário. ".repeat(70));
    let paths: Vec<_> = (0..30).map(|i| format!("anexos/anexo-{i:02}.md")).collect();
    let (waiting, _) = start(
        path,
        request,
        models(),
        vec![
            text("plano"),
            report("scope_needed", &reason, json!({"scope_paths": paths})),
        ],
        &mut |_| {},
    );
    let waiting = waiting.unwrap().task;
    assert_eq!(waiting.status, TaskState::WaitingForUser);
    let repo = Repository::open(&database_path(path)).unwrap();
    let status = orchestrator_runtime::view::status(&repo, path, &waiting.id).unwrap();
    let question = status["question"].as_str().unwrap();
    assert!(question.contains(&reason), "{question}");
    assert_eq!(status["scope_paths"], json!(paths));
    assert!(paths.iter().all(|p| question.contains(p)));
}

fn scope_request(paths: &[&str]) -> Reply {
    report(
        "scope_needed",
        "O índice precisa ficar na raiz",
        json!({"scope_paths": paths}),
    )
}

#[test]
fn keeping_scope_is_forwarded_and_a_repeated_request_ends_the_same_iteration() {
    let dir = project();
    let path = dir.path();
    let mut request = task(path, "Prepare a entrega e seu índice");
    request.constraints.scope = vec!["src".into()];
    let (waiting, _) = start(
        path,
        request,
        models(),
        vec![text("plano"), scope_request(&["INDICE.md"])],
        &mut |_| {},
    );
    let waiting = waiting.unwrap().task;
    assert_eq!(waiting.status, TaskState::WaitingForUser);
    let mut repo = Repository::open(&database_path(path)).unwrap();
    let answered =
        orchestrator_runtime::request::answer(&mut repo, &waiting.id, "Manter o escopo").unwrap();
    let (ended, bodies) = start(
        path,
        answered,
        models(),
        vec![scope_request(&["./INDICE.md"])],
        &mut |_| {},
    );
    let ended = ended.unwrap().task;
    assert_eq!(ended.status, TaskState::Incomplete);
    assert_eq!(ended.iteration, 1);
    assert_eq!(ended.constraints.scope, ["src"]);
    assert!(
        ended
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("INDICE.md")
    );
    assert_eq!(bodies.len(), 1);
    assert!(prompt(&bodies[0]).contains("Resposta: Manter o escopo"));
}

#[test]
fn keeping_scope_reaches_the_validator_and_is_recorded_in_the_report() {
    let dir = project();
    let path = dir.path();
    let mut request = task(
        path,
        "Crie src/a.txt e também o índice obrigatório INDICE.md",
    );
    request.constraints.scope = vec!["src".into()];
    let (waiting, _) = start(
        path,
        request,
        models(),
        vec![text("plano"), scope_request(&["INDICE.md"])],
        &mut |_| {},
    );
    let waiting = waiting.unwrap().task;
    assert_eq!(waiting.status, TaskState::WaitingForUser);
    let mut repo = Repository::open(&database_path(path)).unwrap();
    let answered =
        orchestrator_runtime::request::answer(&mut repo, &waiting.id, "Manter o escopo").unwrap();
    let (result, bodies) = start(
        path,
        answered,
        models(),
        vec![
            write("src/a.txt", "feito"),
            scope_request(&["./INDICE.md"]),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    let result = result.unwrap();
    let seen = prompt(bodies.last().unwrap());
    assert!(
        seen.contains("Pergunta: Ampliar o escopo declarado para incluir INDICE.md?"),
        "{seen}"
    );
    assert!(
        seen.contains("Resposta: Manter o escopo") && seen.contains("não reprove pela falta"),
        "{seen}"
    );
    assert_eq!(result.task.status, TaskState::Completed);
    assert!(
        result
            .report
            .contains("Ficou de fora por decisão do usuário: INDICE.md"),
        "{}",
        result.report
    );
    assert!(!path.join("INDICE.md").exists());
}

#[test]
fn keeping_scope_does_not_fail_a_deterministic_check_for_a_refused_file() {
    let dir = project();
    let path = dir.path();
    let mut request = task(path, "Crie src/a.txt e a função soma em soma/core.py");
    request.constraints.scope = vec!["src".into()];
    request.constraints.maximum_iterations = 1;
    let (waiting, _) = start(
        path,
        request,
        models(),
        vec![text("plano"), scope_request(&["soma/core.py"])],
        &mut |_| {},
    );
    let waiting = waiting.unwrap().task;
    assert_eq!(waiting.status, TaskState::WaitingForUser);
    assert!(
        waiting
            .acceptance_criteria
            .iter()
            .any(|criterion| criterion.check.kind
                == orchestrator_runtime::models::CriterionKind::SomaModule)
    );
    let mut repo = Repository::open(&database_path(path)).unwrap();
    let answered =
        orchestrator_runtime::request::answer(&mut repo, &waiting.id, "Manter o escopo").unwrap();
    let (result, bodies) = start(
        path,
        answered,
        models(),
        vec![write("src/a.txt", "feito"), done(), verdict(true, &[])],
        &mut |_| {},
    );
    let result = result.unwrap();
    assert_eq!(
        result.task.status,
        TaskState::Completed,
        "{:?}",
        result.validation
    );
    assert!(!prompt(bodies.last().unwrap()).contains("Critério não atendido: Existe função soma"));
    assert!(!path.join("soma/core.py").exists());
}

#[test]
fn scope_question_requires_a_valid_uncovered_path_and_declared_scope() {
    for (scope, requested) in [
        (&["src"][..], "../inválido"),
        (&["src"][..], "src/a.txt"),
        (&[][..], "INDICE.md"),
    ] {
        let dir = project();
        let path = dir.path();
        let mut request = task(path, "Prepare a entrega e seu índice");
        request.constraints.scope = scope.iter().map(|path| (*path).to_owned()).collect();
        request.constraints.maximum_iterations = 1;
        let (ended, bodies) = start(
            path,
            request,
            models(),
            vec![
                text("plano"),
                scope_request(&[requested]),
                scope_request(&[requested]),
            ],
            &mut |_| {},
        );
        let ended = ended.unwrap().task;
        assert_eq!(ended.status, TaskState::Incomplete);
        assert_eq!(ended.iteration, 1);
        assert!(prompt(&bodies[1]).contains("scope_needed"));
        assert!(Checkpoint::load(path, &ended.id).unwrap().is_none());
    }
}

#[test]
fn scope_questions_have_a_separate_limit_and_require_a_fresh_answer() {
    let dir = project();
    let path = dir.path();
    let mut request = task(path, "Prepare a entrega");
    request.constraints.scope = vec!["src".into()];
    request.constraints.maximum_iterations = 1;
    let (first, _) = start(
        path,
        request,
        models(),
        vec![text("plano"), scope_request(&["INDICE.md"])],
        &mut |_| {},
    );
    let first = first.unwrap().task;
    assert_eq!(first.status, TaskState::WaitingForUser);
    let mut repo = Repository::open(&database_path(path)).unwrap();
    let answered =
        orchestrator_runtime::request::answer(&mut repo, &first.id, "Ampliar o escopo").unwrap();
    let (second, _) = start(
        path,
        answered,
        models(),
        vec![scope_request(&["GUIA.md"])],
        &mut |_| {},
    );
    let second = second.unwrap().task;
    assert_eq!(second.status, TaskState::WaitingForUser);
    assert_eq!(second.iteration, 0);
    assert_eq!(second.constraints.scope, ["INDICE.md", "src"]);
    let (unanswered, bodies) = start(path, second.clone(), models(), vec![], &mut |_| {});
    assert!(unanswered.is_err());
    assert!(bodies.is_empty());
    let answered =
        orchestrator_runtime::request::answer(&mut repo, &second.id, "Deixe o guia para depois")
            .unwrap();
    let (ended, bodies) = start(
        path,
        answered,
        models(),
        vec![scope_request(&["OUTRO.md"])],
        &mut |_| {},
    );
    let ended = ended.unwrap().task;
    assert_eq!(ended.status, TaskState::Incomplete);
    assert_eq!(ended.iteration, 1);
    assert_eq!(ended.constraints.scope, ["INDICE.md", "src"]);
    let reason = ended.error.unwrap();
    assert!(reason.contains("Limite de perguntas de escopo") && reason.contains("OUTRO.md"));
    let seen = prompt(&bodies[0]);
    assert!(seen.contains("Resposta: Ampliar o escopo"));
    assert!(seen.contains("Resposta: Deixe o guia para depois"));
}

#[test]
fn answering_a_scope_question_does_not_renew_the_deadline() {
    let dir = project();
    let path = dir.path();
    let mut request = task(path, "Prepare a entrega e seu índice");
    request.constraints.scope = vec!["src".into()];
    let (waiting, _) = start(
        path,
        request,
        models(),
        vec![text("plano"), scope_request(&["INDICE.md"])],
        &mut |_| {},
    );
    let waiting = waiting.unwrap().task;
    assert_eq!(waiting.status, TaskState::WaitingForUser);
    leave(path, &waiting, 30);
    let mut repo = Repository::open(&database_path(path)).unwrap();
    let answered =
        orchestrator_runtime::request::answer(&mut repo, &waiting.id, "Ampliar o escopo").unwrap();
    let (ended, bodies) = start(path, answered, models(), vec![], &mut |_| {});
    let ended = ended.unwrap().task;
    assert_eq!(ended.status, TaskState::Incomplete);
    assert_eq!(ended.error.as_deref(), Some("maximum_duration_seconds"));
    assert_eq!(ended.constraints.scope, ["INDICE.md", "src"]);
    assert!(bodies.is_empty());
}

#[test]
fn declared_scope_warns_without_blocking_and_survives_resume() {
    let dir = project();
    let path = dir.path();
    let mut request = task(path, "Implemente o valor em valor.txt");
    init_git(path);
    request.constraints.scope = vec!["src/auth".into()];
    let mut replies = vec![text("plano"), shell("echo 1 > valor.txt; exit 1"), done()];
    replies.extend(outage(4));
    let (stopped, bodies) = start(path, request, models(), replies, &mut |_| {});
    let stopped = stopped.unwrap();
    assert_eq!(stopped.task.status, TaskState::Validating);
    let output = bodies[2]["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "function_call_output")
        .unwrap()["output"]
        .as_str()
        .unwrap();
    let warning = output.lines().next().unwrap();
    assert!(
        warning.contains("valor.txt") && warning.contains("scope_needed"),
        "{output}"
    );
    assert!(output.contains("código de saída 1"), "{output}");
    for index in [0, 1, 3] {
        let seen = prompt(&bodies[index]);
        assert!(
            seen.contains("Escopo declarado") && seen.contains("src/auth"),
            "{seen}"
        );
    }
    let (summary, bodies) = resume(path, &stopped.task.id, vec![verdict(true, &[])]);
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(summary.task.constraints.scope, ["src/auth"]);
    let seen = prompt(&bodies[0]);
    assert!(
        seen.contains("fora do escopo declarado") && seen.contains("- valor.txt"),
        "{seen}"
    );
    assert!(seen.contains("não reprova por si só"));
    assert!(
        seen.contains("a exigência do pedido, sozinha, não a justifica"),
        "{seen}"
    );
    let warnings: Vec<_> = summary
        .warnings
        .iter()
        .filter(|warn| warn.contains("fora do escopo declarado"))
        .collect();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("valor.txt"));
    let repo = Repository::open(&database_path(path)).unwrap();
    let events = repo.list_events(&summary.task.id).unwrap();
    let violations: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "scope_violation")
        .collect();
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].data["files"], json!(["valor.txt"]));
}

#[test]
fn repeated_shell_edit_warns_again_but_a_neutral_command_does_not() {
    let dir = project();
    let path = dir.path();
    init_git(path);
    let mut request = task(path, "Grave valor.txt");
    request.constraints.scope = vec!["valor.txt".into()];
    let (summary, bodies) = start(
        path,
        request,
        models(),
        vec![
            text("plano"),
            write("valor.txt", "certo"),
            shell("echo primeira > indice.txt"),
            shell("echo segunda > indice.txt"),
            shell("echo neutro"),
            shell(if cfg!(windows) {
                "Remove-Item indice.txt"
            } else {
                "rm indice.txt"
            }),
            done(),
            verdict(true, &[]),
        ],
        &mut |_| {},
    );
    assert_eq!(summary.unwrap().task.status, TaskState::Completed);
    assert!(!path.join("indice.txt").exists());
    for (index, expected) in [(3, true), (4, true), (5, false), (6, false)] {
        let output = bodies[index]["input"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|item| item["type"] == "function_call_output")
            .unwrap()["output"]
            .as_str()
            .unwrap();
        assert_eq!(
            output
                .lines()
                .next()
                .unwrap()
                .contains("fora do escopo declarado: indice.txt"),
            expected,
            "{output}"
        );
    }
}

#[test]
fn a_paused_validator_resumes_without_the_executor() {
    let dir = project();
    let path = dir.path();
    node_suite(path, "console.log('suite ran');");
    let mut replies = vec![text("plano"), write("valor.txt", "1"), done()];
    replies.extend(outage(4));
    let (stopped, _) = run(path, replies);
    assert_eq!(stopped.task.status, TaskState::Validating);
    assert_eq!(count(path, "validation_rounds"), 0);
    let db = Connection::open(database_path(path)).unwrap();
    let chain = || {
        db.prepare("SELECT id, stage, status, attempt, replaces_id FROM subtasks WHERE task_id = ?1 ORDER BY id")
            .unwrap()
            .query_map([&stopped.task.id], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, i64>(3)?, row.get::<_, Option<i64>>(4)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let before = chain();
    assert_eq!(
        before
            .iter()
            .filter(|row| row.2 == "RUNNING")
            .map(|row| row.1.as_str())
            .collect::<Vec<_>>(),
        ["validate"]
    );
    let (summary, bodies) = resume(path, &stopped.task.id, vec![verdict(true, &[])]);
    let after = chain();
    assert!(
        after
            .iter()
            .all(|row| !matches!(row.2.as_str(), "PENDING" | "READY" | "RUNNING"))
    );
    for old in &before {
        assert!(
            after
                .iter()
                .any(|row| row.0 == old.0 && row.1 == old.1 && row.3 == old.3)
        );
    }
    let original = before
        .iter()
        .filter(|row| row.1 == "validate")
        .max_by_key(|row| row.3)
        .unwrap();
    let retried: Vec<_> = after
        .iter()
        .filter(|row| row.1 == "validate" && row.3 > original.3)
        .collect();
    assert_eq!(retried.len(), 1);
    assert_eq!(retried[0].3, original.3 + 1);
    assert_eq!(retried[0].4, Some(original.0));
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(summary.task.iteration, 1);
    assert_eq!(summary.report, "fiz");
    assert!(summary.changed_files.iter().eq(["valor.txt"]));
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["model"], "claude/default");
    // Base, antes da parada e de novo na retomada.
    assert_eq!(count(path, "test_runs"), 3);
}

#[test]
fn a_temporary_memory_index_created_during_execution_is_not_a_change() {
    let dir = project();
    let path = dir.path();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(path)
            .status()
            .unwrap()
            .success()
    );
    let memory = path.join(".orchestrator/memory");
    fs::create_dir_all(&memory).unwrap();
    let mut observed = false;
    let (summary, bodies) = start(
        path,
        task(path, "Grave o valor em valor.txt"),
        models(),
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
        &mut |line| {
            if line == "  write_file valor.txt" {
                observed = true;
                fs::write(memory.join(".index-x"), "temporário").unwrap();
                fs::write(path.join("notas.txt"), "alteração externa").unwrap();
            }
        },
    );
    assert!(observed);
    let summary = summary.unwrap();
    assert_eq!(summary.task.status, TaskState::Completed);
    assert!(
        summary.changed_files.iter().eq(["notas.txt", "valor.txt"]),
        "{:?}",
        summary.changed_files
    );
    let seen = prompt(bodies.last().unwrap());
    assert!(seen.contains("notas.txt"), "{seen}");
    assert!(!seen.contains(".index-"), "{seen}");
}

#[test]
fn runtime_learning_files_do_not_count_as_changes_before_or_after_resume() {
    let dir = project();
    let path = dir.path();
    let files = [
        ".orchestrator/memory/learnings/sidecar.md",
        ".orchestrator/memory/index.json",
        ".orchestrator/memory/.index-sidecar",
    ];
    let mut replies = vec![text("plano"), write("valor.txt", "1"), done()];
    replies.extend(outage(4));
    let mut wrote = false;
    let (result, _) = start(
        path,
        task(path, "Implemente o valor em valor.txt"),
        models(),
        replies,
        &mut |line| {
            if line == "executor: codex/default" && !wrote {
                for file in files {
                    let target = path.join(file);
                    fs::create_dir_all(target.parent().unwrap()).unwrap();
                    fs::write(target, "{}").unwrap();
                }
                wrote = true;
            }
        },
    );
    assert!(wrote);
    let stopped = result.unwrap();
    assert_eq!(stopped.task.status, TaskState::Validating);
    assert!(stopped.changed_files.iter().eq(["valor.txt"]));
    let (summary, bodies) = resume(path, &stopped.task.id, vec![verdict(true, &[])]);
    assert_eq!(summary.task.status, TaskState::Completed);
    assert!(summary.changed_files.iter().eq(["valor.txt"]));
    for file in files {
        assert!(!prompt(&bodies[0]).contains(file));
    }
}

#[test]
fn a_paused_validator_does_not_approve_unfinished_work() {
    let dir = project();
    let path = dir.path();
    let mut request = task(path, "Implemente o valor em valor.txt");
    request.constraints.maximum_iterations = 1;
    let mut replies = vec![
        text("plano"),
        write("valor.txt", "1"),
        report(
            "needs_decision",
            "metade",
            json!({"question": "MARCADOR_PRIVADO_DO_EXECUTOR"}),
        ),
    ];
    replies.extend(outage(4));
    let (result, _) = start(path, request, models(), replies, &mut |_| {});
    let id = result.unwrap().task.id;
    let (summary, _) = resume(path, &id, vec![verdict(true, &[])]);
    assert_eq!(summary.task.status, TaskState::Incomplete);
    let issues = summary.validation.unwrap().blocking_issues;
    assert!(issues.iter().any(|issue| issue.id == "AGENT-UNFINISHED"));
    let db = Connection::open(database_path(path)).unwrap();
    let stored: String = db
        .query_row(
            "SELECT content || meta_json FROM memories WHERE task_id = ?1 AND kind = 'learning'",
            [&id],
            |row| row.get(0),
        )
        .unwrap();
    let digest = summary.task.analysis.as_ref().unwrap()["session_digest"]
        .as_str()
        .unwrap();
    for value in [
        stored.as_str(),
        digest,
        &fs::read_to_string(path.join(orchestrator_runtime::learnings::relative_path(&id)))
            .unwrap(),
        &fs::read_to_string(path.join(".orchestrator/memory/index.json")).unwrap(),
    ] {
        assert!(!value.contains("MARCADOR_PRIVADO_DO_EXECUTOR"), "{value}");
    }
    assert!(stored.contains("AGENT-UNFINISHED"));
}

#[test]
fn the_task_deadline_includes_the_time_spent_before_the_pause() {
    let dir = project();
    let path = dir.path();
    let request = task(path, "Implemente o valor em valor.txt");
    let mut replies = vec![text("plano")];
    replies.extend(outage(4));
    // As esperas somam 1,4 s.
    let pause = Duration::from_millis(200);
    let (result, _) = start_with_pause(path, request, models(), replies, pause, &mut |_| {});
    let stopped = result.unwrap().task;
    let mut saved = Checkpoint::load(path, &stopped.id).unwrap().unwrap();
    assert!(saved.spent_seconds >= 1);
    saved.spent_seconds = stopped.constraints.maximum_duration_seconds as u64 - 30;
    saved.save(path, &stopped.id).unwrap();
    let (summary, _) = resume(path, &stopped.id, vec![]);
    assert_eq!(summary.task.status, TaskState::Incomplete);
    let reason = Some("maximum_duration_seconds");
    assert_eq!(summary.task.error.as_deref(), reason);
}

#[test]
fn a_paused_validator_resumes_with_only_the_time_it_needs() {
    let dir = project();
    let path = dir.path();
    let mut replies = vec![text("plano"), write("valor.txt", "1"), done()];
    replies.extend(outage(4));
    let stopped = run(path, replies).0.task;
    assert_eq!(stopped.status, TaskState::Validating);
    // Entre o mínimo do validador (60 s) e o de uma volta inteira (120 s).
    leave(path, &stopped, 90);
    let (summary, bodies) = resume(path, &stopped.id, vec![verdict(true, &[])]);
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["model"], "claude/default");
}

/// Deixa à tarefa parada só `seconds` de prazo.
fn leave(project: &Path, task: &TaskRecord, seconds: u64) {
    let mut saved = Checkpoint::load(project, &task.id).unwrap().unwrap();
    saved.spent_seconds = task.constraints.maximum_duration_seconds as u64 - seconds;
    saved.save(project, &task.id).unwrap();
}

/// Derruba a execução quando a linha `at` aparece, e deixa a trava como a queda deixaria.
fn crash(
    project: &Path,
    request: TaskRecord,
    replies: Vec<Reply>,
    at: &str,
    observe: &mut dyn FnMut(&str),
) {
    use std::panic::{AssertUnwindSafe, catch_unwind, panic_any};

    let id = request.id.clone();
    let crashed = catch_unwind(AssertUnwindSafe(|| {
        start(project, request, models(), replies, &mut |line| {
            observe(line);
            if line == at {
                panic_any("queda simulada");
            }
        })
    }))
    .unwrap_err();
    assert_eq!(crashed.downcast_ref::<&str>(), Some(&"queda simulada"));
    let runs = database_path(project).with_file_name("runs");
    fs::write(runs.join(format!("{id}.lock")), []).unwrap();
}

#[test]
fn a_crash_after_a_resume_does_not_return_the_time_spent() {
    let dir = project();
    let path = dir.path();
    let mut replies = vec![text("plano")];
    replies.extend(outage(4));
    let stopped = run(path, replies).0.task;
    leave(path, &stopped, 125);
    let repo = Repository::open(&database_path(path)).unwrap();
    let request = checkpoint::interrupted(&repo, path, &stopped.id).unwrap();
    // A execução retomada gasta 6 s e cai: sobra menos que os 120 s de uma volta.
    let replies = vec![write("valor.txt", "1"), done()];
    crash(path, request, replies, "[TESTING]", &mut |line| {
        if line == "executor: codex/default" {
            std::thread::sleep(Duration::from_secs(6));
        }
    });
    let (summary, bodies) = resume(path, &stopped.id, vec![]);
    assert_eq!(summary.task.status, TaskState::Incomplete);
    let reason = Some("maximum_duration_seconds");
    assert_eq!(summary.task.error.as_deref(), reason);
    assert!(bodies.is_empty());
}

#[test]
fn resuming_keeps_the_interrupted_internal_test_run_completed() {
    let dir = project();
    let path = dir.path();
    let request = task(path, "Implemente o valor em valor.txt");
    let id = request.id.clone();
    crash(
        path,
        request,
        vec![text("plano"), write("valor.txt", "1"), done()],
        "[TESTING]",
        &mut |_| {},
    );
    let (summary, _) = resume(path, &id, vec![done(), verdict(true, &[])]);
    assert_eq!(summary.task.status, TaskState::Completed);
    let db = Connection::open(database_path(path)).unwrap();
    let (status, finished): (String, Option<String>) = db.query_row(
        "SELECT a.status, a.finished_at FROM subtasks s JOIN agent_runs a ON a.id = s.agent_run_id WHERE s.task_id = ?1 AND s.stage = 'test' AND a.agent = 'runtime' ORDER BY s.attempt LIMIT 1",
        [&id], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(status, "completed");
    assert!(finished.is_some());
}

#[test]
fn resuming_without_time_closes_the_interrupted_model_as_failed() {
    use orchestrator_runtime::repository::Event;

    let dir = project();
    let path = dir.path();
    let request = task(path, "Implemente o valor em valor.txt");
    let id = request.id.clone();
    let limit = request.constraints.maximum_duration_seconds;
    crash(
        path,
        request,
        vec![text("plano"), write("valor.txt", "1")],
        "  write_file valor.txt",
        &mut |_| {},
    );
    let db_path = database_path(path);
    let mut repo = Repository::open(&db_path).unwrap();
    repo.add_event(
        &id,
        &Event::new("loop_progress", json!({"spent_s": limit - 30})),
    )
    .unwrap();
    let (summary, bodies) = resume(path, &id, vec![]);
    assert_eq!(summary.task.status, TaskState::Incomplete);
    assert!(bodies.is_empty());
    let db = Connection::open(db_path).unwrap();
    let (status, finished, reason): (String, Option<String>, String) = db.query_row(
        "SELECT status, finished_at, stderr FROM agent_runs WHERE task_id = ?1 AND role = 'executor' AND agent <> 'runtime' ORDER BY id LIMIT 1",
        [&id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).unwrap();
    assert_eq!(status, "failed");
    assert!(finished.is_some());
    assert!(reason.contains("antes de o agente terminar"), "{reason}");
    let meta: String = db
        .query_row(
            "SELECT meta_json FROM memories WHERE task_id = ?1 AND kind = 'learning'",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    let meta: Value = serde_json::from_str(&meta).unwrap();
    assert_eq!(meta["roles"]["executor"], "codex/default (falhou)");
}

#[test]
fn recovery_reports_scope_deviation_even_when_there_is_no_time_or_iteration_left() {
    for no_time in [false, true] {
        let dir = project();
        let path = dir.path();
        assert!(
            Command::new("git")
                .current_dir(path)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        let mut request = task(path, "Prepare a entrega dentro de src");
        request.constraints.scope = vec!["src".into()];
        request.constraints.maximum_iterations = 1;
        let id = request.id.clone();
        let at = "executor: codex/default";
        crash(path, request, vec![text("plano")], at, &mut |line| {
            // Simula uma escrita de shell que chegou ao disco antes do registro do diff.
            if line == at {
                fs::write(path.join("indice.txt"), "índice").unwrap();
            }
        });
        assert!(path.join("indice.txt").is_file());
        let mut saved = Checkpoint::load(path, &id).unwrap().unwrap();
        assert!(saved.outside_scope.is_empty());
        let repo = Repository::open(&database_path(path)).unwrap();
        let task = repo.require(&id).unwrap();
        if no_time {
            saved.spent_seconds = task.constraints.maximum_duration_seconds as u64 - 30;
        } else {
            saved.finished_iterations = Some(task.constraints.maximum_iterations);
        }
        saved.save(path, &id).unwrap();
        let (summary, bodies) = resume(path, &id, vec![]);
        assert!(bodies.is_empty());
        assert_eq!(summary.task.status, TaskState::Incomplete);
        assert_eq!(
            summary.task.error.as_deref(),
            Some(if no_time {
                "maximum_duration_seconds"
            } else {
                "maximum_iterations"
            })
        );
        let status = orchestrator_runtime::view::status(&repo, path, &id).unwrap();
        let warning = status["warnings"][0].as_str().unwrap();
        assert!(warning.contains("fora do escopo declarado") && warning.contains("indice.txt"));
        assert!(summary.warnings.contains(warning));
    }
}

#[test]
fn a_crash_counts_the_time_until_the_last_sign_of_life() {
    use orchestrator_runtime::repository::Event;

    let dir = project();
    let path = dir.path();
    let request = task(path, "Implemente o valor em valor.txt");
    let id = request.id.clone();
    let limit = request.constraints.maximum_duration_seconds;
    let at = "executor: codex/default";
    crash(path, request, vec![text("plano")], at, &mut |_| {});
    // Uma conversa longa: o ponto de retomada é antigo, o sinal de vida não.
    let mut repo = Repository::open(&database_path(path)).unwrap();
    let alive = Event::new("loop_progress", json!({"spent_s": limit - 30}));
    repo.add_event(&id, &alive).unwrap();
    let (summary, _) = resume(path, &id, vec![]);
    assert_eq!(summary.task.status, TaskState::Incomplete);
    let reason = Some("maximum_duration_seconds");
    assert_eq!(summary.task.error.as_deref(), reason);
}

#[test]
fn a_paused_task_holds_the_project_until_it_is_cancelled() {
    let dir = project();
    let path = dir.path();
    let mut replies = vec![text("plano")];
    replies.extend(outage(4));
    let (stopped, _) = run(path, replies);
    let mut repo = Repository::open(&database_path(path)).unwrap();
    let refused = repo.register(
        &task(path, "Outra tarefa"),
        orchestrator_runtime::repository::WhenBusy::Refuse,
    );
    assert!(matches!(refused, Err(Error::WorkspaceInterrupted { .. })));
    let cancelled = checkpoint::cancel(&mut repo, path, &stopped.task.id, "desisti").unwrap();
    assert_eq!(cancelled.status, TaskState::Cancelled);
    let runs = database_path(path).with_file_name("runs");
    assert_eq!(fs::read_dir(runs).unwrap().count(), 0);
    let replies = vec![
        text("plano"),
        write("valor.txt", "1"),
        done(),
        verdict(true, &[]),
    ];
    assert_eq!(run(path, replies).0.task.status, TaskState::Completed);
}

#[test]
fn an_interrupted_writer_continues_from_the_disk_before_any_check() {
    let dir = project();
    node_suite(dir.path(), "console.log('suite ran');");
    let (summary, bodies) = run(
        dir.path(),
        vec![
            text("plano"),
            write("parte.txt", "1"),
            error(502),
            error(502),
            error(502),
            error(502),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(summary.task.iteration, 1);
    assert_eq!(count(dir.path(), "test_runs"), 2);
    assert_eq!(count(dir.path(), "validation_rounds"), 1);
    assert!(!prompt(&bodies[1]).contains(CONTINUES));
    let again = prompt(&bodies[6]);
    assert!(again.contains("parte.txt"), "{again}");
    assert!(again.contains(CONTINUES), "{again}");
}

#[test]
fn a_long_list_of_changed_files_reaches_the_agent_whole() {
    let dir = project();
    let path = dir.path();
    let mut replies = vec![text("plano")];
    replies.extend(outage(4));
    let id = run(path, replies).0.task.id;
    // A tarefa já alterou mais arquivos do que cabem no pedido.
    let mut saved = Checkpoint::load(path, &id).unwrap().unwrap();
    let many = (0..250).map(|n| format!("a{n:03}.txt"));
    saved.changed.extend(many);
    saved.save(path, &id).unwrap();

    let list = format!(".orchestrator/data/runs/{id}.files.txt");
    let mut replies = vec![write("zz.txt", "1")];
    replies.extend(outage(1));
    replies.extend([
        calls(&[("read_file", json!({"path": list}))]),
        done(),
        verdict(true, &[]),
    ]);
    let (_, bodies) = resume(path, &id, replies);
    let again = prompt(&bodies[3]);
    assert!(again.contains(CONTINUES), "{again}");
    assert!(again.contains(&list), "{again}");
    // Fora do corte do pedido, mas na lista que o agente leu.
    assert!(!again.contains("zz.txt"), "{again}");
    let read = bodies[4]["input"].to_string();
    assert!(read.contains("zz.txt"), "{read}");
    assert!(!path.join(&list).exists());
}

#[test]
fn who_wrote_before_the_outage_cannot_validate() {
    let by_claude = || {
        let (status, mut body) = write("valor.txt", "1");
        body["model"] = json!("claude/default");
        (status, body)
    };
    let reason = Some("independent_validation_unavailable");

    let dir = project();
    let mut replies = vec![text("plano"), by_claude()];
    replies.extend(outage(1));
    replies.extend([done(), verdict(true, &[])]);
    let (summary, _) = run(dir.path(), replies);
    assert_eq!(summary.task.error.as_deref(), reason);

    let dir = project();
    let mut replies = vec![text("plano"), by_claude()];
    replies.extend(outage(4));
    let (stopped, _) = run(dir.path(), replies);
    let replies = vec![done(), verdict(true, &[])];
    let (summary, _) = resume(dir.path(), &stopped.task.id, replies);
    assert_eq!(summary.task.error.as_deref(), reason);
}

#[test]
fn writers_are_told_not_to_look_for_another_environment() {
    let dir = project();
    let (_, bodies) = run(
        dir.path(),
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(false, &["falta o 2"]),
            write("valor.txt", "2"),
            done(),
            verdict(true, &[]),
        ],
    );
    for index in [1, 4] {
        let asked = prompt(&bodies[index]);
        for rule in [
            "nada de WSL, contêineres ou instalação de ferramentas",
            "Informe no relato o que não pôde ser executado",
        ] {
            assert!(asked.contains(rule), "{asked}");
        }
    }
}

#[test]
fn rate_limits_and_gateway_errors_restart_the_executor() {
    for (status, attempts) in [(429, 6), (502, 4), (503, 6)] {
        let dir = project();
        let mut replies = vec![
            text("plano"),
            calls(&[("read_file", json!({"path": "README.md"}))]),
        ];
        replies.extend((0..attempts).map(|_| error(status)));
        replies.extend([write("valor.txt", "1"), done(), verdict(true, &[])]);
        let (summary, bodies) = run(dir.path(), replies);
        assert_eq!(summary.task.status, TaskState::Completed, "HTTP {status}");
        assert_eq!(summary.task.iteration, 1);
        assert_eq!(bodies[2]["input"].as_array().unwrap().len(), 3);
        assert_eq!(bodies[2 + attempts]["input"].as_array().unwrap().len(), 1);
        let events = repairs(dir.path(), &summary.task.id);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].role.as_deref(), Some("executor"));
        assert_eq!(events[0].data["error"], format!("HTTP {status}"));
    }
}

#[test]
fn the_validator_can_approve_after_a_restart_without_repeating_tests() {
    let dir = project();
    node_suite(dir.path(), "console.log('suite ran');");
    let (summary, bodies) = run(
        dir.path(),
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            error(504),
            error(504),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(summary.task.iteration, 1);
    assert!(summary.validation.unwrap().approved);
    assert_eq!(count(dir.path(), "test_runs"), 2);
    assert_eq!(count(dir.path(), "validation_rounds"), 1);
    assert_eq!(bodies[5]["input"].as_array().unwrap().len(), 1);
    let events = repairs(dir.path(), &summary.task.id);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].role.as_deref(), Some("validator"));
}

#[test]
fn cancellation_stops_the_restart_wait() {
    let dir = project();
    let path = dir.path();
    let request = task(path, "Implemente o valor em valor.txt");
    let id = request.id.clone();
    let database = database_path(path);
    let mut started = None;
    let (result, bodies) = std::thread::scope(|scope| {
        start_with_pause(
            path,
            request,
            models(),
            vec![text("plano"), error(504), error(504)],
            Duration::from_secs(30),
            &mut |line| {
                if line.contains("recomeço 1/3") {
                    started = Some(std::time::Instant::now());
                    scope.spawn(|| {
                        std::thread::sleep(Duration::from_millis(300));
                        Repository::open(&database)
                            .unwrap()
                            .cancel(&id, "desisti na espera")
                            .unwrap();
                    });
                }
            },
        )
    });
    let summary = result.unwrap();
    assert_eq!(summary.task.status, TaskState::Cancelled);
    assert_eq!(summary.task.error.as_deref(), Some("desisti na espera"));
    assert!(started.unwrap().elapsed() < Duration::from_secs(25));
    assert_eq!(bodies.len(), 3);
}

#[test]
fn the_task_deadline_stops_the_restart_wait() {
    let dir = project();
    let path = dir.path();
    let mut request = task(path, "Implemente o valor em valor.txt");
    // 48 s de folga sobre a reserva, para a máquina ocupada não os gastar antes da falha.
    request.constraints.maximum_duration_seconds = 168;
    let mut first_report = None;
    let (result, bodies) = start_with_pause(
        path,
        request,
        models(),
        vec![text("plano"), error(504), error(504)],
        Duration::from_millis(500),
        &mut |line| {
            let started = *first_report.get_or_insert_with(std::time::Instant::now);
            if line.contains("recomeço 1/3") {
                // Consome a folga restante sem contar duas vezes o tempo já gasto.
                std::thread::sleep(Duration::from_millis(47_750).saturating_sub(started.elapsed()));
            }
        },
    );
    let summary = result.unwrap();
    assert_eq!(summary.task.status, TaskState::Incomplete);
    assert_eq!(
        summary.task.error.as_deref(),
        Some("maximum_duration_seconds")
    );
    assert!(
        summary
            .warnings
            .iter()
            .any(|warning| warning.contains("Sem prazo"))
    );
    assert_eq!(repairs(path, &summary.task.id).len(), 1);
    assert_eq!(bodies.len(), 3);
}

#[test]
fn validator_rejects_the_provider_that_corrected_files_via_command() {
    let dir = project();
    let (status, mut correction) = calls(&[(
        "run_command",
        json!({"command": "node -e \"require('node:fs').writeFileSync('valor.txt', '2')\""}),
    )]);
    correction["model"] = json!("claude/default");
    let (summary, _) = run(
        dir.path(),
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(false, &["valor.txt deve conter 2"]),
            (status, correction),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("valor.txt")).unwrap(),
        "2"
    );
    assert_eq!(summary.task.status, TaskState::Incomplete);
    assert_eq!(
        summary.task.error.as_deref(),
        Some("independent_validation_unavailable")
    );
}

#[test]
fn work_nobody_validated_is_not_approved() {
    let dir = project();
    let replies = || vec![text("plano"), write("valor.txt", "1"), done()];
    let mut dead = replies();
    dead.push(error(500));
    let (summary, _) = run(dir.path(), dead);
    assert_eq!(summary.task.status, TaskState::Incomplete);
    let reason = Some("independent_validation_unavailable");
    assert_eq!(summary.task.error.as_deref(), reason);

    // O ai-host trocou o validador para o provedor que escreveu.
    let mut rerouted = replies();
    let (status, mut body) = verdict(true, &[]);
    body["model"] = json!("codex/default");
    rerouted.push((status, body));
    let (summary, _) = run(dir.path(), rerouted);
    assert_eq!(summary.task.status, TaskState::Incomplete);
    assert_eq!(summary.task.error.as_deref(), reason);
}

#[test]
fn asks_waits_and_resumes_with_the_answer() {
    let dir = project();
    let ask = json!({"question": "Qual moeda?", "options": ["real", "dólar"]});
    let (summary, _) = run(
        dir.path(),
        vec![text("plano"), report("needs_decision", "", ask)],
    );
    let mut waiting = summary.task;
    assert_eq!(waiting.status, TaskState::WaitingForUser);
    assert_eq!(waiting.iteration, 0);

    // Enquanto espera, o projeto continua ocupado.
    let other = task(dir.path(), "Outra tarefa qualquer");
    let (busy, _) = start(dir.path(), other, models(), vec![], &mut |_| {});
    assert!(matches!(busy, Err(Error::WorkspaceBusy { .. })));

    waiting.analysis.as_mut().unwrap()["user_message"] = json!("real");
    let replies = vec![
        text("plano"),
        write("valor.txt", "R$"),
        done(),
        verdict(true, &[]),
    ];
    let (result, bodies) = start(dir.path(), waiting, models(), replies, &mut |_| {});
    assert_eq!(result.unwrap().task.status, TaskState::Completed);
    assert!(prompt(&bodies[1]).contains("Pergunta: Qual moeda?\nResposta: real"));
}

#[test]
fn an_unfinished_plan_continues_without_spending_an_iteration() {
    let dir = project();
    let (summary, bodies) = run(
        dir.path(),
        vec![
            text("plano"),
            write("a.txt", "1"),
            report(
                "incomplete",
                "metade",
                json!({"remaining": ["criar b.txt"]}),
            ),
            write("b.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(summary.task.iteration, 1);
    assert!(summary.changed_files.iter().eq(["a.txt", "b.txt"]));
    assert!(prompt(&bodies[3]).contains("Falta:\n- criar b.txt"));
}

#[test]
fn a_pending_suite_does_not_continue_the_plan() {
    let dir = project();
    let (summary, bodies) = run(
        dir.path(),
        vec![
            text("plano"),
            write("a.txt", "1"),
            report(
                "incomplete",
                "pronto",
                json!({"unverified": ["npm test ainda precisa terminar"]}),
            ),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(bodies.len(), 4);
    assert!(summary.report.contains("npm test ainda precisa terminar"));
}

#[test]
fn a_continuation_that_changes_nothing_goes_to_the_checks() {
    let dir = project();
    let pending = || {
        report(
            "incomplete",
            "quase",
            json!({"remaining": ["npm test ainda precisa terminar"]}),
        )
    };
    let (summary, bodies) = run(
        dir.path(),
        vec![
            text("plano"),
            write("a.txt", "1"),
            pending(),
            pending(),
            verdict(true, &[]),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    // Uma continuação só; o que o agente diz faltar ainda reprova a primeira volta.
    assert_eq!(summary.task.iteration, 2);
    assert_eq!(bodies.len(), 7);
}

#[test]
fn continuing_a_plan_leaves_time_for_the_checks() {
    let dir = project();
    let path = dir.path();
    let mut request = task(path, "Implemente o valor em valor.txt");
    // Menos que os 1800 s de testar e validar.
    request.constraints.maximum_duration_seconds = 1500;
    request.constraints.maximum_iterations = 1;
    let replies = vec![
        text("plano"),
        write("a.txt", "1"),
        report(
            "incomplete",
            "metade",
            json!({"remaining": ["criar b.txt"]}),
        ),
        verdict(true, &[]),
    ];
    let (result, bodies) = start(path, request, models(), replies, &mut |_| {});
    assert_eq!(result.unwrap().task.status, TaskState::Incomplete);
    assert_eq!(bodies.len(), 4);
}

#[test]
fn a_suite_cut_by_the_deadline_is_not_a_correction() {
    let dir = project();
    let path = dir.path();
    // Trava só na primeira vez depois da alteração. O prazo tem folga para o `npm` de uma
    // máquina carregada, que leva 10 s para rodar um teste vazio.
    node_suite(
        path,
        "const fs = require('node:fs'); if (fs.existsSync('valor.txt') && !fs.existsSync('.orchestrator/cut')) { fs.writeFileSync('.orchestrator/cut', ''); setTimeout(() => {}, 120000); }",
    );
    let config = path.join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("policies.json"),
        r#"{"agent_timeout_by_role":{"tester":30}}"#,
    )
    .unwrap();
    let (summary, bodies) = run(
        path,
        vec![
            text("plano"),
            write("valor.txt", "1"),
            done(),
            verdict(false, &["falta validar a entrada"]),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    let asked = prompt(&bodies[4]);
    assert!(asked.contains("falta validar a entrada"), "{asked}");
    assert!(asked.contains("Cortadas pelo prazo"), "{asked}");
    assert!(!asked.contains("Suíte não concluída"), "{asked}");
}

#[test]
fn stops_at_the_limits() {
    let dir = project();
    let mut replies = vec![text("plano")];
    for problem in ["um problema", "outro problema", "mais um problema"] {
        replies.extend([
            write("valor.txt", problem),
            done(),
            verdict(false, &[problem]),
        ]);
    }
    let (summary, _) = run(dir.path(), replies);
    assert_eq!(summary.task.status, TaskState::Incomplete);
    assert_eq!(summary.task.error.as_deref(), Some("maximum_iterations"));

    // O mesmo problema duas vezes: insistir não vai resolver.
    let mut replies = vec![text("plano")];
    for value in ["1", "2"] {
        replies.extend([
            write("valor.txt", value),
            done(),
            verdict(false, &["igual"]),
        ]);
    }
    let (summary, _) = run(dir.path(), replies);
    assert_eq!(
        summary.task.error.as_deref(),
        Some("same_issue_repeat_limit")
    );
}

#[test]
fn a_false_premise_ends_without_a_score() {
    let dir = project();
    let (summary, _) = run(
        dir.path(),
        vec![
            text("plano"),
            report("premise_wrong", "já existe em a.rs:1", json!({})),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(summary.task.last_score, None);
    assert_eq!(summary.warnings.len(), 1);
}

#[test]
fn a_refused_token_fails_the_task_at_once() {
    let dir = project();
    let (summary, _) = run(dir.path(), vec![error(401)]);
    assert_eq!(summary.task.status, TaskState::Failed);
    let db = Connection::open(database_path(dir.path())).unwrap();
    let mut stmt = db
        .prepare("SELECT stage, status FROM subtasks WHERE task_id = ?1 ORDER BY position, id")
        .unwrap();
    let stages: Vec<(String, String)> = stmt
        .query_map([&summary.task.id], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(stages.len(), 6);
    assert_eq!(stages[0], ("analyze".into(), "DONE".into()));
    assert_eq!(stages[1], ("plan".into(), "FAILED".into()));
    assert!(stages[2..].iter().all(|(_, state)| state == "CANCELLED"));
    assert!(summary.task.error.unwrap().contains("401"));
}

#[test]
fn a_lost_plan_does_not_stop_the_work() {
    let dir = project();
    let (summary, _) = run(
        dir.path(),
        vec![
            error(500),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(summary.task.analysis.unwrap()["plan_refined"], false);
}

#[test]
fn a_non_object_planner_response_does_not_stop_the_work() {
    let dir = project();
    let (summary, _) = run(
        dir.path(),
        vec![
            (200, json!([])),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(summary.task.analysis.unwrap()["plan_refined"], false);
}

#[test]
fn a_cancelled_task_does_not_return_the_report_from_its_pause() {
    let dir = project();
    let ask = json!({"question": "Qual moeda?", "options": ["real", "dólar"]});
    let (summary, _) = run(
        dir.path(),
        vec![
            text("plano"),
            report("needs_decision", "relato da pausa", ask),
        ],
    );
    let id = &summary.task.id;
    let mut repo = Repository::open(&database_path(dir.path())).unwrap();
    let waiting = orchestrator_runtime::view::result(&repo, id).unwrap();
    assert_eq!(waiting["report"], "relato da pausa");
    repo.cancel(id, "desisti").unwrap();
    let cancelled = orchestrator_runtime::view::result(&repo, id).unwrap();
    assert_eq!(cancelled["status"], "CANCELLED");
    assert!(cancelled.get("report").is_none(), "{cancelled}");
}

#[test]
fn malformed_model_answers_do_not_lose_the_conversation() {
    let dir = project();
    let bad = || error(502);
    let replies = vec![
        text("plano"),
        write("valor.txt", "1"),
        bad(),
        bad(),
        done(),
        verdict(true, &[]),
    ];
    let (summary, bodies) = run(dir.path(), replies);
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(bodies[2], bodies[4]);
}

#[test]
fn the_executor_recovers_from_context_overflow_in_the_same_attempt() {
    let dir = project();
    fs::write(dir.path().join("large.txt"), "x".repeat(48 * 1024)).unwrap();
    let read = calls(&[("read_file", json!({"path": "large.txt"}))]);
    let mut second_read = read.clone();
    second_read.1["output"][0]["id"] = json!("fc_second_read");
    second_read.1["output"][0]["call_id"] = json!("call_second_read");
    let (summary, bodies) = run(
        dir.path(),
        vec![
            text("plano"),
            read,
            second_read,
            (
                400,
                json!({"error": {"code": "context_length_exceeded", "message": "cheio"}}),
            ),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(summary.task.iteration, 1);
    assert_eq!(prompt(&bodies[3]), prompt(&bodies[4]));
    assert!(bodies[4].to_string().len() < bodies[3].to_string().len());
    let repo = Repository::open(&database_path(dir.path())).unwrap();
    let starts = repo
        .list_events(&summary.task.id)
        .unwrap()
        .into_iter()
        .filter(|event| event.kind == "agent_started" && event.role.as_deref() == Some("executor"))
        .count();
    assert_eq!(starts, 1);
}

/// Com pouco prazo, quem escreve não pode gastar o de testar e validar.
#[test]
fn the_executor_leaves_time_for_the_checks() {
    let dir = project();
    let mut task = task(dir.path(), "Implemente o valor em valor.txt");
    task.constraints.maximum_duration_seconds = 1000;
    let id = task.id.clone();
    let replies = vec![
        text("plano"),
        write("valor.txt", "1"),
        done(),
        verdict(true, &[]),
    ];
    let (result, bodies) = start(dir.path(), task, models(), replies, &mut |_| {});
    assert_eq!(result.unwrap().task.status, TaskState::Completed);
    let repo = Repository::open(&database_path(dir.path())).unwrap();
    let limits: Vec<u64> = repo
        .list_events(&id)
        .unwrap()
        .iter()
        .filter(|e| e.kind == "agent_started")
        .map(|e| e.data["timeout_s"].as_u64().unwrap())
        .collect();
    assert_eq!(limits[0], 900);
    assert!((450..=500).contains(&limits[1]), "{limits:?}");
    assert!(limits[2] > 900, "{limits:?}");
    assert!(prompt(&bodies[1]).contains("Prazo: 9 min"));
}

#[test]
fn a_cancel_from_another_process_stops_the_agent() {
    let dir = project();
    let task = task(dir.path(), "Implemente o valor em valor.txt");
    let id = task.id.clone();
    let database = database_path(dir.path());
    let mut cancel = |line: &str| {
        if line.contains("write_file") {
            let mut other = Repository::open(&database).unwrap();
            other.cancel(&id, "desisti").unwrap();
        }
    };
    let replies = vec![text("plano"), write("valor.txt", "1")];
    let (result, _) = start(dir.path(), task, models(), replies, &mut cancel);
    let task = result.unwrap().task;
    assert_eq!(task.status, TaskState::Cancelled);
    assert_eq!(task.error.as_deref(), Some("desisti"));
}

#[test]
fn nobody_validates_their_own_work() {
    let dir = project();
    let same = Models {
        validator: "codex/outro".into(),
        ..models()
    };
    let task = task(dir.path(), "Implemente o valor em valor.txt");
    let (result, bodies) = start(dir.path(), task, same, vec![], &mut |_| {});
    assert!(matches!(result, Err(Error::Usage(_))));
    assert!(bodies.is_empty());
    assert_eq!(count(dir.path(), "tasks"), 0);
}

/// Duas pastas com o mesmo defeito numa rodada só não são insistência no erro.
#[cfg(unix)]
#[test]
fn equal_failures_in_two_folders_still_get_a_correction() {
    let dir = project();
    for name in ["a", "b"] {
        fs::create_dir(dir.path().join(name)).unwrap();
        let rule = "test:\n\t@test ! -f ../quebrado\n";
        fs::write(dir.path().join(name).join("Makefile"), rule).unwrap();
    }
    let twice = &["igual", "igual"];
    let fix = json!({"command": "rm quebrado"});
    let (summary, bodies) = run(
        dir.path(),
        vec![
            text("plano"),
            write("quebrado", ""),
            done(),
            verdict(false, twice),
            calls(&[("run_command", fix)]),
            write("valor.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
    );
    assert_eq!(summary.task.status, TaskState::Completed);
    let correction = prompt(&bodies[4]);
    assert!(correction.contains("make test em a"), "{correction}");
    assert!(correction.contains("make test em b"), "{correction}");
}

/// O caso deste repositório: a raiz tem uma suíte e as subpastas têm outras.
#[cfg(unix)]
#[test]
fn a_touched_subfolder_is_tested_even_when_the_root_has_a_suite() {
    let dir = project();
    fs::write(
        dir.path().join("package.json"),
        r#"{"scripts": {"test": "true"}}"#,
    )
    .unwrap();
    for name in ["motor", "outra"] {
        fs::create_dir(dir.path().join(name)).unwrap();
        fs::write(dir.path().join(name).join("Makefile"), "test:\n\t@true\n").unwrap();
    }
    let (summary, _) = run(
        dir.path(),
        vec![
            text("plano"),
            write("motor/x.txt", "1"),
            done(),
            verdict(true, &[]),
        ],
    );
    let ran: Vec<_> = summary
        .tests
        .iter()
        .map(|t| (t.label(), t.status))
        .collect();
    // Sem dependências declaradas, a falta de node_modules não impede o `npm test`.
    assert_eq!(
        ran,
        [
            ("npm test".into(), "passed"),
            ("make test em motor".into(), "passed")
        ]
    );
    assert_eq!(count(dir.path(), "test_runs"), 3 + 2);
}

/// O planejador e as suítes de antes da tarefa andam juntos; um erro fatal para os dois.
#[cfg(unix)]
#[test]
fn a_fatal_error_stops_the_running_suites() {
    let dir = project();
    fs::write(dir.path().join("Makefile"), "test:\n\t@sleep 30\n").unwrap();
    let started = std::time::Instant::now();
    let (summary, _) = run(dir.path(), vec![error(401)]);
    assert_eq!(summary.task.status, TaskState::Failed);
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_dead_owner_does_not_hold_the_project_forever() {
    let dir = project();
    let database = database_path(dir.path());
    let mut lost = task(dir.path(), "Tarefa cujo processo morreu");
    let mut repo = Repository::open(&database).unwrap();
    repo.admit(&mut lost, TransitionNote::new("início"))
        .unwrap();

    let other = task(dir.path(), "Implemente o valor em valor.txt");
    let (busy, _) = start(dir.path(), other, models(), vec![], &mut |_| {});
    assert!(matches!(busy, Err(Error::WorkspaceBusy { .. })));

    let old = "UPDATE task_events SET timestamp = '2020-01-01T00:00:00+00:00'";
    Connection::open(&database)
        .unwrap()
        .execute(old, [])
        .unwrap();
    let replies = vec![
        text("plano"),
        write("valor.txt", "1"),
        done(),
        verdict(true, &[]),
    ];
    let (summary, _) = run(dir.path(), replies);
    assert_eq!(summary.task.status, TaskState::Completed);
    assert_eq!(repo.require(&lost.id).unwrap().status, TaskState::Cancelled);
}
