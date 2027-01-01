#[allow(dead_code)]
mod common;

use serde_json::Value;
use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

struct Engine(Child, Option<tempfile::NamedTempFile>, Vec<String>);

impl Engine {
    fn spawn(command: &mut Command) -> Self {
        let stderr = tempfile::NamedTempFile::new().unwrap();
        let child = command.stderr(stderr.reopen().unwrap()).spawn().unwrap();
        Self(child, Some(stderr), Vec::new())
    }

    fn remember_token(&mut self, credential: &Value) {
        if let Some(token) = credential["token"]
            .as_str()
            .filter(|token| !token.is_empty())
        {
            self.2.push(token.to_owned());
        }
    }

    fn stderr(&self) -> String {
        let file = self.1.as_ref().expect("stderr capture configured");
        String::from_utf8_lossy(&fs::read(file.path()).unwrap()).into_owned()
    }

    fn wait_success(&mut self, timeout: Duration, context: &str) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let status = loop {
            match self.0.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(status)) => break status.to_string(),
                Ok(None) if Instant::now() < deadline => sleep(Duration::from_millis(20)),
                Ok(None) => break "timeout (process has not exited)".to_owned(),
                Err(error) => break error.to_string(),
            }
        };
        let mut diagnostic = format!("{context}: {status}\nstderr:\n{}", self.stderr());
        for token in &self.2 {
            diagnostic = diagnostic.replace(token, "***");
        }
        Err(diagnostic)
    }
}

fn wait_success(engine: &mut Engine, seconds: u64, context: &str) {
    if let Err(error) = engine.wait_success(Duration::from_secs(seconds), context) {
        panic!("{error}");
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn engine_exit_diagnostic_includes_exit_code_and_redacted_stderr() {
    let fixture = tempfile::NamedTempFile::new().unwrap();
    let secret = fixture.path().file_name().unwrap().to_str().unwrap();
    let mut engine = Engine::spawn(
        Command::new("node")
            .args(["-e", "process.stderr.write('diagnostico: ' + process.env.TEST_VALUE + '\\n' + 'x'.repeat(256 * 1024), () => process.exit(17))"])
            .env("TEST_VALUE", secret),
    );
    engine.remember_token(&serde_json::json!({"token": secret}));
    let result = engine
        .wait_success(Duration::from_secs(30), "falha simulada")
        .unwrap_err();
    assert!(result.contains("17"));
    assert!(result.contains("diagnostico: ***"));
    assert!(!result.contains(secret));
}

#[test]
fn engine_handshake_and_controlled_shutdown() {
    let project = tempfile::tempdir().unwrap();
    let runtime = project.path().join(".orchestrator/runtime");
    fs::create_dir_all(&runtime).unwrap();
    let mut engine = Engine::spawn(
        Command::new(env!("CARGO_BIN_EXE_orchestrator-runtime-rs"))
            .current_dir(project.path())
            .args(["server", "--port", "0", "--workspace"])
            .arg(project.path())
            .stdout(Stdio::piped()),
    );
    let workspace_file = runtime.join("engine-server.json");
    let control = runtime.join("engine-server-control.json");
    let deadline = Instant::now() + Duration::from_secs(60);
    let registration: Value = loop {
        if workspace_file.is_file() {
            break serde_json::from_slice(
                &fs::read(&control).expect("controle publicado antes do workspace"),
            )
            .unwrap();
        }
        assert!(
            engine.0.try_wait().unwrap().is_none(),
            "o Engine Server saiu antes de publicar o endereço"
        );
        assert!(
            Instant::now() < deadline,
            "o Engine Server não publicou o endereço"
        );
        sleep(Duration::from_millis(20));
    };
    let authority = registration["endpoint"]
        .as_str()
        .unwrap()
        .strip_prefix("http://")
        .unwrap();
    let request = |line: &str, headers: &str| {
        let mut stream = TcpStream::connect(authority).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        write!(
            stream,
            "{line} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n{headers}\r\n"
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    };
    let response = request("GET /v1/engine", "");
    assert_eq!(response.split_whitespace().nth(1), Some("200"));
    let body: Value = serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
    let capabilities = body["handshake"]["capabilities"].as_array().unwrap();
    assert!(capabilities.iter().any(|value| value == "http"));
    assert!(capabilities.iter().any(|value| value == "tasks"));
    assert!(!capabilities.iter().any(|value| value == "global_limit"));
    assert!(capabilities.iter().any(|value| value == "websocket"));
    assert!(body["activity"].is_object());
    engine.remember_token(&registration);
    let token = registration["token"].as_str().unwrap();
    assert!(!response.contains(token));
    let unauthenticated = request(
        "POST /v1/shutdown",
        "Content-Type: application/x-www-form-urlencoded\r\nContent-Length: 0\r\n",
    );
    assert_eq!(unauthenticated.split_whitespace().nth(1), Some("403"));
    let response = request(
        "POST /v1/shutdown",
        &format!(
            "Content-Type: application/x-www-form-urlencoded\r\nContent-Length: 0\r\nX-Orchestrator-Control-Token: {token}\r\n"
        ),
    );
    assert_eq!(response.split_whitespace().nth(1), Some("202"));
    assert!(!response.contains(token));
    wait_success(&mut engine, 60, "o Engine Server não encerrou");
    let mut stdout = String::new();
    engine
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    let stderr = engine.stderr();
    assert_eq!(stdout.trim(), registration["endpoint"].as_str().unwrap());
    assert!(!stderr.contains(token));
    assert!(!control.exists());
    assert!(!runtime.join("engine-server.json").exists());
}

#[test]
fn idle_shutdown_removes_both_credentials() {
    let dir = project();
    let config = dir.path().join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("policies.json"),
        r#"{"engine_server_idle_timeout_seconds":10}"#,
    )
    .unwrap();
    let mut engine = Engine::spawn(&mut server_command(dir.path()));
    let workspace = token_file(dir.path());
    let control = workspace.with_file_name("engine-server-control.json");
    let credential = wait_credential(&mut engine, &control);
    assert_eq!(credential["scope"], "daemon-control");
    wait_success(&mut engine, 60, "servidor não encerrou por ociosidade");
    assert!(!workspace.exists());
    assert!(!control.exists());
}

#[test]
fn negative_idle_timeout_keeps_server_available() {
    let dir = project();
    let config = dir.path().join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("policies.json"),
        r#"{"engine_server_idle_timeout_seconds":-1}"#,
    )
    .unwrap();
    let mut engine = Engine::spawn(&mut server_command(dir.path()));
    let path = token_file(dir.path());
    let control = wait_credential(
        &mut engine,
        &path.with_file_name("engine-server-control.json"),
    );
    let addr = authority(&control);
    assert_eq!(exchange(addr, "GET /v1/engine", addr, "").0, 200);
    let token = control["token"].as_str().unwrap();
    let headers =
        format!("Content-Type: application/json\r\nX-Orchestrator-Control-Token: {token}\r\n");
    assert_eq!(exchange(addr, "POST /v1/shutdown", addr, &headers).0, 202);
}

#[test]
fn shutdown_does_not_wait_for_incomplete_requests() {
    let dir = project();
    let mut engine = Engine::spawn(&mut server_command(dir.path()));
    let control = wait_credential(
        &mut engine,
        &token_file(dir.path()).with_file_name("engine-server-control.json"),
    );
    let addr = authority(&control);
    let mut stalled = TcpStream::connect(addr).unwrap();
    stalled
        .write_all(b"GET /v1/engine HTTP/1.1\r\nHost: ")
        .unwrap();
    assert_eq!(exchange(addr, "GET /v1/engine", addr, "").0, 200);
    let token = control["token"].as_str().unwrap();
    let headers =
        format!("Content-Type: application/json\r\nX-Orchestrator-Control-Token: {token}\r\n");
    assert_eq!(exchange(addr, "POST /v1/shutdown", addr, &headers).0, 202);
    stalled
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    let mut reply = String::new();
    stalled.read_to_string(&mut reply).unwrap();
    let (head, body) = reply.split_once("\r\n\r\n").unwrap();
    assert_eq!(head.split_whitespace().nth(1), Some("503"));
    assert_eq!(
        serde_json::from_str::<Value>(body).unwrap()["error"],
        "shutting_down"
    );
    wait_success(
        &mut engine,
        60,
        "cliente com pedido incompleto atrasou o encerramento",
    );
    assert!(!token_file(dir.path()).exists());
    drop(stalled);
}

#[test]
fn active_task_blocks_shutdown_and_idle_expiry() {
    use common::{Server, calls, text};
    use serde_json::json;

    let dir = project();
    let config = dir.path().join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("policies.json"),
        r#"{"engine_server_idle_timeout_seconds":10}"#,
    )
    .unwrap();
    let ai = Server::holding(vec![
        text("1. gravar"),
        calls(&[("write_file", json!({"path":"valor.txt","content":"certo"}))]),
        text(&json!({"status":"done","summary":"gravei","remaining":[],"question":"","options":[]}).to_string()),
        text(&json!({"approved":true,"score":1.0,"blocking_issues":[],"non_blocking_issues":[],"summary":"conferi"}).to_string()),
    ], 0);
    let ai_config = config.join("test-ai-host.env");
    fs::write(
        &ai_config,
        format!(
            "ORCHESTRATOR_AI_HOST_URL={}\nORCHESTRATOR_AI_HOST_TOKEN=segredo\n",
            ai.url
        ),
    )
    .unwrap();
    let objective = "Grave o valor para conferir o encerramento";
    let mut task = Engine(
        Command::new(env!("CARGO_BIN_EXE_orchestrator-runtime-rs"))
            .current_dir(dir.path())
            .env("ORCHESTRATOR_AI_HOST_CONFIG", ai_config)
            .env_remove("ORCHESTRATOR_AI_HOST_URL")
            .env_remove("ORCHESTRATOR_AI_HOST_TOKEN")
            .env_remove("ORCHESTRATOR_AI_HOST_TOKEN_FILE")
            .env_remove("ORCHESTRATOR_AI_HOST_CA_FILE")
            .env_remove("ORCHESTRATOR_CHILD_AGENT")
            .env_remove("ORCHESTRATOR_PROJECT")
            .env_remove("ORCHESTRATOR_WORKSPACE")
            .env_remove("WORKSPACE_FOLDER_PATHS")
            .args(["run", "--prompt", objective])
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
        None,
        Vec::new(),
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ai.is_holding() {
        assert!(task.0.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline, "modelo não recebeu a tarefa");
        sleep(Duration::from_millis(25));
    }
    let mut engine = Engine::spawn(&mut server_command(dir.path()));
    let control_path = token_file(dir.path()).with_file_name("engine-server-control.json");
    let control = wait_credential(&mut engine, &control_path);
    let addr = authority(&control);
    let token = control["token"].as_str().unwrap();
    let headers =
        format!("Content-Type: application/json\r\nX-Orchestrator-Control-Token: {token}\r\n");
    let shutdown = || exchange(addr, "POST /v1/shutdown", addr, &headers);
    assert_eq!(shutdown(), (409, json!({"error":"work_active"})));
    // Deixe transcorrer mais do que o limite sem fazer pedidos ao Engine.
    let until = Instant::now() + Duration::from_secs(13);
    while Instant::now() < until {
        assert!(engine.0.try_wait().unwrap().is_none());
        sleep(Duration::from_millis(25));
    }
    assert_eq!(shutdown().0, 409);
    ai.release();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = task.0.try_wait().unwrap() {
            assert!(status.success(), "{status}");
            break;
        }
        assert_eq!(exchange(addr, "GET /v1/engine", addr, "").0, 200);
        assert!(Instant::now() < deadline, "tarefa não terminou");
        sleep(Duration::from_millis(100));
    }
    let workspace = wait_credential(&mut engine, &token_file(dir.path()));
    let workspace_id = workspace["workspace_id"].as_str().unwrap();
    let workspace_token = workspace["token"].as_str().unwrap();
    let workspace_headers = format!(
        "X-Orchestrator-Workspace: {workspace_id}\r\nAuthorization: Bearer {workspace_token}\r\n"
    );
    let (status, tasks) = exchange(addr, "GET /v1/tasks", addr, &workspace_headers);
    assert_eq!(status, 200);
    let id = tasks["tasks"][0]["id"].as_str().unwrap();
    assert_eq!(
        exchange(
            addr,
            &format!("GET /v1/tasks/{id}"),
            addr,
            &workspace_headers
        )
        .0,
        200
    );
    let secret = uuid::Uuid::new_v4().simple().to_string();
    let marker = "engine_server_redaction_test";
    {
        use orchestrator_runtime::repository::{Event, Repository};
        let path = orchestrator_runtime::workspace::database_path(dir.path());
        let mut repo = Repository::open(&path).unwrap();
        repo.add_event(
            id,
            &Event::new(marker, json!({"message": format!("password={secret}")})),
        )
        .unwrap();
    }
    let (status, replay) = exchange(
        addr,
        "GET /v1/events?since_sequence=-1",
        addr,
        &workspace_headers,
    );
    assert_eq!(status, 200);
    let events = replay["events"].as_array().unwrap();
    let redacted = events.iter().find(|event| event["type"] == marker).unwrap();
    assert!(!redacted.to_string().contains(&secret));
    assert_eq!(redacted["data"]["message"], "password=***");
    let sequence = |event: &Value| event["sequence"].as_i64().unwrap();
    assert!(
        events
            .windows(2)
            .all(|pair| sequence(&pair[0]) < sequence(&pair[1]))
    );
    let last = sequence(events.last().unwrap());
    let (_, tail) = exchange(
        addr,
        &format!("GET /v1/events?since_sequence={last}"),
        addr,
        &workspace_headers,
    );
    assert_eq!(tail["events"], json!([]));
    assert_eq!(
        exchange(
            addr,
            "GET /v1/events?since_sequence=inválido",
            addr,
            &workspace_headers
        )
        .0,
        400
    );
    assert_eq!(shutdown().0, 202);
    let bodies = ai.finish();
    assert!(bodies[0]["input"].to_string().contains(objective));
    let deadline = Instant::now() + Duration::from_secs(60);
    while engine.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "servidor não encerrou");
        sleep(Duration::from_millis(25));
    }
    assert!(!control_path.exists());
}

#[test]
fn credential_files_are_private() {
    let dir = project();
    let mut engine = Engine::spawn(&mut server_command(dir.path()));
    let workspace = token_file(dir.path());
    let control = workspace.with_file_name("engine-server-control.json");
    wait_credential(&mut engine, &control);
    for path in [workspace, control] {
        if cfg!(windows) {
            let output = Command::new("icacls").arg(&path).output().unwrap();
            assert!(output.status.success());
            let acl = String::from_utf8_lossy(&output.stdout);
            assert!(!acl.contains("(I)"));
            assert_eq!(acl.matches(":(F)").count(), 1);
            assert_eq!(acl.matches(":(").count(), 1);
        } else {
            let output = Command::new("ls").arg("-ld").arg(&path).output().unwrap();
            assert!(output.status.success());
            assert_eq!(output.stdout.get(..10), Some(b"-rw-------".as_slice()));
        }
    }
}

#[test]
fn registration_requires_control_and_returns_no_credentials() {
    let first = project();
    let second = tempfile::tempdir_in(first.path()).unwrap();
    fs::create_dir_all(second.path().join(".orchestrator")).unwrap();
    let mut engine = Engine::spawn(&mut server_command(first.path()));
    let path = token_file(first.path());
    let control = wait_credential(
        &mut engine,
        &path.with_file_name("engine-server-control.json"),
    );
    let workspace = wait_credential(&mut engine, &path);
    let addr = authority(&control);
    let body = serde_json::json!({"path": second.path()}).to_string();
    let register = |token: &str, body: &str| {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        write!(stream, "POST /v1/workspaces HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Orchestrator-Control-Token: {token}\r\n\r\n{body}", body.len()).unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        reply
    };
    let workspace_token = workspace["token"].as_str().unwrap();
    let rejected = register(workspace_token, &body);
    assert_eq!(rejected.split_whitespace().nth(1), Some("403"));
    assert!(!rejected.contains(workspace_token));
    assert!(!token_file(second.path()).exists());
    let control_token = control["token"].as_str().unwrap();
    let relative =
        serde_json::json!({"path": second.path().file_name().unwrap().to_str().unwrap()})
            .to_string();
    assert_eq!(
        register(control_token, &relative).split_whitespace().nth(1),
        Some("400")
    );
    assert!(!token_file(second.path()).exists());
    let accepted = register(control_token, &body);
    assert_eq!(accepted.split_whitespace().nth(1), Some("201"));
    let other = wait_credential(&mut engine, &token_file(second.path()));
    assert!(!accepted.contains(control_token));
    assert!(!accepted.contains(other["token"].as_str().unwrap()));
    let record: Value = serde_json::from_str(accepted.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(record["workspace"]["id"], other["workspace_id"]);
    assert_eq!(register(control_token, &body), accepted);
    let retained = wait_credential(&mut engine, &token_file(second.path()));
    assert!(retained == other, "o registro repetido mudou a credencial");
}

#[test]
fn oversized_headers_and_deferred_routes_have_explicit_errors() {
    let dir = project();
    let mut engine = Engine::spawn(&mut server_command(dir.path()));
    let credential = wait_credential(&mut engine, &token_file(dir.path()));
    let addr = authority(&credential);
    let headers = "X-Padding: a\r\n".repeat(70);
    assert_eq!(exchange(addr, "GET /v1/engine", addr, &headers).0, 431);
    let id = credential["workspace_id"].as_str().unwrap();
    let token = credential["token"].as_str().unwrap();
    let auth = format!("X-Orchestrator-Workspace: {id}\r\nAuthorization: Bearer {token}\r\n");
    let post = format!("{auth}Content-Type: application/json\r\n");
    assert_eq!(exchange(addr, "POST /v1/tasks", addr, &post).0, 400);
    assert_eq!(
        exchange(addr, "POST /v1/tasks/missing/cancel", addr, &post),
        (404, serde_json::json!({"error":"task_not_found"}))
    );
    assert_eq!(
        exchange(
            addr,
            "GET /v1/events",
            addr,
            &format!("{auth}Upgrade: websocket\r\n")
        ),
        (400, serde_json::json!({"error":"invalid_request"}))
    );
}

fn connect_events(credential: &Value, since: i64) -> tungstenite::WebSocket<TcpStream> {
    use tungstenite::client::IntoClientRequest;

    let addr = authority(credential);
    let stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    let mut request = format!("ws://{addr}/v1/events?since_sequence={since}")
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "x-orchestrator-workspace",
        credential["workspace_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap(),
    );
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", credential["token"].as_str().unwrap())
            .parse()
            .unwrap(),
    );
    let (socket, response) = tungstenite::client(request, stream).unwrap();
    assert_eq!(response.status().as_u16(), 101);
    socket
}

fn next_stream_event(socket: &mut tungstenite::WebSocket<TcpStream>) -> Value {
    use tungstenite::Message;

    loop {
        match socket.read().unwrap() {
            Message::Text(text) => return serde_json::from_str(text.as_str()).unwrap(),
            Message::Ping(_) => socket.flush().unwrap(),
            other => panic!("mensagem inesperada no fluxo: {other:?}"),
        }
    }
}

#[test]
fn websocket_replays_multiple_pages_then_streams_and_resumes() {
    use orchestrator_runtime::{
        models::TaskRecord,
        repository::{Event, Repository},
        workspace::database_path,
    };
    use serde_json::json;

    let dir = project();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let database = database_path(&root);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&database).unwrap();
    let task = TaskRecord::new("Reproduza o fluxo durável", &root.to_string_lossy());
    let foreign = project();
    let foreign_root = dunce::canonicalize(foreign.path()).unwrap();
    let foreign_task = TaskRecord::new("Evento de outro projeto", &foreign_root.to_string_lossy());
    repo.create(&task).unwrap();
    repo.create(&foreign_task).unwrap();
    repo.add_event(&foreign_task.id, &Event::new("foreign", json!({})))
        .unwrap();
    let secret = uuid::Uuid::new_v4().simple().to_string();
    for index in 1..=1001 {
        repo.add_event(
            &task.id,
            &Event::new(
                "fixture",
                json!({"index":index,"note":format!("password={secret}")}),
            ),
        )
        .unwrap();
    }
    let mut engine = Engine::spawn(&mut server_command(&root));
    let credential = wait_credential(&mut engine, &token_file(&root));
    let addr = authority(&credential);
    let (status, replay) = exchange(addr, "GET /v1/events", addr, &workspace_auth(&credential));
    assert_eq!(status, 200);
    let mut socket = connect_events(&credential, 0);
    for sequence in 1..=1001 {
        let event = next_stream_event(&mut socket);
        assert_eq!(event["sequence"], sequence);
        assert_eq!(event["workspace_id"], credential["workspace_id"]);
        assert_eq!(event["task_id"], task.id);
        assert_eq!(event["data"]["note"], "password=***");
        assert!(!event.to_string().contains(&secret));
        if sequence == 250 {
            repo.add_event(&task.id, &Event::new("during_replay", json!({})))
                .unwrap();
        }
        if sequence <= 500 {
            assert_eq!(event, replay["events"][sequence as usize - 1]);
        }
    }
    let during = next_stream_event(&mut socket);
    assert_eq!(during["sequence"], 1002);
    assert_eq!(during["type"], "during_replay");
    repo.add_event(&task.id, &Event::new("live", json!({"after_connect":true})))
        .unwrap();
    let live = next_stream_event(&mut socket);
    assert_eq!(live["sequence"], 1003);
    assert_eq!(live["type"], "live");
    drop(socket);
    let mut resumed = connect_events(&credential, 1002);
    assert_eq!(next_stream_event(&mut resumed), live);
}

#[test]
fn websocket_waits_for_first_database_and_closes_on_shutdown() {
    use orchestrator_runtime::{
        models::TaskRecord,
        repository::{Event, Repository},
        workspace::database_path,
    };
    use serde_json::json;
    use tungstenite::{Message, protocol::frame::coding::CloseCode};

    let dir = project();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let database = database_path(&root);
    let mut engine = Engine::spawn(&mut server_command(&root));
    let credential = wait_credential(&mut engine, &token_file(&root));
    let control = wait_credential(
        &mut engine,
        &token_file(&root).with_file_name("engine-server-control.json"),
    );
    let mut socket = connect_events(&credential, 0);
    assert!(!database.exists());
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&database).unwrap();
    let mut task = TaskRecord::new("Primeira tarefa do projeto", &root.to_string_lossy());
    task.status = orchestrator_runtime::state::TaskState::Completed;
    repo.create(&task).unwrap();
    repo.add_event(&task.id, &Event::new("fixture", json!({})))
        .unwrap();
    assert_eq!(next_stream_event(&mut socket)["task_id"], task.id);
    let auth = format!(
        "X-Orchestrator-Control-Token: {}\r\n",
        control["token"].as_str().unwrap()
    );
    assert_eq!(
        post_json(authority(&control), "/v1/shutdown", &auth, "").0,
        202
    );
    loop {
        match socket.read().unwrap() {
            Message::Close(Some(frame)) => {
                assert_eq!(frame.code, CloseCode::Away);
                break;
            }
            Message::Ping(_) => (),
            other => panic!("mensagem inesperada durante shutdown: {other:?}"),
        }
    }
    wait_success(&mut engine, 60, "shutdown esperou a resposta ao close");
}

#[test]
fn websocket_waits_while_first_database_is_exclusively_locked() {
    use orchestrator_runtime::{
        models::TaskRecord,
        repository::{Event, Repository},
        workspace::database_path,
    };
    use tungstenite::Message;

    let dir = project();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let database = database_path(&root);
    let mut engine = Engine::spawn(&mut server_command(&root));
    let credential = wait_credential(&mut engine, &token_file(&root));
    let mut socket = connect_events(&credential, 0);
    assert!(!database.exists());
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let conn = rusqlite::Connection::open(&database).unwrap();
    conn.execute_batch("PRAGMA journal_mode=DELETE; BEGIN EXCLUSIVE")
        .unwrap();
    // Wait for a server heartbeat while the database is still locked.
    match socket.read().unwrap() {
        Message::Ping(_) => socket.flush().unwrap(),
        other => panic!("esperava ping com banco ocupado, recebi {other:?}"),
    }
    let ping = Message::Ping(vec![1, 2, 3].into());
    socket.send(ping.clone()).unwrap();
    assert_eq!(socket.read().unwrap(), Message::Pong(ping.into_data()));
    conn.execute_batch("COMMIT").unwrap();
    drop(conn);

    let mut repo = Repository::open(&database).unwrap();
    let task = TaskRecord::new(
        "Primeira tarefa após liberar o banco",
        &root.to_string_lossy(),
    );
    repo.create(&task).unwrap();
    repo.add_event(&task.id, &Event::new("fixture", serde_json::json!({})))
        .unwrap();
    assert_eq!(next_stream_event(&mut socket)["task_id"], task.id);
}

#[test]
fn websocket_keeps_its_cursor_when_an_open_database_is_locked() {
    use orchestrator_runtime::{
        models::TaskRecord,
        repository::{Event, Repository},
        state::TaskState,
        workspace::database_path,
    };
    use tungstenite::{Message, protocol::frame::coding::CloseCode};

    let dir = project();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let database = database_path(&root);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut task = TaskRecord::new(
        "Cursor durante uma trava exclusiva",
        &root.to_string_lossy(),
    );
    task.status = TaskState::Completed;
    let mut repo = Repository::open(&database).unwrap();
    repo.create(&task).unwrap();
    repo.add_event(&task.id, &Event::new("before_lock", serde_json::json!({})))
        .unwrap();
    drop(repo);
    let writer = rusqlite::Connection::open(&database).unwrap();
    writer.execute_batch("PRAGMA journal_mode=DELETE").unwrap();

    let mut engine = Engine::spawn(&mut server_command(&root));
    let credential = wait_credential(&mut engine, &token_file(&root));
    let mut socket = connect_events(&credential, 0);
    let first = next_stream_event(&mut socket)["sequence"].as_i64().unwrap();
    writer.busy_timeout(Duration::from_secs(10)).unwrap();
    writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
    // A heartbeat after acquiring the lock proves the existing reader survived polling.
    match socket.read().unwrap() {
        Message::Ping(_) => socket.flush().unwrap(),
        other => panic!("esperava ping com o leitor já aberto: {other:?}"),
    }
    writer.execute_batch("COMMIT").unwrap();
    drop(writer);
    let mut repo = Repository::open(&database).unwrap();
    repo.add_event(&task.id, &Event::new("after_lock", serde_json::json!({})))
        .unwrap();
    assert_eq!(next_stream_event(&mut socket)["sequence"], first + 1);
    socket.close(None).unwrap();
    loop {
        match socket.read().unwrap() {
            Message::Close(None) => break,
            Message::Close(Some(frame)) if frame.code == CloseCode::Normal => break,
            Message::Ping(_) => socket.flush().unwrap(),
            other => panic!("esperava confirmação do fechamento: {other:?}"),
        }
    }
}

#[test]
fn websocket_checks_credentials_and_handshake_before_upgrade() {
    let dir = project();
    let other = project();
    let mut engine = Engine::spawn(
        server_command(dir.path())
            .arg("--workspace")
            .arg(other.path()),
    );
    let credential = wait_credential(&mut engine, &token_file(dir.path()));
    let foreign = wait_credential(&mut engine, &token_file(other.path()));
    let addr = authority(&credential);
    let auth = workspace_auth(&credential);
    let key = tungstenite::handshake::client::generate_key();
    let headers = |version: &str| {
        format!(
            "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: {version}\r\n"
        )
    };
    let line = "GET /v1/events";
    let valid = headers("13");
    let id = credential["workspace_id"].as_str().unwrap();
    let wrong_token = foreign["token"].as_str().unwrap();
    for (host, extra, code) in [
        ("invalid", format!("{auth}{valid}"), "host_not_allowed"),
        (
            addr,
            format!("{auth}{valid}Origin: null\r\n"),
            "origin_not_allowed",
        ),
        (
            addr,
            format!("X-Orchestrator-Workspace: {id}\r\n{valid}"),
            "workspace_token_required",
        ),
        (
            addr,
            format!(
                "X-Orchestrator-Workspace: {id}\r\nAuthorization: Bearer {wrong_token}\r\n{valid}"
            ),
            "workspace_token_scope_mismatch",
        ),
    ] {
        assert_eq!(
            exchange(addr, line, host, &extra),
            (403, serde_json::json!({"error":code}))
        );
    }
    for malformed in [
        valid.replace(&format!("Sec-WebSocket-Key: {key}\r\n"), ""),
        valid.replace(&key, "invalid"),
        valid.replace("Connection: Upgrade\r\n", ""),
    ] {
        assert_eq!(
            exchange(addr, line, addr, &format!("{auth}{malformed}")).0,
            400
        );
    }
    assert_eq!(
        exchange(
            addr,
            "GET /v1/events?since_sequence=invalid",
            addr,
            &format!("{auth}{valid}")
        )
        .0,
        400
    );
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    write!(
        stream,
        "{line} HTTP/1.1\r\nHost: {addr}\r\n{auth}{}\r\n",
        headers("8")
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert_eq!(response.split_whitespace().nth(1), Some("426"));
    assert!(
        response
            .lines()
            .any(|line| line.eq_ignore_ascii_case("Sec-WebSocket-Version: 13"))
    );
}

#[test]
fn websocket_preserves_pipelined_ping_and_replies_to_close() {
    use tungstenite::{Message, WebSocket, protocol::Role};

    let dir = project();
    let mut engine = Engine::spawn(&mut server_command(dir.path()));
    let credential = wait_credential(&mut engine, &token_file(dir.path()));
    let addr = authority(&credential);
    let key = tungstenite::handshake::client::generate_key();
    let auth = workspace_auth(&credential);
    let header = format!(
        "GET /v1/events HTTP/1.1\r\nHost: {addr}\r\n{auth}Connection: keep-alive\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    let payload = b"early".to_vec();
    let mut encoder = WebSocket::from_raw_socket(
        std::io::Cursor::new(header.into_bytes()),
        Role::Client,
        None,
    );
    let header_len = encoder.get_ref().get_ref().len() as u64;
    encoder.get_mut().set_position(header_len);
    encoder.send(Message::Ping(payload.clone().into())).unwrap();
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    stream.write_all(encoder.get_ref().get_ref()).unwrap();
    let mut reply = Vec::new();
    while !reply.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        reply.push(byte[0]);
        assert!(reply.len() < 4096);
    }
    assert!(reply.starts_with(b"HTTP/1.1 101 "));
    let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
    assert_eq!(
        socket.read().unwrap(),
        Message::Pong(payload.clone().into())
    );
    socket
        .send(Message::Text("ignore esta mensagem".into()))
        .unwrap();
    socket.send(Message::Ping(payload.clone().into())).unwrap();
    assert_eq!(socket.read().unwrap(), Message::Pong(payload.into()));
    socket.close(None).unwrap();
    assert_eq!(socket.read().unwrap(), Message::Close(None));
}

#[test]
fn websocket_with_pongs_survives_idle_deadline_and_streams_events() {
    use orchestrator_runtime::{
        models::TaskRecord,
        repository::{Event, Repository},
        workspace::database_path,
    };
    use tungstenite::Message;

    let dir = project();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let config = root.join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("policies.json"),
        r#"{"engine_server_idle_timeout_seconds":10}"#,
    )
    .unwrap();
    let mut engine = Engine::spawn(&mut server_command(&root));
    let credential = wait_credential(&mut engine, &token_file(&root));
    let mut socket = connect_events(&credential, 0);
    for _ in 0..3 {
        assert!(matches!(socket.read().unwrap(), Message::Ping(_)));
        socket.flush().unwrap();
    }
    assert!(engine.0.try_wait().unwrap().is_none());
    let database = database_path(&root);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&database).unwrap();
    let task = TaskRecord::new("Evento após três pongs", &root.to_string_lossy());
    repo.create(&task).unwrap();
    repo.add_event(&task.id, &Event::new("after_pongs", serde_json::json!({})))
        .unwrap();
    let event = next_stream_event(&mut socket);
    assert_eq!(event["task_id"], task.id);
    assert_eq!(event["type"], "after_pongs");
}

#[test]
fn websocket_without_pong_does_not_keep_server_alive() {
    let dir = project();
    let config = dir.path().join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("policies.json"),
        r#"{"engine_server_idle_timeout_seconds":2}"#,
    )
    .unwrap();
    let mut engine = Engine::spawn(&mut server_command(dir.path()));
    let credential = wait_credential(&mut engine, &token_file(dir.path()));
    let mut socket = connect_events(&credential, 0);
    let control = wait_credential(
        &mut engine,
        &token_file(dir.path()).with_file_name("engine-server-control.json"),
    );
    assert!(
        engine
            .2
            .iter()
            .any(|saved| Some(saved.as_str()) == control["token"].as_str())
    );
    assert!(matches!(
        socket.read().unwrap(),
        tungstenite::Message::Ping(_)
    ));
    assert!(engine.0.try_wait().unwrap().is_none());
    // Ler o ping enfileira o pong no cliente, mas sem flush ele nunca é enviado.
    wait_success(
        &mut engine,
        75,
        "sessão sem pong impediu a parada por ociosidade",
    );
    drop(socket);
}

#[test]
fn websocket_has_its_own_connection_limit_and_releases_slots() {
    let dir = project();
    let mut engine = Engine::spawn(&mut server_command(dir.path()));
    let credential = wait_credential(&mut engine, &token_file(dir.path()));
    let addr = authority(&credential);
    let mut sockets: Vec<_> = (0..16).map(|_| connect_events(&credential, 0)).collect();
    let key = tungstenite::handshake::client::generate_key();
    let auth = workspace_auth(&credential);
    let headers = format!(
        "{auth}Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n"
    );
    assert_eq!(
        exchange(addr, "GET /v1/events", addr, &headers),
        (503, serde_json::json!({"error":"too_many_websockets"}))
    );
    let incomplete: Vec<_> = (0..60)
        .map(|_| {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .write_all(b"GET /v1/engine HTTP/1.1\r\nHost: ")
                .unwrap();
            stream
        })
        .collect();
    assert_eq!(exchange(addr, "GET /v1/engine", addr, "").0, 200);
    drop(incomplete);
    let mut released = sockets.pop().unwrap();
    released.close(None).unwrap();
    assert_eq!(released.read().unwrap(), tungstenite::Message::Close(None));
    drop(released);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let (status, body) = exchange(
            addr,
            "GET /v1/events",
            addr,
            &headers.replace("Sec-WebSocket-Version: 13", "Sec-WebSocket-Version: 8"),
        );
        if status == 426 {
            break;
        }
        assert_eq!(status, 503, "{body}");
        assert!(Instant::now() < deadline, "HTTP não liberou vaga");
        sleep(Duration::from_millis(25));
    }
    // A confirmação de fechamento pode chegar antes de o worker devolver a vaga.
    use tungstenite::client::IntoClientRequest;
    loop {
        let mut request = format!("ws://{addr}/v1/events")
            .into_client_request()
            .unwrap();
        request.headers_mut().insert(
            "x-orchestrator-workspace",
            credential["workspace_id"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap(),
        );
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {}", credential["token"].as_str().unwrap())
                .parse()
                .unwrap(),
        );
        let stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        match tungstenite::client(request, stream) {
            Ok((socket, _)) => {
                sockets.push(socket);
                break;
            }
            Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(response))) => {
                assert_eq!(response.status().as_u16(), 503)
            }
            Err(other) => panic!("upgrade inesperado: {other}"),
        }
        assert!(Instant::now() < deadline, "WebSocket não liberou vaga");
        sleep(Duration::from_millis(25));
    }
}

#[test]
fn websocket_write_deadline_releases_slot_and_replay_resumes_without_gaps() {
    use orchestrator_runtime::{
        models::TaskRecord,
        repository::{Event, Repository},
        workspace::database_path,
    };
    use serde_json::json;
    use tungstenite::{HandshakeError, Message, client::IntoClientRequest};

    let dir = project();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let database = database_path(&root);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&database).unwrap();
    let mut task = TaskRecord::new(
        "Replay depois de uma conexão lenta",
        &root.to_string_lossy(),
    );
    task.status = orchestrator_runtime::state::TaskState::Completed;
    repo.create(&task).unwrap();
    repo.add_event(&task.id, &Event::new("fixture", json!({"index": 1})))
        .unwrap();

    let mut engine = Engine::spawn(&mut server_command(&root));
    let credential = wait_credential(&mut engine, &token_file(&root));
    let addr = authority(&credential);
    let mut slow = connect_events(&credential, 0);
    let cursor = next_stream_event(&mut slow)["sequence"].as_i64().unwrap();
    let peers: Vec<_> = (0..15)
        .map(|_| {
            let mut peer = connect_events(&credential, 10_000);
            std::thread::spawn(move || {
                loop {
                    match peer.read().unwrap() {
                        Message::Ping(_) => peer.flush().unwrap(),
                        Message::Close(Some(frame)) => {
                            assert_eq!(
                                frame.code,
                                tungstenite::protocol::frame::coding::CloseCode::Away
                            );
                            break;
                        }
                        other => panic!("mensagem inesperada para cliente saudável: {other:?}"),
                    }
                }
            })
        })
        .collect();
    let try_resume = || {
        let mut request = format!("ws://{addr}/v1/events?since_sequence={cursor}")
            .into_client_request()
            .unwrap();
        request.headers_mut().insert(
            "x-orchestrator-workspace",
            credential["workspace_id"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap(),
        );
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {}", credential["token"].as_str().unwrap())
                .parse()
                .unwrap(),
        );
        let stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        match tungstenite::client(request, stream) {
            Ok((socket, _)) => Some(socket),
            Err(HandshakeError::Failure(tungstenite::Error::Http(response))) => {
                assert_eq!(response.status().as_u16(), 503);
                None
            }
            Err(other) => panic!("upgrade inesperado: {other}"),
        }
    };
    assert!(
        try_resume().is_none(),
        "a 17ª conexão não deveria ser aceita"
    );

    let end = cursor + 64;
    let payload = "a".repeat(512 * 1024);
    for index in cursor + 1..=end {
        repo.add_event(
            &task.id,
            &Event::new("fixture", json!({"index": index, "payload": payload})),
        )
        .unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(24);
    let mut resumed = loop {
        if let Some(socket) = try_resume() {
            break socket;
        }
        assert!(
            Instant::now() < deadline,
            "o prazo de escrita não devolveu a vaga"
        );
        sleep(Duration::from_millis(50));
    };
    // Só o cliente que parou de ler pode ter devolvido a vaga.
    assert!(peers.iter().all(|peer| !peer.is_finished()));
    for sequence in cursor + 1..=end {
        let event = next_stream_event(&mut resumed);
        assert_eq!(event["sequence"], sequence);
        assert_eq!(event["data"]["index"], sequence);
        assert_eq!(
            event["data"]["payload"].as_str().unwrap().len(),
            payload.len()
        );
    }
    drop(slow);
    drop(resumed);
    let control = wait_credential(
        &mut engine,
        &token_file(&root).with_file_name("engine-server-control.json"),
    );
    let auth = format!(
        "X-Orchestrator-Control-Token: {}\r\n",
        control["token"].as_str().unwrap()
    );
    assert_eq!(post_json(addr, "/v1/shutdown", &auth, "").0, 202);
    for peer in peers {
        peer.join().unwrap();
    }
}

#[test]
fn websocket_rejects_oversized_messages_without_stopping_http() {
    use tungstenite::{Message, protocol::frame::coding::CloseCode};
    let dir = project();
    let mut engine = Engine::spawn(&mut server_command(dir.path()));
    let credential = wait_credential(&mut engine, &token_file(dir.path()));
    let mut socket = connect_events(&credential, 0);
    socket
        .send(Message::Text("x".repeat(64 * 1024 + 1).into()))
        .unwrap();
    loop {
        match socket.read().unwrap() {
            Message::Close(Some(frame)) => {
                assert_eq!(frame.code, CloseCode::Size);
                break;
            }
            Message::Ping(_) => socket.flush().unwrap(),
            other => panic!("mensagem inesperada: {other:?}"),
        }
    }
    let addr = authority(&credential);
    assert_eq!(exchange(addr, "GET /v1/engine", addr, "").0, 200);
}

#[test]
fn corrupt_workspace_database_does_not_break_other_projects() {
    let broken = project();
    let healthy = project();
    let database = broken.path().join(".orchestrator/data/orchestrator.db");
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    fs::write(database, b"not a SQLite database").unwrap();
    let mut engine = Engine::spawn(
        server_command(broken.path())
            .arg("--workspace")
            .arg(healthy.path()),
    );
    let a = wait_credential(&mut engine, &token_file(broken.path()));
    let b = wait_credential(&mut engine, &token_file(healthy.path()));
    let list = |credential: &Value| {
        let addr = authority(credential);
        let id = credential["workspace_id"].as_str().unwrap();
        let token = credential["token"].as_str().unwrap();
        exchange(
            addr,
            "GET /v1/tasks",
            addr,
            &format!("X-Orchestrator-Workspace: {id}\r\nAuthorization: Bearer {token}\r\n"),
        )
    };
    let (status, error) = list(&a);
    assert_eq!(status, 500);
    assert_eq!(error["error"], "workspace_operation_failed");
    assert_eq!(list(&b), (200, serde_json::json!({"tasks":[]})));
    assert!(
        !healthy
            .path()
            .join(".orchestrator/data/orchestrator.db")
            .exists()
    );

    use orchestrator_runtime::{
        models::TaskRecord,
        repository::{Event, Repository},
        workspace::database_path,
    };
    use tungstenite::{Message, protocol::frame::coding::CloseCode};
    let mut healthy_socket = connect_events(&b, 0);
    let mut broken_socket = connect_events(&a, 0);
    match broken_socket.read().unwrap() {
        Message::Close(Some(frame)) => assert_eq!(frame.code, CloseCode::Error),
        other => panic!("esperava close 1011 do banco inválido, recebi {other:?}"),
    }
    let root = dunce::canonicalize(healthy.path()).unwrap();
    let database = database_path(&root);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&database).unwrap();
    let task = TaskRecord::new(
        "Evento após falha no outro projeto",
        &root.to_string_lossy(),
    );
    repo.create(&task).unwrap();
    repo.add_event(&task.id, &Event::new("healthy", serde_json::json!({})))
        .unwrap();
    assert_eq!(next_stream_event(&mut healthy_socket)["task_id"], task.id);
}

#[cfg(unix)]
#[test]
fn sigint_cleans_up_both_credentials() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };

    let dir = project();
    let mut engine = Engine::spawn(&mut server_command(dir.path()));
    let workspace = token_file(dir.path());
    let control = workspace.with_file_name("engine-server-control.json");
    let credential = wait_credential(&mut engine, &control);
    let addr = authority(&credential);
    assert_eq!(exchange(addr, "GET /v1/engine", addr, "").0, 200);
    kill(Pid::from_raw(engine.0.id() as i32), Signal::SIGINT).unwrap();
    wait_success(&mut engine, 60, "servidor não encerrou após SIGINT");
    assert!(!workspace.exists());
    assert!(!control.exists());
}

#[test]
fn reserved_pipe_and_occupied_port_do_not_publish_credentials() {
    let dir = project();
    let workspace = token_file(dir.path());
    let control = workspace.with_file_name("engine-server-control.json");
    let pipe = Command::new(env!("CARGO_BIN_EXE_orchestrator-runtime-rs"))
        .current_dir(dir.path())
        .args(["server", "--pipe"])
        .output()
        .unwrap();
    assert_eq!(pipe.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&pipe.stderr).contains("reservado"));
    assert!(!workspace.exists());
    assert!(!control.exists());

    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let occupied = Command::new(env!("CARGO_BIN_EXE_orchestrator-runtime-rs"))
        .current_dir(dir.path())
        .args(["server", "--port", &port, "--workspace"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(!occupied.status.success());
    assert!(occupied.stdout.is_empty());
    assert!(!workspace.exists());
    assert!(!control.exists());
}

#[test]
fn connection_limit_returns_service_unavailable_and_recovers() {
    let dir = project();
    let mut engine = Engine::spawn(&mut server_command(dir.path()));
    let credential = wait_credential(&mut engine, &token_file(dir.path()));
    let addr = authority(&credential);
    let open_incomplete = || {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .write_all(b"GET /v1/engine HTTP/1.1\r\nHost: ")
            .unwrap();
        stream
    };
    let mut stalled: Vec<_> = (0..32).map(|_| open_incomplete()).collect();
    assert_eq!(exchange(addr, "GET /v1/engine", addr, "").0, 200);
    stalled.extend((32..64).map(|_| open_incomplete()));
    assert_eq!(
        exchange(addr, "GET /v1/engine", addr, ""),
        (503, serde_json::json!({"error":"too_many_connections"}))
    );
    drop(stalled);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let (status, _) = exchange(addr, "GET /v1/engine", addr, "");
        if status == 200 {
            break;
        }
        assert_eq!(status, 503);
        assert!(Instant::now() < deadline, "as conexões não liberaram vagas");
        sleep(Duration::from_millis(25));
    }
}

#[test]
fn task_routes_scope_shared_database_and_redact_list() {
    use orchestrator_runtime::{
        models::TaskRecord,
        repository::{Event, Repository},
        workspace::database_path,
    };
    use serde_json::json;

    let project = project();
    let foreign = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(project.path()).unwrap();
    let database = database_path(&root);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let secret = uuid::Uuid::new_v4().simple().to_string();
    let local = TaskRecord::new(&format!("password={secret}"), &root.to_string_lossy());
    let external = TaskRecord::new("Outra tarefa", &foreign.path().to_string_lossy());
    {
        let mut repo = Repository::open(&database).unwrap();
        for task in [&local, &external] {
            repo.create(task).unwrap();
            repo.add_event(&task.id, &Event::new("scope_probe", json!({})))
                .unwrap();
        }
    }
    let mut engine = Engine::spawn(&mut server_command(&root));
    let credential = wait_credential(&mut engine, &token_file(&root));
    let addr = authority(&credential);
    let auth = format!(
        "X-Orchestrator-Workspace: {}\r\nAuthorization: Bearer {}\r\n",
        credential["workspace_id"].as_str().unwrap(),
        credential["token"].as_str().unwrap()
    );
    let (status, body) = exchange(addr, "GET /v1/tasks", addr, &auth);
    assert_eq!(status, 200);
    let tasks = body["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["id"], local.id);
    assert!(
        tasks[0]["prompt"] == "password=***",
        "o segredo deve ser ocultado na lista"
    );
    assert_eq!(
        exchange(addr, &format!("GET /v1/tasks/{}", local.id), addr, &auth).0,
        200
    );
    assert_eq!(
        exchange(addr, &format!("GET /v1/tasks/{}", external.id), addr, &auth).0,
        404
    );
    let (status, body) = exchange(addr, "GET /v1/events", addr, &auth);
    assert_eq!(status, 200);
    let events = body["events"].as_array().unwrap();
    assert!(
        events
            .iter()
            .any(|event| event["type"] == "scope_probe" && event["task_id"] == local.id)
    );
    assert!(events.iter().all(|event| event["task_id"] != external.id));
    assert_eq!(
        exchange(
            addr,
            &format!("POST /v1/tasks/{}/cancel", external.id),
            addr,
            &format!("{auth}Content-Type: application/json\r\n")
        )
        .0,
        404
    );
    assert!(
        !Repository::open(&database)
            .unwrap()
            .require(&external.id)
            .unwrap()
            .cancel_requested
    );
}

fn workspace_auth(credential: &Value) -> String {
    format!(
        "X-Orchestrator-Workspace: {}\r\nAuthorization: Bearer {}\r\n",
        credential["workspace_id"].as_str().unwrap(),
        credential["token"].as_str().unwrap()
    )
}

fn post_json(addr: &str, path: &str, auth: &str, body: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(90)))
        .unwrap();
    write!(stream, "POST {path} HTTP/1.1\r\nHost: {addr}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n", body.len()).unwrap();
    stream.write_all(body.as_bytes()).unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    let (head, body) = reply.split_once("\r\n\r\n").unwrap();
    (
        head.split_whitespace().nth(1).unwrap().parse().unwrap(),
        serde_json::from_str(body).unwrap(),
    )
}

#[test]
fn create_validates_fields_before_touching_database() {
    use orchestrator_runtime::workspace::database_path;
    use serde_json::json;

    let dir = project();
    let mut engine = Engine::spawn(&mut server_command(dir.path()));
    let credential = wait_credential(&mut engine, &token_file(dir.path()));
    let addr = authority(&credential);
    let auth = workspace_auth(&credential);
    let post = |body: &str| post_json(addr, "/v1/tasks", &auth, body);
    assert_eq!(post("{").0, 400);
    for (field, value) in [
        ("objective", json!(" ")),
        ("objective", json!("ç".repeat(100_001))),
        ("planner", json!([])),
        ("executor", json!("/model")),
        ("validator", json!(false)),
        ("maximum_iterations", json!(0)),
        ("maximum_iterations", json!("3")),
        ("maximum_duration_seconds", json!(59)),
        ("profile", json!("other")),
        ("scope", json!(["/src"])),
        ("scope", json!(["C:src"])),
        ("scope", json!(["../src"])),
        ("scope", json!([""])),
        ("scope", json!(null)),
        ("scope", json!("src")),
        ("scope", json!([1])),
        ("dry_run", json!(true)),
    ] {
        let mut payload = json!({"objective": "Confira o limite"});
        payload[field] = value;
        let (status, error) = post(&payload.to_string());
        assert_eq!(status, 422, "{field}: {error}");
        assert_eq!(error["details"][0]["loc"][0], field);
        if field == "scope"
            && let Some(path) = payload[field].get(0).and_then(Value::as_str)
        {
            let message = error["details"][0]["msg"].as_str().unwrap();
            assert!(message.contains(&format!("{path:?}")), "{message}");
        }
    }
    for body in [
        json!({"objective": "ç".repeat(100_000), "profile":"balanced", "scope":["src"], "dry_run":false}).to_string(),
        format!("{{\"objective\":\"{}\"}}", "\\u00e7".repeat(100_000)),
    ] {
        let (status, error) = post(&body);
        assert_eq!(status, 503, "{error}");
        assert_eq!(error["error"], "ai_host_not_configured");
        assert_eq!(post_json(addr, "/v1/tasks/missing/cancel", &auth, &body).0, 413);
    }
    assert!(!database_path(dir.path()).exists());
}

#[test]
fn http_task_responses_hide_sensitive_scope_values() {
    use common::{Server, TestProject, text};
    use serde_json::json;

    let dir = TestProject(project());
    let ai = Server::holding(vec![text("plano")], 0);
    let mut engine = start_with_ai(dir.path(), &ai);
    let credential = wait_credential(&mut engine, &token_file(dir.path()));
    let addr = authority(&credential);
    let auth = workspace_auth(&credential);
    let post = |objective: &str, scope: &str| {
        post_json(
            addr,
            "/v1/tasks",
            &auth,
            &json!({"objective": objective, "scope": [scope]}).to_string(),
        )
    };
    assert_eq!(post("Ocupe o executor", "src").0, 202);
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ai.is_holding() {
        assert!(
            Instant::now() < deadline,
            "a primeira tarefa não chegou ao planejador"
        );
        sleep(Duration::from_millis(25));
    }
    let marker = format!("fixture-{}", std::process::id());
    let (code, created) = post("Confira a documentação", &format!("docs/api_key={marker}"));
    assert_eq!(code, 202, "{created}");
    assert_eq!(created["status"], "QUEUED");
    let id = created["id"].as_str().unwrap();
    let (code, listed) = exchange(addr, "GET /v1/tasks", addr, &auth);
    assert_eq!(code, 200, "{listed}");
    let row = listed["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap();
    let (code, details) = exchange(addr, &format!("GET /v1/tasks/{id}"), addr, &auth);
    assert_eq!(code, 200, "{details}");
    let (code, cancelled) = post_json(addr, &format!("/v1/tasks/{id}/cancel"), &auth, "{}");
    assert_eq!(code, 200, "{cancelled}");
    assert_eq!(cancelled["status"], "CANCELLED");
    for response in [&created, &listed, &details, &cancelled] {
        assert!(!response.to_string().contains(&marker));
    }
    let expected = json!(["docs/api_key=***"]);
    assert_eq!(created["constraints"]["scope"], expected);
    assert_eq!(row["constraints"]["scope"], expected);
    assert_eq!(details["scope"], expected);
    assert_eq!(cancelled["constraints"]["scope"], expected);
    drop(engine);
    ai.release();
}

#[test]
fn http_create_queues_and_workers_survive_server_exit() {
    use common::{Server, TestProject, calls, text};
    use orchestrator_runtime::{repository::Repository, workspace::database_path};
    use serde_json::json;

    let dir = TestProject(project());
    let replies = |path: &str| {
        [
        text("1. Gravar o resultado"),
        calls(&[("write_file", json!({"path":path,"content":"certo"}))]),
        text(&json!({"status":"done","summary":"gravei","remaining":[],"question":"","options":[]}).to_string()),
        text(&json!({"approved":true,"score":1.0,"blocking_issues":[],"non_blocking_issues":[],"summary":"conferi"}).to_string()),
    ]
    };
    let ai = Server::holding(
        replies("resultado.txt")
            .into_iter()
            .chain(replies("docs/resultado.txt"))
            .collect(),
        0,
    );
    let mut engine = start_with_ai(dir.path(), &ai);
    let credential = wait_credential(&mut engine, &token_file(dir.path()));
    let control = wait_credential(
        &mut engine,
        &token_file(dir.path()).with_file_name("engine-server-control.json"),
    );
    let addr = authority(&credential);
    let auth = workspace_auth(&credential);
    let submit = |objective: &str, scope: &str| {
        post_json(
            addr,
            "/v1/tasks",
            &auth,
            &json!({"objective": objective, "scope": [scope]}).to_string(),
        )
    };
    let (status, invalid) = post_json(
        addr,
        "/v1/tasks",
        &auth,
        &json!({"objective":"Não criar", "executor":"codex", "validator":"codex"}).to_string(),
    );
    assert_eq!(status, 422, "{invalid}");
    assert!(!database_path(dir.path()).exists());
    let first_objective = "Grave o resultado da primeira tarefa HTTP";
    let second_objective = format!(
        "Confira o resultado da segunda tarefa HTTP: {}",
        "ç".repeat(99_956)
    );
    assert_eq!(second_objective.chars().count(), 100_000);
    let (status, first) = submit(first_objective, "resultado.txt");
    assert_eq!(first["constraints"]["scope"], json!(["resultado.txt"]));
    assert_eq!(status, 202, "{first}");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ai.is_holding() {
        assert!(
            Instant::now() < deadline,
            "o planejador não recebeu a tarefa HTTP"
        );
        sleep(Duration::from_millis(25));
    }
    let (status, second) = submit(&second_objective, "docs");
    assert_eq!(second["constraints"]["scope"], json!(["docs"]));
    assert_eq!(status, 202, "{second}");
    assert_eq!(second["status"], "QUEUED");
    let (status, activity) = exchange(addr, "GET /v1/engine", addr, "");
    assert_eq!(status, 200);
    assert_eq!(activity["activity"]["pending"], 1);
    let control_auth = format!(
        "X-Orchestrator-Control-Token: {}\r\n",
        control["token"].as_str().unwrap()
    );
    assert_eq!(post_json(addr, "/v1/shutdown", &control_auth, "").0, 409);
    drop(engine);
    ai.release();
    let db = database_path(dir.path());
    let deadline = Instant::now() + Duration::from_secs(90);
    for task in [&first, &second] {
        let id = task["id"].as_str().unwrap();
        loop {
            let row = Repository::open(&db).unwrap().require(id).unwrap();
            if row.status.is_terminal() {
                assert_eq!(row.status.as_str(), "COMPLETED", "{:?}", row.error);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "a tarefa {id} não terminou após a queda do servidor"
            );
            sleep(Duration::from_millis(50));
        }
    }
    let received = ai.finish();
    assert!(received[0]["input"].to_string().contains(first_objective));
    assert!(received[4]["input"].to_string().contains(&second_objective));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("resultado.txt")).unwrap(),
        "certo"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("docs/resultado.txt")).unwrap(),
        "certo"
    );
}

fn start_with_ai(root: &std::path::Path, ai: &common::Server) -> Engine {
    Engine::spawn(&mut command_with_ai(root, ai))
}

fn command_with_ai(root: &std::path::Path, ai: &common::Server) -> Command {
    let config = root.join(".orchestrator/test-ai-host.env");
    let fixture_token = ["se", "gredo"].concat();
    fs::write(
        &config,
        format!(
            "ORCHESTRATOR_AI_HOST_URL={}\nORCHESTRATOR_AI_HOST_TOKEN={fixture_token}\n",
            ai.url
        ),
    )
    .unwrap();
    server_command(root)
}

#[test]
fn global_limit_queues_a_free_workspace_and_dispatches_it() {
    exercise_global_queue(false, false, false);
}

#[test]
fn queued_status_tracks_the_current_blocker_and_cancel_returns() {
    use common::{Server, TestProject, calls, text};
    use orchestrator_runtime::{repository::Repository, workspace::database_path};
    use serde_json::json;

    let first = TestProject(project());
    let second = TestProject(project());
    let config = first.path().join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("policies.json"),
        r#"{"engine_server_global_max_parallel_tasks":1}"#,
    )
    .unwrap();
    let first_objective = "Grave o resultado no primeiro projeto";
    let question_objective = "Pergunte qual formato usar no segundo projeto";
    let ai = Server::holding(
        vec![
            text("1. Gravar o resultado"),
            calls(&[("write_file", json!({"path":"resultado.txt","content":"certo"}))]),
            text(&json!({"status":"done","summary":"gravei","remaining":[],"question":"","options":[]}).to_string()),
            text(&json!({"approved":true,"score":1.0,"blocking_issues":[],"non_blocking_issues":[],"summary":"conferi"}).to_string()),
            text("1. Confirmar o formato"),
            text(&json!({"status":"needs_decision","summary":"há duas formas","remaining":[],"question":"Qual formato?","options":["txt","json"]}).to_string()),
        ],
        0,
    );
    let mut engine = Engine::spawn(
        command_with_ai(first.path(), &ai)
            .arg("--workspace")
            .arg(second.path()),
    );
    let a = wait_credential(&mut engine, &token_file(first.path()));
    let b = wait_credential(&mut engine, &token_file(second.path()));
    let submit = |credential: &Value, objective: &str| {
        let (code, task) = post_json(
            authority(credential),
            "/v1/tasks",
            &workspace_auth(credential),
            &json!({"objective":objective}).to_string(),
        );
        assert_eq!(code, 202, "{task}");
        task
    };
    let status = |id: &str| {
        let addr = authority(&b);
        let (code, body) = exchange(
            addr,
            &format!("GET /v1/tasks/{id}"),
            addr,
            &workspace_auth(&b),
        );
        assert_eq!(code, 200, "{body}");
        body
    };
    submit(&a, first_objective);
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ai.is_holding() {
        assert!(
            Instant::now() < deadline,
            "a primeira tarefa não chegou ao modelo"
        );
        sleep(Duration::from_millis(25));
    }
    let front = submit(&b, question_objective);
    let tail = submit(&b, "Grave o resultado depois da resposta");
    let extra = submit(&b, "Tarefa extra a cancelar");
    let front = front["id"].as_str().unwrap();
    let tail = tail["id"].as_str().unwrap();
    let extra = extra["id"].as_str().unwrap();
    assert_eq!(status(front)["blocked_reason"], "global_limit");
    // A cabeça pode ter entrado atrás de outra tarefa local. O marcador é
    // histórico; a resposta deve refletir o teto publicado e a vaga atual.
    let db = rusqlite::Connection::open(database_path(second.path())).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db.execute(
        "UPDATE tasks SET error = ?1 WHERE id = ?2",
        rusqlite::params!["queued_behind:anterior|pos=2", front],
    )
    .unwrap();
    drop(db);
    let blocked = status(front);
    assert_eq!(blocked["queue_position"], 1, "{blocked}");
    assert_eq!(blocked["blocked_reason"], "global_limit", "{blocked}");
    let message = blocked["message"].as_str().unwrap();
    assert!(message.contains("teto global de 1"), "{message}");
    assert!(!message.contains("orchestrator_status"), "{message}");

    // Consultar pelo MCP não pode ocupar uma vaga que o Engine ainda não liberou.
    let mut mcp = Engine(
        Command::new(env!("CARGO_BIN_EXE_orchestrator-runtime-rs"))
            .current_dir(second.path())
            .env(
                "ORCHESTRATOR_AI_HOST_CONFIG",
                config.join("../test-ai-host.env"),
            )
            .env_remove("ORCHESTRATOR_AI_HOST_URL")
            .env_remove("ORCHESTRATOR_AI_HOST_TOKEN")
            .env_remove("ORCHESTRATOR_AI_HOST_TOKEN_FILE")
            .env_remove("ORCHESTRATOR_AI_HOST_CA_FILE")
            .args(["mcp", "--project"])
            .arg(second.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
        None,
        Vec::new(),
    );
    let request = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "orchestrator_status", "arguments": {"task_id": front}}
    });
    writeln!(mcp.0.stdin.take().unwrap(), "{request}").unwrap();
    let mut reply = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(mcp.0.stdout.take().unwrap()),
        &mut reply,
    )
    .unwrap();
    let envelope: Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(envelope["result"]["isError"], false, "{envelope}");
    let payload: Value =
        serde_json::from_str(envelope["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["status"], "QUEUED", "{payload}");
    let db = rusqlite::Connection::open(database_path(second.path())).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    let unclaimed: bool = db
        .query_row(
            "SELECT json_extract(analysis_json, '$.queue_launch_at') IS NULL FROM tasks WHERE id = ?1",
            [front],
            |row| row.get(0),
        )
        .unwrap();
    assert!(unclaimed, "a consulta MCP tomou a tarefa da fila do Engine");
    drop(db);
    ai.release();
    let deadline = Instant::now() + Duration::from_secs(90);
    while status(front)["status"] != "WAITING_FOR_USER" {
        assert!(
            Instant::now() < deadline,
            "a tarefa da frente não pediu resposta"
        );
        sleep(Duration::from_millis(25));
    }
    // O estado aparece antes de o executor soltar a trava. Sem esperar por ela, ele ainda
    // poderia ver a frente cancelada, mais abaixo, e iniciar a próxima da fila.
    let lock = second
        .path()
        .join(format!(".orchestrator/data/runs/{front}.lock"));
    while lock.exists() {
        assert!(
            Instant::now() < deadline,
            "o executor da frente não soltou a trava"
        );
        sleep(Duration::from_millis(25));
    }
    let mut cancel = Engine(
        Command::new(env!("CARGO_BIN_EXE_orchestrator-runtime-rs"))
            .args(["cancel", extra, "--project"])
            .arg(second.path())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
        None,
        Vec::new(),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(exit) = cancel.0.try_wait().unwrap() {
            assert!(exit.success(), "{exit}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "cancel ficou esperando uma fila bloqueada"
        );
        sleep(Duration::from_millis(25));
    }
    let blocked = status(tail);
    assert_eq!(blocked["blocked_reason"], "waiting_for_user", "{blocked}");
    assert_eq!(blocked["blocked_by"], front);
    assert!(
        blocked["message"]
            .as_str()
            .unwrap()
            .contains("orchestrator_message")
    );

    engine.0.kill().unwrap();
    engine.0.wait().unwrap();
    let root = dunce::canonicalize(second.path()).unwrap();
    let mut repo = Repository::open(&database_path(&root)).unwrap();
    repo.cancel(front, "fim da espera").unwrap();
    let stalled = orchestrator_runtime::view::status(&repo, &root, tail).unwrap();
    assert!(stalled["blocked_reason"].is_null(), "{stalled}");
    assert!(
        stalled["message"]
            .as_str()
            .unwrap()
            .contains("orchestrator_status")
    );
    let requests = ai.finish();
    assert_eq!(requests.len(), 6);
    assert!(requests[0]["input"].to_string().contains(first_objective));
    assert!(
        requests[4]["input"]
            .to_string()
            .contains(question_objective)
    );
}

#[test]
fn global_limit_rotates_between_workspaces_and_keeps_local_fifo() {
    exercise_global_queue(true, false, false);
}

#[test]
fn queued_workspace_recovers_when_the_server_is_killed() {
    exercise_global_queue(false, true, false);
}

#[test]
fn global_limit_counts_a_task_started_by_cli() {
    exercise_global_queue(false, false, true);
}

#[test]
fn global_limit_reserves_one_slot_for_simultaneous_posts() {
    use common::{Server, TestProject, calls, text};
    use orchestrator_runtime::{repository::Repository, workspace::database_path};
    use serde_json::json;
    use std::sync::Barrier;

    let first = TestProject(project());
    let second = TestProject(project());
    let config = first.path().join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("policies.json"),
        r#"{"engine_server_global_max_parallel_tasks":1}"#,
    )
    .unwrap();
    let replies = || {
        [
        text("1. Gravar o resultado"),
        calls(&[("write_file", json!({"path":"resultado.txt","content":"certo"}))]),
        text(&json!({"status":"done","summary":"gravei","remaining":[],"question":"","options":[]}).to_string()),
        text(&json!({"approved":true,"score":1.0,"blocking_issues":[],"non_blocking_issues":[],"summary":"conferi"}).to_string()),
    ]
    };
    let ai = Server::holding(replies().into_iter().chain(replies()).collect(), 0);
    let mut engine = Engine::spawn(
        command_with_ai(first.path(), &ai)
            .arg("--workspace")
            .arg(second.path()),
    );
    let credentials = [
        wait_credential(&mut engine, &token_file(first.path())),
        wait_credential(&mut engine, &token_file(second.path())),
    ];
    let objectives = [
        "Grave o resultado da solicitação simultânea A",
        "Grave o resultado da solicitação simultânea B",
    ];
    let gate = Barrier::new(3);
    let responses = std::thread::scope(|scope| {
        let jobs = std::array::from_fn::<_, 2, _>(|index| {
            let credential = &credentials[index];
            let gate = &gate;
            scope.spawn(move || {
                gate.wait();
                post_json(
                    authority(credential),
                    "/v1/tasks",
                    &workspace_auth(credential),
                    &json!({"objective": objectives[index]}).to_string(),
                )
            })
        });
        gate.wait();
        jobs.map(|job| job.join().unwrap())
    });
    assert!(
        responses.iter().all(|(status, _)| *status == 202),
        "{responses:?}"
    );
    let queued: Vec<_> = responses
        .iter()
        .enumerate()
        .filter(|(_, (_, task))| task["status"] == "QUEUED")
        .collect();
    assert_eq!(queued.len(), 1, "{responses:?}");
    let (index, (_, task)) = queued[0];
    assert!(
        task["error"]
            .as_str()
            .unwrap()
            .starts_with("global_limit:1|")
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ai.is_holding() {
        assert!(Instant::now() < deadline, "nenhuma tarefa chegou ao modelo");
        sleep(Duration::from_millis(25));
    }
    assert_eq!(ai.received(), 1);
    ai.release();
    let db = database_path([first.path(), second.path()][index]);
    let id = task["id"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let row = Repository::open_read_only(&db)
            .unwrap()
            .unwrap()
            .require(id)
            .unwrap();
        if row.status.is_terminal() {
            assert_eq!(row.status.as_str(), "COMPLETED", "{:?}", row.error);
            break;
        }
        assert!(Instant::now() < deadline, "a vaga não foi repassada");
        sleep(Duration::from_millis(50));
    }
    let requests = ai.finish();
    assert_eq!(requests.len(), 8);
    assert!(
        requests[0]["input"]
            .to_string()
            .contains(objectives[1 - index])
    );
    assert!(requests[4]["input"].to_string().contains(objectives[index]));
}

fn exercise_global_queue(rotation: bool, kill_server: bool, cli: bool) {
    use common::{Server, TestProject, calls, text};
    use orchestrator_runtime::{repository::Repository, workspace::database_path};
    use serde_json::json;

    let first = TestProject(project());
    let second = TestProject(project());
    let config = first.path().join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("policies.json"),
        r#"{"engine_server_global_max_parallel_tasks":1}"#,
    )
    .unwrap();
    let replies = || {
        [
        text("1. Gravar o resultado"),
        calls(&[("write_file", json!({"path":"resultado.txt","content":"certo"}))]),
        text(&json!({"status":"done","summary":"gravei","remaining":[],"question":"","options":[]}).to_string()),
        text(&json!({"approved":true,"score":1.0,"blocking_issues":[],"non_blocking_issues":[],"summary":"conferi"}).to_string()),
    ]
    };
    let count = if rotation { 4 } else { 2 };
    let ai = Server::holding((0..count).flat_map(|_| replies()).collect(), 0);
    let mut engine = Engine::spawn(
        command_with_ai(first.path(), &ai)
            .arg("--workspace")
            .arg(second.path()),
    );
    let a = wait_credential(&mut engine, &token_file(first.path()));
    let b = wait_credential(&mut engine, &token_file(second.path()));
    let control = wait_credential(
        &mut engine,
        &token_file(first.path()).with_file_name("engine-server-control.json"),
    );
    let submit = |credential: &Value, objective: &str| {
        let (status, task) = post_json(
            authority(credential),
            "/v1/tasks",
            &workspace_auth(credential),
            &json!({"objective":objective}).to_string(),
        );
        assert_eq!(status, 202, "{task}");
        task
    };
    let objective_a = "Grave o resultado no primeiro projeto";
    let objective_b = "Grave o resultado no segundo projeto";
    if cli {
        let output = Command::new(env!("CARGO_BIN_EXE_orchestrator-runtime-rs"))
            .current_dir(first.path())
            .env(
                "ORCHESTRATOR_AI_HOST_CONFIG",
                first.path().join(".orchestrator/test-ai-host.env"),
            )
            .env_remove("ORCHESTRATOR_AI_HOST_URL")
            .env_remove("ORCHESTRATOR_AI_HOST_TOKEN")
            .env_remove("ORCHESTRATOR_AI_HOST_TOKEN_FILE")
            .env_remove("ORCHESTRATOR_AI_HOST_CA_FILE")
            .env_remove("ORCHESTRATOR_CHILD_AGENT")
            .args([
                "run",
                "--background",
                "--json",
                "--prompt",
                objective_a,
                "--project",
            ])
            .arg(first.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    } else {
        submit(&a, objective_a);
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ai.is_holding() {
        assert!(
            Instant::now() < deadline,
            "a primeira tarefa não chegou ao modelo"
        );
        sleep(Duration::from_millis(25));
    }
    let a2 = "Grave o segundo resultado no primeiro projeto";
    let a3 = "Grave o terceiro resultado no primeiro projeto";
    let mut expected = vec![objective_a, objective_b];
    let local_queue = if rotation {
        expected.extend([a2, a3]);
        let tasks = [submit(&a, a2), submit(&a, a3)];
        assert!(tasks.iter().all(|task| task["status"] == "QUEUED"));
        Some(tasks)
    } else {
        None
    };
    let queued = submit(&b, objective_b);
    assert_eq!(queued["status"], "QUEUED", "{queued}");
    assert!(
        queued["error"]
            .as_str()
            .unwrap_or_default()
            .starts_with("global_limit:1|"),
        "{queued}"
    );
    let addr = authority(&a);
    let activity = exchange(addr, "GET /v1/engine", addr, "").1["activity"].clone();
    assert_eq!(activity["global_limit"], 1);
    assert_eq!(
        activity["pending"],
        if rotation { 3 } else { 1 },
        "{activity}"
    );
    let control_auth = format!(
        "X-Orchestrator-Control-Token: {}\r\n",
        control["token"].as_str().unwrap()
    );
    assert_eq!(post_json(addr, "/v1/shutdown", &control_auth, "").0, 409);
    assert_eq!(ai.received(), 1);
    if kill_server {
        engine.0.kill().unwrap();
        engine.0.wait().unwrap();
    }
    ai.release();
    let wait_completed = |root: &std::path::Path, task: &Value| {
        let db = database_path(root);
        let id = task["id"].as_str().unwrap();
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            let row = Repository::open_read_only(&db)
                .unwrap()
                .unwrap()
                .require(id)
                .unwrap();
            if row.status.is_terminal() {
                assert_eq!(row.status.as_str(), "COMPLETED", "{:?}", row.error);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "a tarefa {id} não saiu da fila global"
            );
            sleep(Duration::from_millis(50));
        }
    };
    wait_completed(second.path(), &queued);
    if let Some(tasks) = local_queue {
        for task in &tasks {
            wait_completed(first.path(), task);
        }
    }
    let received = ai.finish();
    assert_eq!(received.len(), expected.len() * 4);
    for (requests, objective) in received.as_chunks::<4>().0.iter().zip(expected) {
        assert!(
            requests[0]["input"].to_string().contains(objective),
            "fora de ordem: {objective}"
        );
    }
}

#[test]
fn http_cancel_running_task_advances_queue() {
    use common::{Server, TestProject, calls, text};
    use orchestrator_runtime::{repository::Repository, workspace::database_path};
    use serde_json::json;

    let dir = TestProject(project());
    let ai = Server::holding(
        vec![
            text("Resposta retida para o teste de cancelamento"),
            text("1. Gravar o resultado"),
            calls(&[("write_file", json!({"path":"resultado.txt","content":"certo"}))]),
            text(&json!({"status":"done","summary":"gravei","remaining":[],"question":"","options":[]}).to_string()),
            text(&json!({"approved":true,"score":1.0,"blocking_issues":[],"non_blocking_issues":[],"summary":"conferi"}).to_string()),
        ],
        0,
    );
    let mut engine = start_with_ai(dir.path(), &ai);
    let credential = wait_credential(&mut engine, &token_file(dir.path()));
    let addr = authority(&credential);
    let auth = workspace_auth(&credential);
    let submit = |objective: &str| {
        let (status, task) = post_json(
            addr,
            "/v1/tasks",
            &auth,
            &json!({"objective":objective}).to_string(),
        );
        assert_eq!(status, 202, "{task}");
        task
    };
    let first_objective = "Planeje a tarefa que será cancelada";
    let first = submit(first_objective);
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ai.is_holding() {
        assert!(
            Instant::now() < deadline,
            "a primeira tarefa não chegou ao planejador"
        );
        sleep(Duration::from_millis(25));
    }
    let second_objective = "Grave o resultado da tarefa que aguardava na fila";
    let second = submit(second_objective);
    assert_eq!(second["status"], "QUEUED");
    let first_id = first["id"].as_str().unwrap();
    let (status, cancelled) = post_json(
        addr,
        &format!("/v1/tasks/{first_id}/cancel"),
        &auth,
        "{\"reason\":\"mudança de plano\"}",
    );
    assert_eq!(status, 200, "{cancelled}");
    assert_eq!(cancelled["status"], "CANCELLED");
    assert_eq!(cancelled["error"], "mudança de plano");
    ai.release();

    let database = database_path(dir.path());
    let second_id = second["id"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let row = Repository::open(&database)
            .unwrap()
            .require(second_id)
            .unwrap();
        if row.status.is_terminal() {
            assert_eq!(row.status.as_str(), "COMPLETED", "{:?}", row.error);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "a fila não avançou após cancelar a tarefa ativa"
        );
        sleep(Duration::from_millis(50));
    }
    let requests = ai.finish();
    assert!(requests[0]["input"].to_string().contains(first_objective));
    assert!(requests[1]["input"].to_string().contains(second_objective));
}

#[test]
fn http_cancel_persists_reason_without_changing_terminal_status() {
    use orchestrator_runtime::{
        models::TaskRecord, repository::Repository, state::TaskState, workspace::database_path,
    };
    use serde_json::json;

    let dir = project();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let database = database_path(&root);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut finished = TaskRecord::new("Tarefa encerrada", &root.to_string_lossy());
    finished.status = TaskState::Failed;
    finished.error = Some("falha anterior".into());
    let queued = TaskRecord::new("Tarefa aguardando", &root.to_string_lossy());
    {
        let mut repo = Repository::open(&database).unwrap();
        repo.create(&finished).unwrap();
        let mut queued = queued.clone();
        queued.status = TaskState::Queued;
        repo.create(&queued).unwrap();
    }
    let mut engine = Engine::spawn(&mut server_command(&root));
    let credential = wait_credential(&mut engine, &token_file(&root));
    let addr = authority(&credential);
    let auth = workspace_auth(&credential);
    let cancel =
        |id: &str, body: &str| post_json(addr, &format!("/v1/tasks/{id}/cancel"), &auth, body);
    assert_eq!(cancel(&queued.id, "{").0, 400);
    assert_eq!(cancel(&queued.id, "{\"reason\":123}").0, 422);
    let (status, result) = cancel(&queued.id, "");
    assert_eq!(status, 200);
    assert_eq!(result["status"], "CANCELLED");
    assert_eq!(result["error"], "cancel requested by Engine Client");
    assert_eq!(result["cancel_requested"], true);

    let body = json!({"reason":"pedido do usuário"}).to_string();
    for _ in 0..2 {
        let (status, result) = cancel(&finished.id, &body);
        assert_eq!(status, 200);
        assert_eq!(result["status"], "FAILED");
        assert_eq!(
            result["error"],
            "falha anterior | cancel: pedido do usuário"
        );
        assert_eq!(result["cancel_requested"], true);
    }
    let saved = Repository::open(&database)
        .unwrap()
        .require(&finished.id)
        .unwrap();
    assert_eq!(saved.status, TaskState::Failed);
    assert!(saved.cancel_requested);
    assert_eq!(
        saved.error.as_deref(),
        Some("falha anterior | cancel: pedido do usuário")
    );
}

fn queue_regression(interrupted: bool) {
    use common::{Server, TestProject, calls, text};
    use orchestrator_runtime::{
        checkpoint::Owner, models::TaskRecord, repository::Repository, state::TaskState,
        workspace::database_path,
    };
    use serde_json::json;

    let dir = TestProject(project());
    let root = dunce::canonicalize(dir.path()).unwrap();
    let database = database_path(&root);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&database).unwrap();
    let mut front = TaskRecord::new("Tarefa interrompida", &root.to_string_lossy());
    if interrupted {
        front.status = TaskState::Executing;
        repo.create(&front).unwrap();
        let mut owner = Owner::claim(&root, &front.id).unwrap();
        fs::write(
            database
                .with_file_name("runs")
                .join(format!("{}.json", front.id)),
            b"{",
        )
        .unwrap();
        owner.park();
        drop(owner);
    }
    let objective = "Grave o arquivo da tarefa que aguardava na fila";
    let mut queued = TaskRecord::new(objective, &root.to_string_lossy());
    queued.status = TaskState::Queued;
    repo.create(&queued).unwrap();
    let ai = Server::holding(vec![
        text("1. Gravar o resultado"),
        calls(&[("write_file", json!({"path":"resultado.txt","content":"certo"}))]),
        text(&json!({"status":"done","summary":"gravei","remaining":[],"question":"","options":[]}).to_string()),
        text(&json!({"approved":true,"score":1.0,"blocking_issues":[],"non_blocking_issues":[],"summary":"conferi"}).to_string()),
    ], 0);
    let mut engine = start_with_ai(&root, &ai);
    if interrupted {
        let credential = wait_credential(&mut engine, &token_file(&root));
        let (status, body) = post_json(
            authority(&credential),
            &format!("/v1/tasks/{}/cancel", front.id),
            &workspace_auth(&credential),
            "{}",
        );
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["status"], "CANCELLED");
        let addr = authority(&credential);
        let (status, result) = exchange(
            addr,
            &format!("GET /v1/tasks/{}/result", front.id),
            addr,
            &workspace_auth(&credential),
        );
        assert_eq!(status, 200, "{result}");
        assert_eq!(result["status"], "CANCELLED");
        assert_eq!(
            result["warnings"],
            json!([
                "Não foi possível identificar os arquivos alterados: o ponto de retomada está ilegível."
            ])
        );
    } else {
        let control = wait_credential(
            &mut engine,
            &token_file(&root).with_file_name("engine-server-control.json"),
        );
        let auth = format!(
            "X-Orchestrator-Control-Token: {}\r\n",
            control["token"].as_str().unwrap()
        );
        assert_eq!(
            post_json(authority(&control), "/v1/shutdown", &auth, ""),
            (409, json!({"error":"work_active"}))
        );
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ai.is_holding() {
        assert!(
            Instant::now() < deadline,
            "a tarefa da fila não chegou ao modelo"
        );
        sleep(Duration::from_millis(25));
    }
    ai.release();
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let row = repo.require(&queued.id).unwrap();
        if row.status.is_terminal() {
            assert_eq!(row.status, TaskState::Completed, "{:?}", row.error);
            break;
        }
        assert!(Instant::now() < deadline, "a tarefa da fila não terminou");
        sleep(Duration::from_millis(25));
    }
    let requests = ai.finish();
    assert!(requests[0]["input"].to_string().contains(objective));
}

#[test]
fn shutdown_starts_ready_queue_head_and_refuses_to_stop() {
    queue_regression(false);
}

#[test]
fn http_cancel_interrupted_task_starts_queue_head() {
    queue_regression(true);
}

#[test]
fn shutdown_respects_queue_launch_reservation() {
    use orchestrator_runtime::{
        models::TaskRecord, repository::Repository, state::TaskState, workspace::database_path,
    };
    use serde_json::json;

    let dir = project();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let database = database_path(&root);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&database).unwrap();
    let mut task = TaskRecord::new("Tarefa com reserva de início", &root.to_string_lossy());
    task.status = TaskState::Queued;
    task.analysis = Some(json!({"queue_launch_at": chrono::Utc::now().timestamp() + 3600}));
    repo.create(&task).unwrap();
    let mut engine = Engine::spawn(&mut server_command(&root));
    let control = wait_credential(
        &mut engine,
        &token_file(&root).with_file_name("engine-server-control.json"),
    );
    let auth = format!(
        "X-Orchestrator-Control-Token: {}\r\n",
        control["token"].as_str().unwrap()
    );
    let shutdown = || post_json(authority(&control), "/v1/shutdown", &auth, "");
    assert_eq!(shutdown(), (409, json!({"error":"work_active"})));
    task.analysis = None;
    repo.save(&mut task).unwrap();
    let (status, body) = shutdown();
    assert_eq!(status, 202, "{body}");
    assert_eq!(body["queued_tasks"], 1);
}

#[test]
fn http_cancel_records_reason_for_completed_task_without_error() {
    use orchestrator_runtime::{
        models::TaskRecord, repository::Repository, state::TaskState, workspace::database_path,
    };
    use serde_json::json;

    let dir = project();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let database = database_path(&root);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&database).unwrap();
    let mut task = TaskRecord::new("Tarefa encerrada sem erro", &root.to_string_lossy());
    task.status = TaskState::Completed;
    repo.create(&task).unwrap();
    let mut engine = Engine::spawn(&mut server_command(&root));
    let credential = wait_credential(&mut engine, &token_file(&root));
    let reason = "pedido registrado após a conclusão";
    let (status, body) = post_json(
        authority(&credential),
        &format!("/v1/tasks/{}/cancel", task.id),
        &workspace_auth(&credential),
        &json!({"reason":reason}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "COMPLETED");
    assert_eq!(body["error"], reason);
    let saved = repo.require(&task.id).unwrap();
    assert!(saved.cancel_requested);
    assert_eq!(saved.error.as_deref(), Some(reason));
}

#[test]
fn scheduler_dispatches_two_queued_tasks_in_one_project() {
    use common::{Server, TestProject, text};
    use orchestrator_runtime::{
        models::TaskRecord, repository::Repository, state::TaskState, workspace::database_path,
    };
    use serde_json::json;

    let dir = TestProject(project());
    let root = dunce::canonicalize(dir.path()).unwrap();
    let config = root.join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("policies.json"),
        r#"{"max_parallel_tasks":2,"engine_server_global_max_parallel_tasks":2}"#,
    )
    .unwrap();
    let db = database_path(&root);
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&db).unwrap();
    let objectives = [
        "Planeje a alteração em primeira.txt",
        "Planeje a alteração em segunda.txt",
    ];
    let tasks = std::array::from_fn::<_, 2, _>(|index| {
        let mut task = TaskRecord::new(objectives[index], &root.to_string_lossy());
        task.status = TaskState::Queued;
        task.constraints.scope = vec![["primeira.txt", "segunda.txt"][index].into()];
        repo.create(&task).unwrap();
        task
    });
    let ai = Server::holding_first(vec![text("plano"), text("plano")], 2);
    let mut engine = start_with_ai(&root, &ai);
    let credential = wait_credential(&mut engine, &token_file(&root));
    let deadline = Instant::now() + Duration::from_secs(90);
    while !ai.is_holding() {
        assert!(
            Instant::now() < deadline,
            "as duas tarefas não chegaram juntas ao modelo"
        );
        sleep(Duration::from_millis(25));
    }
    for task in &tasks {
        assert_eq!(
            repo.require(&task.id).unwrap().status,
            TaskState::SelectingAgents
        );
        let (status, body) = post_json(
            authority(&credential),
            &format!("/v1/tasks/{}/cancel", task.id),
            &workspace_auth(&credential),
            &json!({"reason":"fim do teste"}).to_string(),
        );
        assert_eq!(status, 200, "{body}");
    }
    ai.release();
    let requests = ai.finish();
    for objective in objectives {
        assert!(
            requests
                .iter()
                .any(|body| body["input"].to_string().contains(objective))
        );
    }
}

#[cfg(unix)]
#[test]
fn server_exit_hands_off_two_queued_tasks_in_one_project() {
    use common::{Server, TestProject, text};
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    use orchestrator_runtime::{
        models::TaskRecord, repository::Repository, state::TaskState, workspace::database_path,
    };

    let dir = TestProject(project());
    let root = dunce::canonicalize(dir.path()).unwrap();
    let config = root.join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("policies.json"),
        r#"{"max_parallel_tasks":2,"engine_server_global_max_parallel_tasks":2}"#,
    )
    .unwrap();
    let database = database_path(&root);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&database).unwrap();
    let ai = Server::holding_first(vec![text("plano"), text("plano")], 2);
    let mut engine = start_with_ai(&root, &ai);
    let credential = wait_credential(&mut engine, &token_file(&root));
    let addr = authority(&credential);
    assert_eq!(exchange(addr, "GET /v1/engine", addr, "").0, 200);

    // Enfileira sem despertar o dispatcher e sinaliza a saída antes de retomá-lo.
    let pid = Pid::from_raw(engine.0.id() as i32);
    kill(pid, Signal::SIGSTOP).unwrap();
    let objectives = ["Planeje repasse-a.txt", "Planeje repasse-b.txt"];
    let tasks = std::array::from_fn::<_, 2, _>(|index| {
        let mut task = TaskRecord::new(objectives[index], &root.to_string_lossy());
        task.status = TaskState::Queued;
        task.constraints.scope = vec![["repasse-a.txt", "repasse-b.txt"][index].into()];
        repo.create(&task).unwrap();
        task
    });
    assert_eq!(ai.received(), 0);
    kill(pid, Signal::SIGINT).unwrap();
    kill(pid, Signal::SIGCONT).unwrap();
    wait_success(&mut engine, 60, "o servidor não encerrou após SIGINT");

    let deadline = Instant::now() + Duration::from_secs(90);
    while !ai.is_holding() {
        assert!(
            Instant::now() < deadline,
            "o encerramento não repassou as duas tarefas ao modelo"
        );
        sleep(Duration::from_millis(25));
    }
    for task in &tasks {
        assert_eq!(
            repo.require(&task.id).unwrap().status,
            TaskState::SelectingAgents
        );
    }
    ai.release();
    let requests = ai.finish();
    for objective in objectives {
        assert!(
            requests
                .iter()
                .any(|body| body["input"].to_string().contains(objective))
        );
    }
}

#[test]
fn shutdown_leaves_queue_durable_when_launch_fails() {
    use orchestrator_runtime::{
        models::TaskRecord, repository::Repository, state::TaskState, workspace::database_path,
    };

    let dir = common::TestProject(project());
    let root = dunce::canonicalize(dir.path()).unwrap();
    let database = database_path(&root);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut task = TaskRecord::new("Tarefa que deve continuar na fila", &root.to_string_lossy());
    task.status = TaskState::Queued;
    Repository::open(&database).unwrap().create(&task).unwrap();
    fs::write(database.with_file_name("logs"), b"not a directory").unwrap();
    let ai = common::Server::start(vec![]);
    let mut engine = start_with_ai(&root, &ai);
    let control = wait_credential(
        &mut engine,
        &token_file(&root).with_file_name("engine-server-control.json"),
    );
    let auth = format!(
        "X-Orchestrator-Control-Token: {}\r\n",
        control["token"].as_str().unwrap()
    );
    let (status, body) = post_json(authority(&control), "/v1/shutdown", &auth, "");
    assert_eq!(status, 202, "{body}");
    assert_eq!(body["status"], "shutting_down");
    assert_eq!(body["queued_tasks"], 1);
    assert!(
        body["warning"]
            .as_str()
            .is_some_and(|warning| !warning.is_empty())
    );
    wait_success(&mut engine, 60, "o servidor não encerrou");
    let saved = Repository::open(&database)
        .unwrap()
        .require(&task.id)
        .unwrap();
    assert_eq!(saved.status, TaskState::Queued);
    assert!(
        saved
            .analysis
            .as_ref()
            .is_none_or(|value| value.get("queue_launch_at").is_none())
    );
    assert!(ai.finish().is_empty());
}

#[test]
fn idle_shutdown_preserves_queue_when_launch_fails() {
    use orchestrator_runtime::{
        models::TaskRecord, repository::Repository, state::TaskState, workspace::database_path,
    };

    let dir = common::TestProject(project());
    let root = dunce::canonicalize(dir.path()).unwrap();
    let config = root.join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("policies.json"),
        r#"{"engine_server_idle_timeout_seconds":5}"#,
    )
    .unwrap();
    let database = database_path(&root);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut task = TaskRecord::new(
        "Tarefa que deve sobreviver à parada por ociosidade",
        &root.to_string_lossy(),
    );
    task.status = TaskState::Queued;
    Repository::open(&database).unwrap().create(&task).unwrap();
    fs::write(database.with_file_name("logs"), b"not a directory").unwrap();
    let ai = common::Server::start(vec![]);
    let mut engine = start_with_ai(&root, &ai);
    let publication = token_file(&root);
    wait_credential(&mut engine, &publication);
    wait_success(
        &mut engine,
        60,
        "a falha de lançamento impediu a parada por ociosidade",
    );
    assert!(!publication.exists());
    let saved = Repository::open(&database)
        .unwrap()
        .require(&task.id)
        .unwrap();
    assert_eq!(saved.status, TaskState::Queued);
    assert!(
        saved
            .analysis
            .as_ref()
            .is_none_or(|value| value.get("queue_launch_at").is_none())
    );
    assert!(ai.finish().is_empty());
}

#[test]
fn http_create_reports_invalid_policies_without_disclosing_contents() {
    use orchestrator_runtime::workspace::database_path;
    use serde_json::json;

    let dir = common::TestProject(project());
    let ai = common::Server::start(vec![]);
    let mut engine = start_with_ai(dir.path(), &ai);
    let credential = wait_credential(&mut engine, &token_file(dir.path()));
    let config = dir.path().join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    let marker = uuid::Uuid::new_v4().to_string();
    fs::write(config.join("policies.json"), format!("{{{marker}")).unwrap();
    let (status, body) = post_json(
        authority(&credential),
        "/v1/tasks",
        &workspace_auth(&credential),
        &json!({"objective":"Confira a falha de leitura das políticas"}).to_string(),
    );
    assert_eq!(status, 500);
    assert_eq!(body["error"], "workspace_operation_failed");
    assert!(!body.to_string().contains(&marker));
    assert!(
        body["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("policies.json"))
    );
    assert!(!database_path(dir.path()).exists());
    assert!(ai.finish().is_empty());
}

#[test]
fn http_cancel_preserves_other_columns_written_during_transition() {
    use orchestrator_runtime::{
        models::TaskRecord, repository::Repository, state::TaskState, workspace::database_path,
    };

    let root = project();
    let path = dunce::canonicalize(root.path()).unwrap();
    let database = database_path(&path);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut task = TaskRecord::new("Tarefa para cancelar", &path.to_string_lossy());
    task.status = TaskState::Queued;
    Repository::open(&database).unwrap().create(&task).unwrap();
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER cancel_updates_iteration AFTER UPDATE OF status ON tasks
         WHEN OLD.status <> NEW.status AND NEW.status = 'CANCELLED'
         BEGIN UPDATE tasks SET iteration = 7 WHERE id = NEW.id; END;",
        )
        .unwrap();
    let mut engine = Engine::spawn(&mut server_command(&path));
    let credential = wait_credential(&mut engine, &token_file(&path));
    let (status, body) = post_json(
        authority(&credential),
        &format!("/v1/tasks/{}/cancel", task.id),
        &workspace_auth(&credential),
        "{}",
    );
    assert_eq!(status, 200, "{body}");
    let saved = Repository::open(&database)
        .unwrap()
        .require(&task.id)
        .unwrap();
    assert_eq!(saved.status, TaskState::Cancelled);
    assert_eq!(saved.iteration, 7);
    assert_eq!(body["iteration"], 7);
}

#[test]
fn pending_create_blocks_shutdown_without_blocking_reads() {
    use orchestrator_runtime::{repository::Repository, workspace::database_path};
    use serde_json::json;

    let dir = common::TestProject(project());
    let database = database_path(dir.path());
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    drop(Repository::open(&database).unwrap());
    // Força uma falha determinística após o registro, sem invocar o modelo.
    fs::write(database.with_file_name("logs"), b"not a directory").unwrap();
    let ai = common::Server::start(vec![]);
    let mut engine = start_with_ai(dir.path(), &ai);
    let credential = wait_credential(&mut engine, &token_file(dir.path()));
    let control = wait_credential(
        &mut engine,
        &token_file(dir.path()).with_file_name("engine-server-control.json"),
    );
    let addr = authority(&credential);
    let auth = workspace_auth(&credential);
    let control = format!(
        "X-Orchestrator-Control-Token: {}\r\n",
        control["token"].as_str().unwrap()
    );
    let mut connection = rusqlite::Connection::open(&database).unwrap();
    // A transação é descartada antes de a thread ser aguardada, mesmo em caso de falha.
    std::thread::scope(|scope| {
        let transaction = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        let writer = scope.spawn(|| {
            post_json(
                addr,
                "/v1/tasks",
                &auth,
                &json!({"objective":"Confira a admissão durante o encerramento"}).to_string(),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let (status, info) = exchange(addr, "GET /v1/engine", addr, "");
            assert_eq!(status, 200);
            if info["activity"]["pending"] == 1 {
                assert_eq!(info["activity"]["running_global"], 0);
                break;
            }
            assert!(
                !writer.is_finished(),
                "a criação terminou antes de liberar a transação"
            );
            assert!(
                Instant::now() < deadline,
                "a criação não entrou em admissão"
            );
            sleep(Duration::from_millis(25));
        }
        assert_eq!(
            post_json(addr, "/v1/shutdown", &control, ""),
            (409, json!({"error":"work_active"}))
        );
        transaction.rollback().unwrap();
        let (status, body) = writer.join().unwrap();
        assert_eq!(status, 500, "{body}");
        assert_eq!(body["error"], "task_start_failed");
        assert!(body["task_id"].is_string());
    });
    assert!(ai.finish().is_empty());
}

#[test]
fn http_create_reports_id_if_process_cannot_start() {
    use orchestrator_runtime::{repository::Repository, workspace::database_path};
    use serde_json::json;

    let dir = common::TestProject(project());
    let ai = common::Server::start(vec![]);
    let database = database_path(dir.path());
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    fs::write(database.with_file_name("logs"), b"not a directory").unwrap();
    let mut engine = start_with_ai(dir.path(), &ai);
    let credential = wait_credential(&mut engine, &token_file(dir.path()));
    let objective = "Confira a falha de abertura do processo";
    let (status, body) = post_json(
        authority(&credential),
        "/v1/tasks",
        &workspace_auth(&credential),
        &json!({"objective": objective}).to_string(),
    );
    assert_eq!(status, 500, "{body}");
    assert_eq!(body["error"], "task_start_failed");
    let task = Repository::open(&database)
        .unwrap()
        .require(body["task_id"].as_str().unwrap())
        .unwrap();
    assert_eq!(task.prompt, objective);
    assert!(ai.finish().is_empty());
}

#[test]
fn head_engine_returns_headers_without_a_body() {
    let dir = project();
    let mut engine = Engine::spawn(&mut server_command(dir.path()));
    let credential = wait_credential(&mut engine, &token_file(dir.path()));
    let addr = authority(&credential);
    for (host, padding, expected) in [
        (addr, String::new(), "200"),
        ("invalid", String::new(), "403"),
        (addr, "X-Padding: a\r\n".repeat(70), "431"),
    ] {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .unwrap();
        write!(
            stream,
            "HEAD /v1/engine HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{padding}\r\n"
        )
        .unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        assert_eq!(head.split_whitespace().nth(1), Some(expected));
        assert!(body.is_empty(), "HEAD {expected} retornou corpo");
    }
}

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join(".orchestrator/runtime")).unwrap();
    dir
}

fn server_command(root: &std::path::Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_orchestrator-runtime-rs"));
    cmd.current_dir(root)
        .env(
            "ORCHESTRATOR_AI_HOST_CONFIG",
            root.join(".orchestrator/test-ai-host.env"),
        )
        .env_remove("ORCHESTRATOR_AI_HOST_URL")
        .env_remove("ORCHESTRATOR_AI_HOST_TOKEN")
        .env_remove("ORCHESTRATOR_AI_HOST_TOKEN_FILE")
        .env_remove("ORCHESTRATOR_AI_HOST_CA_FILE")
        .env_remove("ORCHESTRATOR_CHILD_AGENT")
        .env_remove("ORCHESTRATOR_PROJECT")
        .env_remove("ORCHESTRATOR_WORKSPACE")
        .env_remove("WORKSPACE_FOLDER_PATHS")
        .args(["server", "--port", "0", "--workspace"])
        .arg(root)
        .stdout(Stdio::null());
    cmd
}

fn token_file(root: &std::path::Path) -> std::path::PathBuf {
    root.join(".orchestrator/runtime/engine-server.json")
}

fn wait_credential(engine: &mut Engine, path: &std::path::Path) -> Value {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(bytes) = fs::read(path) {
            let credential = serde_json::from_slice(&bytes).unwrap();
            engine.remember_token(&credential);
            return credential;
        }
        assert!(engine.0.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline, "credencial não publicada");
        sleep(Duration::from_millis(20));
    }
}

fn authority(credential: &Value) -> &str {
    credential["endpoint"]
        .as_str()
        .unwrap()
        .strip_prefix("http://")
        .unwrap()
}

fn exchange(addr: &str, line: &str, host: &str, headers: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    write!(stream, "{line} HTTP/1.1\r\nHost: {host}\r\n{headers}\r\n").unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    (
        head.split_whitespace().nth(1).unwrap().parse().unwrap(),
        serde_json::from_str(body).unwrap(),
    )
}

#[test]
fn workspace_tokens_are_isolated_and_web_requests_are_checked() {
    let first = project();
    let second = project();
    let mut engine = Engine::spawn(
        server_command(first.path())
            .arg("--workspace")
            .arg(second.path()),
    );
    let a = wait_credential(&mut engine, &token_file(first.path()));
    let b = wait_credential(&mut engine, &token_file(second.path()));
    let addr = authority(&a);
    let a_token = a["token"].as_str().unwrap();
    let b_token = b["token"].as_str().unwrap();
    assert!(a_token != b_token);
    let workspace = b["workspace_id"].as_str().unwrap();
    let header = format!("X-Orchestrator-Workspace: {workspace}\r\n");
    let request = |headers: &str| exchange(addr, "GET /v1/workspaces", addr, headers);
    assert_eq!(
        request(&header),
        (403, serde_json::json!({"error":"workspace_token_required"}))
    );
    assert_eq!(
        request(&format!("{header}Authorization: Bearer {a_token}\r\n")),
        (
            403,
            serde_json::json!({"error":"workspace_token_scope_mismatch"})
        )
    );
    let b_auth = format!("{header}Authorization: Bearer {b_token}\r\n");
    let (status, body) = request(&b_auth);
    assert_eq!(status, 200);
    assert_eq!(body["workspaces"].as_array().unwrap().len(), 1);
    assert_eq!(body["workspaces"][0]["id"], workspace);
    assert!(!body.to_string().contains(b_token));

    let info = |headers: &str| exchange(addr, "GET /v1/engine", addr, headers);
    let (status, public) = info("");
    assert_eq!(status, 200);
    assert_eq!(
        public["activity"],
        serde_json::json!({"running_global":0,"pending":0,"workspaces":2,"global_limit":4})
    );
    let (status, scoped) = info(&b_auth);
    assert_eq!(status, 200);
    let counts = scoped["activity"]["running_by_workspace"]
        .as_object()
        .unwrap();
    assert_eq!(counts.len(), 1);
    assert_eq!(counts[workspace], 0);
    let control = wait_credential(
        &mut engine,
        &token_file(first.path()).with_file_name("engine-server-control.json"),
    );
    let control_token = control["token"].as_str().unwrap();
    let (status, global) = info(&format!(
        "X-Orchestrator-Control-Token: {control_token}\r\n"
    ));
    assert_eq!(status, 200);
    let counts = global["activity"]["running_by_workspace"]
        .as_object()
        .unwrap();
    assert_eq!(counts.len(), 2);
    assert_eq!(counts[workspace], 0);
    assert_eq!(counts[a["workspace_id"].as_str().unwrap()], 0);
    assert_eq!(
        info(&format!("{header}Authorization: Bearer {a_token}\r\n")).0,
        403
    );
    assert_eq!(
        info(&format!("{b_auth}X-Orchestrator-Control-Token:\r\n")).0,
        403
    );

    assert_eq!(exchange(addr, "GET /v1/engine", "invalid", "").0, 403);
    for suffix in [".invalid", "@invalid", "/extra"] {
        let origin = format!("http://localhost{suffix}");
        assert_eq!(
            exchange(
                addr,
                "GET /v1/engine",
                addr,
                &format!("Origin: {origin}\r\n")
            )
            .0,
            403
        );
    }
    assert_eq!(exchange(addr, "POST /v1/workspaces", addr, "").0, 415);
    assert_eq!(
        exchange(
            addr,
            "POST /v1/workspaces",
            addr,
            "Content-Type: application/json\r\nContent-Length: 65537\r\n"
        )
        .0,
        413
    );
    assert_eq!(
        exchange(
            addr,
            "POST /v1/workspaces",
            addr,
            "Content-Type: application/json\r\n"
        )
        .1["error"],
        "control_token_required"
    );
    let mut stalled = TcpStream::connect(addr).unwrap();
    stalled
        .write_all(b"GET /v1/engine HTTP/1.1\r\nHost: ")
        .unwrap();
    assert_eq!(exchange(addr, "GET /v1/engine", addr, "").0, 200);
}

fn python_publication(
    root: &std::path::Path,
    owner: Option<u32>,
) -> (std::net::TcpListener, Value) {
    let path = token_file(root);
    let mut previous = Engine(server_command(root).spawn().unwrap(), None, Vec::new());
    let mut record = wait_credential(&mut previous, &path);
    previous.0.kill().unwrap();
    previous.0.wait().unwrap();
    fs::remove_file(path.with_file_name("engine-server.lock")).unwrap();
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    record["endpoint"] = format!("http://{}", listener.local_addr().unwrap()).into();
    if let Some(owner) = owner {
        record["pid"] = owner.into();
    }
    fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();
    (listener, record)
}

#[test]
fn stale_python_publication_with_silent_reused_port_is_replaced() {
    let dir = project();
    let (_silent_listener, previous) = python_publication(dir.path(), None);
    let mut engine = Engine::spawn(&mut server_command(dir.path()));
    let path = token_file(dir.path());
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(bytes) = fs::read(&path) {
            let record: Value = serde_json::from_slice(&bytes).unwrap();
            if record["pid"] == engine.0.id() {
                assert!(record["token"] != previous["token"]);
                let addr = authority(&record);
                assert_eq!(exchange(addr, "GET /v1/engine", addr, "").0, 200);
                break;
            }
        }
        assert!(
            engine.0.try_wait().unwrap().is_none(),
            "publicação antiga impediu o início"
        );
        assert!(Instant::now() < deadline, "credencial nova não publicada");
        sleep(Duration::from_millis(20));
    }
}

#[test]
fn slow_registration_does_not_block_another_workspace() {
    let first = project();
    let second = project();
    let (silent_listener, previous) = python_publication(second.path(), Some(std::process::id()));
    silent_listener.set_nonblocking(true).unwrap();
    let mut engine = Engine::spawn(&mut server_command(first.path()));
    let path = token_file(first.path());
    let workspace = wait_credential(&mut engine, &path);
    let control = wait_credential(
        &mut engine,
        &path.with_file_name("engine-server-control.json"),
    );
    let addr = authority(&control);
    let body = serde_json::json!({"path": second.path()}).to_string();
    let token = control["token"].as_str().unwrap();
    let mut registration = TcpStream::connect(addr).unwrap();
    registration
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    write!(registration, "POST /v1/workspaces HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Orchestrator-Control-Token: {token}\r\n\r\n{body}", body.len()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut probe = loop {
        match silent_listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "sonda não conectou");
                sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("falha ao aceitar sonda: {error}"),
        }
    };
    probe.set_nonblocking(false).unwrap();
    probe
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut header = Vec::new();
    while !header.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        probe.read_exact(&mut byte).unwrap();
        header.push(byte[0]);
    }
    let headers = format!(
        "X-Orchestrator-Workspace: {}\r\nAuthorization: Bearer {}\r\n",
        workspace["workspace_id"].as_str().unwrap(),
        workspace["token"].as_str().unwrap()
    );
    assert_eq!(exchange(addr, "GET /v1/workspaces", addr, &headers).0, 200);
    // Depois da consulta, permita que a sonda termine. Se a consulta esperou pela
    // sonda, o socket já estará fechado e não há como concluir este protocolo.
    probe.set_nonblocking(true).unwrap();
    assert_eq!(
        probe.peek(&mut [0]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    probe.set_nonblocking(false).unwrap();
    probe.write_all(b"resposta inconclusiva").unwrap();
    probe.shutdown(std::net::Shutdown::Write).unwrap();
    let mut reply = String::new();
    registration.read_to_string(&mut reply).unwrap();
    assert_eq!(reply.split_whitespace().nth(1), Some("409"));
    let retained: Value =
        serde_json::from_slice(&fs::read(token_file(second.path())).unwrap()).unwrap();
    assert!(retained == previous);
}

#[test]
fn live_workspace_is_not_replaced_but_crashed_workspace_is() {
    let dir = project();
    let path = token_file(dir.path());
    let mut first = Engine(
        server_command(dir.path()).spawn().unwrap(),
        None,
        Vec::new(),
    );
    let old = wait_credential(&mut first, &path);
    let result = server_command(dir.path()).output().unwrap();
    assert!(!result.status.success());
    let stderr = String::from_utf8(result.stderr).unwrap();
    assert!(stderr.contains(old["endpoint"].as_str().unwrap()));
    assert!(!stderr.contains(old["token"].as_str().unwrap()));
    let unchanged: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(old == unchanged);
    first.0.kill().unwrap();
    first.0.wait().unwrap();
    assert!(path.is_file());
    let mut next = Engine(
        server_command(dir.path()).spawn().unwrap(),
        None,
        Vec::new(),
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(bytes) = fs::read(&path) {
            let actual: Value = serde_json::from_slice(&bytes).unwrap();
            if actual["pid"] == next.0.id() && actual["token"] != old["token"] {
                assert_eq!(
                    exchange(authority(&actual), "GET /v1/engine", authority(&actual), "").0,
                    200
                );
                break;
            }
        }
        assert!(next.0.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline);
        sleep(Duration::from_millis(20));
    }
}
