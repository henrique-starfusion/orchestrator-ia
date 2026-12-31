//! O laço contra um ai-host de mentira, que segue o contrato de `/v1/responses`.

mod common;

use common::{Server, calls, text};
use orchestrator_runtime::{
    Error,
    agent::{self, Job, Outcome, Role},
    ai_host::AiHost,
};
use serde_json::{Value, json};
use std::{fs, path::Path, time::Duration};

fn run(
    project: &Path,
    role: Role,
    replies: Vec<(u16, Value)>,
) -> (Result<Outcome, Error>, Vec<Value>) {
    run_with_rounds(project, role, replies, 5)
}

fn run_with_rounds(
    project: &Path,
    role: Role,
    replies: Vec<(u16, Value)>,
    max_rounds: usize,
) -> (Result<Outcome, Error>, Vec<Value>) {
    let server = Server::start(replies);
    let host = AiHost::new(&server.url, "segredo", None, Duration::from_secs(10)).unwrap();
    let job = Job {
        guidance: None,
        role,
        model: "codex/default",
        prompt: "ajuste",
        project,
        scope: &[],
        timeout: Duration::from_secs(60),
        max_rounds,
        format: None,
    };
    let result = agent::run(&host, &job, &mut |_, _| Ok(()));
    (result, server.finish())
}

fn result_of(body: &Value, call_id: &str) -> String {
    body["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["type"] == "function_call_output" && i["call_id"] == call_id)
        .unwrap_or_else(|| panic!("sem resultado de {call_id}"))["output"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn cancellation_during_host_backoff_prevents_another_request() {
    use orchestrator_runtime::agent::Activity;

    let dir = tempfile::tempdir().unwrap();
    let server = Server::start(vec![(504, json!({"error": {"message": "temporário"}}))]);
    let host = AiHost::new(
        &server.url,
        concat!("seg", "redo"),
        None,
        Duration::from_secs(10),
    )
    .unwrap();
    let job = Job {
        guidance: None,
        role: Role::Planner,
        model: "codex/default",
        prompt: "Revise o catálogo",
        project: dir.path(),
        scope: &[],
        timeout: Duration::from_secs(60),
        max_rounds: 5,
        format: None,
    };
    let mut announced = false;
    let mut polls = 0;
    let result = agent::attempt(&host, &job, &mut |activity| {
        match activity {
            Activity::Retry(_) => announced = true,
            Activity::RetryWait => {
                assert!(announced);
                polls += 1;
                if polls == 2 {
                    return Err(Error::CancelRequested);
                }
            }
            _ => {}
        }
        Ok(())
    })
    .unwrap();
    assert!(matches!(result.result, Err(Error::CancelRequested)));
    let bodies = server.finish();
    assert_eq!(bodies.len(), 1);
    assert!(bodies[0]["input"].to_string().contains("Revise o catálogo"));
}

#[test]
fn edits_locally_and_reports_what_changed() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.txt"), "um\r\ndois\r\ntres\r\n").unwrap();
    let (result, bodies) = run(
        dir.path(),
        Role::Executor,
        vec![
            (
                429,
                json!({"error": {"code": "rate_limit_exceeded", "message": "cheio"}}),
            ),
            calls(&[
                ("read_file", json!({"path": "a.txt"})),
                (
                    "replace_in_file",
                    json!({"path": "a.txt", "old_text": "um\ndois", "new_text": "1\n2"}),
                ),
                ("write_file", json!({"path": "novo/b.txt", "content": "b"})),
                ("run_command", json!({"command": "echo oi"})),
                ("search", json!({"pattern": "^tr.s$"})),
            ]),
            text("pronto"),
        ],
    );
    let outcome = result.unwrap();
    assert_eq!(outcome.text, "pronto");
    assert_eq!((outcome.rounds, outcome.tool_calls), (2, 5));
    assert!(outcome.changed_files.iter().eq(["a.txt", "novo/b.txt"]));
    assert_eq!(
        fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "1\r\n2\r\ntres\r\n"
    );
    let last = &bodies[2];
    assert_eq!(
        result_of(last, "call_read_file_0"),
        "1\tum\n2\tdois\n3\ttres\n"
    );
    assert!(result_of(last, "call_run_command_3").contains("oi"));
    assert_eq!(result_of(last, "call_search_4"), "a.txt:3: tres\n");
    // O pedido e todas as chamadas vêm antes dos resultados, como o ai-host exige.
    let kinds: Vec<_> = last["input"].as_array().unwrap()[1..]
        .iter()
        .map(|i| i["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [["function_call"; 5], ["function_call_output"; 5]].concat()
    );
}

#[test]
fn readers_get_no_writing_tools() {
    let dir = tempfile::tempdir().unwrap();
    let (result, bodies) = run(
        dir.path(),
        Role::Validator,
        vec![
            calls(&[
                ("write_file", json!({"path": "x", "content": "x"})),
                ("run_command", json!({"command": "echo x > x"})),
            ]),
            text("ok"),
        ],
    );
    result.unwrap();
    let names: Vec<_> = bodies[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["read_file", "list_files", "search"]);
    assert!(result_of(&bodies[1], "call_write_file_0").starts_with("ERRO"));
    assert!(!dir.path().join("x").exists());
}

#[test]
fn file_tools_stay_inside_the_project() {
    let outer = tempfile::tempdir().unwrap();
    let project = outer.path().join("projeto");
    fs::create_dir_all(project.join(".git")).unwrap();
    fs::write(outer.path().join("segredo.txt"), "s").unwrap();
    #[cfg_attr(windows, allow(unused_mut))]
    let mut attempts = vec![
        ("read_file", json!({"path": "../segredo.txt"})),
        (
            "read_file",
            json!({"path": outer.path().join("segredo.txt")}),
        ),
        (
            "write_file",
            json!({"path": "a/../../fora.txt", "content": "x"}),
        ),
        (
            "write_file",
            json!({"path": ".git/hooks/pre-commit", "content": "x"}),
        ),
        (
            "write_file",
            json!({"path": ".orchestrator/data/orchestrator.db", "content": "x"}),
        ),
    ];
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(outer.path(), project.join("link")).unwrap();
        symlink(outer.path().join("ainda-nao"), project.join("quebrado")).unwrap();
        attempts.push(("read_file", json!({"path": "link/segredo.txt"})));
        attempts.push((
            "write_file",
            json!({"path": "link/fora.txt", "content": "x"}),
        ));
        attempts.push(("write_file", json!({"path": "quebrado", "content": "x"})));
    }
    let (result, bodies) = run(
        &project,
        Role::Executor,
        vec![calls(&attempts), text("fim")],
    );
    assert!(result.unwrap().changed_files.is_empty());
    for (i, (name, args)) in attempts.iter().enumerate() {
        let output = result_of(&bodies[1], &format!("call_{name}_{i}"));
        assert!(output.starts_with("ERRO"), "{name} {args}: {output}");
    }
    assert!(!outer.path().join("fora.txt").exists());
    assert!(!outer.path().join("ainda-nao").exists());
}

#[test]
fn a_command_past_its_limit_is_killed_with_its_children() {
    if cfg!(windows) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let command = "(sleep 3; touch vivo) & sleep 30";
    let (result, bodies) = run(
        dir.path(),
        Role::Executor,
        vec![
            calls(&[(
                "run_command",
                json!({"command": command, "timeout_seconds": 1}),
            )]),
            text("fim"),
        ],
    );
    result.unwrap();
    assert!(result_of(&bodies[1], "call_run_command_0").contains("encerrado após 1 s"));
    std::thread::sleep(Duration::from_secs(3));
    assert!(!dir.path().join("vivo").exists());
}

#[test]
fn rejected_token_fails_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let denied = json!({"error": {"code": "unauthorized", "message": "negado"}});
    let (result, bodies) = run(dir.path(), Role::Executor, vec![(401, denied)]);
    assert!(result.unwrap_err().to_string().contains("401"));
    assert_eq!(bodies.len(), 1);
}

#[test]
fn stops_when_the_model_never_concludes() {
    let dir = tempfile::tempdir().unwrap();
    let (result, _) = run(
        dir.path(),
        Role::Planner,
        vec![calls(&[("list_files", json!({}))]); 5],
    );
    assert!(matches!(result, Err(Error::TooManyRounds(5))));
}

#[test]
fn sixty_rounds_measure_request_bytes() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("large.txt"),
        format!("{}\n", "x".repeat(48 * 1024)),
    )
    .unwrap();
    let mut replies: Vec<_> = (1..60)
        .map(|round| {
            let (status, mut reply) = calls(&[("read_file", json!({"path": "large.txt"}))]);
            reply["output"][0]["id"] = json!(format!("fc_read_{round}"));
            reply["output"][0]["call_id"] = json!(format!("read_{round}"));
            (status, reply)
        })
        .collect();
    replies.push(text("fim"));
    let (result, bodies) = run_with_rounds(dir.path(), Role::Planner, replies, 60);
    assert_eq!(result.unwrap().rounds, 60);
    assert_eq!(bodies.len(), 60);
    let mut full_input = vec![bodies[0]["input"][0].clone()];
    assert_eq!(full_input[0], json!({"role": "user", "content": "ajuste"}));
    let mut before = 0;
    let mut after = 0;
    let mut reductions = 0;
    let mut stable_rounds = 0;
    for (round, body) in bodies.iter().enumerate() {
        let input = body["input"].as_array().unwrap();
        assert!(body["input"].to_string().len() <= 384 * 1024);
        assert_eq!(input[0], full_input[0]);
        if round > 0 {
            let previous = bodies[round - 1]["input"].as_array().unwrap();
            if input.starts_with(previous) {
                stable_rounds += 1;
            } else {
                assert!(stable_rounds >= 2, "reduções sem folga na rodada {round}");
                stable_rounds = 0;
                reductions += 1;
            }
            let latest = &input[input.len() - 2..];
            assert_eq!(latest[0]["call_id"], format!("read_{round}"));
            assert_eq!(latest[1]["output"], bodies[1]["input"][2]["output"]);
            full_input.extend_from_slice(latest);
        }
        assert_eq!(input.len(), full_input.len());
        let (pairs, remainder) = input[1..].as_chunks::<2>();
        let (original_pairs, original_remainder) = full_input[1..].as_chunks::<2>();
        assert!(remainder.is_empty() && original_remainder.is_empty());
        for (pair, original) in pairs.iter().zip(original_pairs) {
            assert_eq!(pair[0], original[0]);
            assert_eq!(pair[1]["type"], "function_call_output");
            assert_eq!(pair[1]["call_id"], pair[0]["call_id"]);
            if pair[1] != original[1] {
                let note = pair[1]["output"].as_str().unwrap();
                assert!(note.contains("read_file") && note.contains("large.txt"));
                assert!(note.contains("pode ser refeita"));
            }
        }
        after += body.to_string().len();
        let mut full_body = body.clone();
        full_body["input"] = json!(full_input);
        before += full_body.to_string().len();
    }
    assert!((1..20).contains(&reductions));
    assert!(after < before / 2);
    println!("60 rodadas: {before} bytes sem redução, {after} bytes enviados");
}

fn context_overflow(message: &str) -> (u16, Value) {
    (
        400,
        json!({"error": {"code": "context_length_exceeded", "message": message}}),
    )
}

#[test]
fn retries_context_overflow_with_a_smaller_body() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("large.txt"), "x".repeat(48 * 1024)).unwrap();
    let read = calls(&[("read_file", json!({"path": "large.txt"}))]);
    let (result, bodies) = run(
        dir.path(),
        Role::Planner,
        vec![read.clone(), read, context_overflow("cheio"), text("fim")],
    );
    let outcome = result.unwrap();
    assert_eq!((outcome.rounds, outcome.tool_calls), (3, 2));
    assert_eq!(outcome.text, "fim");
    assert_eq!(bodies.len(), 4);
    assert!(bodies[3].to_string().len() < bodies[2].to_string().len());
    assert_eq!(bodies[3]["input"][4], bodies[2]["input"][4]);
}

#[test]
fn context_overflow_stops_after_three_retries() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("large.txt"), "x".repeat(48 * 1024)).unwrap();
    let read = calls(&[("read_file", json!({"path": "large.txt"}))]);
    // Uma saída curta no fim permite reduzir três vezes sem descartar a saída mais recente.
    let mut replies = vec![read; 7];
    replies.push(calls(&[("list_files", json!({}))]));
    replies.extend([
        context_overflow("primeiro"),
        context_overflow("segundo"),
        context_overflow("terceiro"),
        context_overflow("quarto"),
    ]);
    let (result, bodies) = run_with_rounds(dir.path(), Role::Planner, replies, 9);
    assert!(result.unwrap_err().to_string().contains("primeiro"));
    assert_eq!(bodies.len(), 12);
    assert!(
        bodies[8..]
            .windows(2)
            .all(|pair| pair[1].to_string().len() < pair[0].to_string().len())
    );
}

#[test]
fn old_large_write_arguments_fit_the_conversation_budget() {
    let dir = tempfile::tempdir().unwrap();
    let content = "x".repeat(40 * 1024);
    let mut replies: Vec<_> = (1..=12)
        .map(|round| {
            let (status, mut reply) = calls(&[(
                "write_file",
                json!({"path": format!("file_{round}.txt"), "content": content}),
            )]);
            reply["output"][0]["id"] = json!(format!("fc_write_{round}"));
            reply["output"][0]["call_id"] = json!(format!("write_{round}"));
            (status, reply)
        })
        .collect();
    replies.push(text("fim"));
    let (result, bodies) = run_with_rounds(dir.path(), Role::Executor, replies, 13);
    assert_eq!(result.unwrap().tool_calls, 12);
    let mut compacted = false;
    for body in &bodies[1..] {
        assert!(body["input"].to_string().len() <= 384 * 1024);
        let input = body["input"].as_array().unwrap();
        let (pairs, remainder) = input[1..].as_chunks::<2>();
        assert!(remainder.is_empty());
        for (index, pair) in pairs.iter().enumerate() {
            let args: Value = serde_json::from_str(pair[0]["arguments"].as_str().unwrap()).unwrap();
            assert_eq!(pair[0]["call_id"], pair[1]["call_id"]);
            if index + 1 == pairs.len() {
                assert_eq!(args["content"], content);
            } else {
                compacted |= args["content"] != content;
            }
        }
    }
    assert!(compacted);
}

#[test]
fn context_overflow_does_not_resend_an_unchanged_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let (result, bodies) = run(dir.path(), Role::Planner, vec![context_overflow("cheio")]);
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("context_length_exceeded")
    );
    assert_eq!(bodies.len(), 1);
}

#[test]
fn context_overflow_retry_uses_the_remaining_agent_deadline() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("large.txt"), "x".repeat(48 * 1024)).unwrap();
    let read = calls(&[("read_file", json!({"path": "large.txt"}))]);
    let server = Server::holding(
        vec![read.clone(), read, context_overflow("cheio"), text("fim")],
        3,
    );
    let host = AiHost::new(&server.url, "segredo", None, Duration::from_secs(10)).unwrap();
    let job = Job {
        guidance: None,
        role: Role::Planner,
        model: "codex/default",
        prompt: "ajuste",
        project: dir.path(),
        scope: &[],
        timeout: Duration::from_secs(3),
        max_rounds: 3,
        format: None,
    };
    let result = agent::run(&host, &job, &mut |_, _| Ok(()));
    server.release();
    assert!(matches!(result, Err(Error::AgentDeadline(3))));
    assert_eq!(server.finish().len(), 4);
}

#[test]
fn token_never_travels_in_clear_text() {
    let new = |url| AiHost::new(url, "t", None, Duration::from_secs(1));
    assert!(new("http://exemplo.com/v1").is_err());
    assert!(new("http://localhost.exemplo.com/v1").is_err());
    assert!(new("http://localhost@exemplo.com/v1").is_err());
    assert!(new("http://localhost:8080/v1").is_ok());
    assert!(new("https://exemplo.com/v1").is_ok());
}
