//! O laço contra um ai-host de mentira, que segue o contrato de `/v1/responses`.

use orchestrator_runtime::{
    Error,
    agent::{self, Job, Outcome, Role},
    ai_host::AiHost,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    thread::JoinHandle,
    time::Duration,
};

/// Responde na ordem e devolve os corpos recebidos.
fn serve(replies: Vec<(u16, Value)>) -> (String, JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let mut bodies = vec![];
        for (status, reply) in replies {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let (mut length, mut authorized) = (0, false);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim(), "POST /v1/responses HTTP/1.1");
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                let lower = line.trim().to_lowercase();
                if lower.is_empty() {
                    break;
                }
                if let Some(v) = lower.strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
                authorized |= lower == "authorization: bearer segredo";
            }
            assert!(authorized);
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            bodies.push(serde_json::from_slice(&body).unwrap());
            let reply = reply.to_string();
            write!(
                reader.get_mut(),
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        }
        bodies
    });
    (url, server)
}

fn calls(list: &[(&str, Value)]) -> (u16, Value) {
    let output: Vec<Value> = list
        .iter()
        .enumerate()
        .map(|(i, (name, args))| {
            json!({"type": "function_call", "status": "completed", "id": format!("fc_{name}_{i}"),
                "call_id": format!("call_{name}_{i}"), "name": name, "arguments": args.to_string()})
        })
        .collect();
    (200, json!({"status": "completed", "output": output}))
}

fn text(content: &str) -> (u16, Value) {
    (
        200,
        json!({"status": "completed", "output": [{"type": "message", "role": "assistant",
            "content": [{"type": "output_text", "text": content}]}]}),
    )
}

fn run(
    project: &Path,
    role: Role,
    replies: Vec<(u16, Value)>,
) -> (Result<Outcome, Error>, Vec<Value>) {
    let (url, server) = serve(replies);
    let host = AiHost::new(&url, "segredo", None, Duration::from_secs(10)).unwrap();
    let job = Job {
        role,
        model: "codex/default",
        prompt: "ajuste",
        project,
        timeout: Duration::from_secs(60),
        max_rounds: 5,
    };
    let result = agent::run(&host, &job, &mut |_, _| {});
    (result, server.join().unwrap())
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
fn token_never_travels_in_clear_text() {
    let new = |url| AiHost::new(url, "t", None, Duration::from_secs(1));
    assert!(new("http://exemplo.com/v1").is_err());
    assert!(new("http://localhost.exemplo.com/v1").is_err());
    assert!(new("http://localhost@exemplo.com/v1").is_err());
    assert!(new("http://localhost:8080/v1").is_ok());
    assert!(new("https://exemplo.com/v1").is_ok());
}
