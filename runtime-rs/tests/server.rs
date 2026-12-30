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

struct Engine(Child);

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn engine_handshake_and_controlled_shutdown() {
    let project = tempfile::tempdir().unwrap();
    let runtime = project.path().join(".orchestrator/runtime");
    fs::create_dir_all(&runtime).unwrap();
    let mut engine = Engine(
        Command::new(env!("CARGO_BIN_EXE_orchestrator-runtime-rs"))
            .current_dir(project.path())
            .args(["server", "--port", "0", "--workspace"])
            .arg(project.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let control = runtime.join("engine-server-control.json");
    let deadline = Instant::now() + Duration::from_secs(60);
    let registration: Value = loop {
        if let Ok(bytes) = fs::read(&control)
            && let Ok(value) = serde_json::from_slice::<Value>(&bytes)
        {
            break value;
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
    assert!(!capabilities.iter().any(|value| value == "websocket"));
    assert!(body["activity"].is_object());
    let token = registration["token"].as_str().unwrap();
    assert!(!response.contains(token));
    let response = request(
        "POST /v1/shutdown",
        &format!(
            "Content-Type: application/json\r\nContent-Length: 0\r\nX-Orchestrator-Control-Token: {token}\r\n"
        ),
    );
    assert_eq!(response.split_whitespace().nth(1), Some("202"));
    assert!(!response.contains(token));
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = engine.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < deadline, "o Engine Server não encerrou");
        sleep(Duration::from_millis(20));
    }
    let mut stdout = String::new();
    let mut stderr = String::new();
    engine
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    engine
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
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
        r#"{"engine_server_idle_timeout_seconds":2}"#,
    )
    .unwrap();
    let mut engine = Engine(server_command(dir.path()).spawn().unwrap());
    let workspace = token_file(dir.path());
    let control = workspace.with_file_name("engine-server-control.json");
    let credential = wait_credential(&mut engine, &control);
    assert_eq!(credential["scope"], "daemon-control");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = engine.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "servidor não encerrou por ociosidade"
        );
        sleep(Duration::from_millis(25));
    }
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
    let mut engine = Engine(server_command(dir.path()).spawn().unwrap());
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
    let mut engine = Engine(server_command(dir.path()).spawn().unwrap());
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
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        if let Some(status) = engine.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "cliente com pedido incompleto atrasou o encerramento"
        );
        sleep(Duration::from_millis(25));
    }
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
        r#"{"engine_server_idle_timeout_seconds":2}"#,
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
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ai.is_holding() {
        assert!(task.0.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline, "modelo não recebeu a tarefa");
        sleep(Duration::from_millis(25));
    }
    let mut engine = Engine(server_command(dir.path()).spawn().unwrap());
    let control_path = token_file(dir.path()).with_file_name("engine-server-control.json");
    let control = wait_credential(&mut engine, &control_path);
    let addr = authority(&control);
    let token = control["token"].as_str().unwrap();
    let headers =
        format!("Content-Type: application/json\r\nX-Orchestrator-Control-Token: {token}\r\n");
    let shutdown = || exchange(addr, "POST /v1/shutdown", addr, &headers);
    assert_eq!(shutdown(), (409, json!({"error":"work_active"})));
    // Deixe transcorrer mais do que o limite sem fazer pedidos ao Engine.
    let until = Instant::now() + Duration::from_secs(3);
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
    let mut engine = Engine(server_command(dir.path()).spawn().unwrap());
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
    let second = project();
    let mut engine = Engine(server_command(first.path()).spawn().unwrap());
    let path = token_file(first.path());
    let control = wait_credential(
        &mut engine,
        &path.with_file_name("engine-server-control.json"),
    );
    let workspace = wait_credential(&mut engine, &path);
    let addr = authority(&control);
    let body = serde_json::json!({"path": second.path()}).to_string();
    let register = |token: &str| {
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
    let rejected = register(workspace_token);
    assert_eq!(rejected.split_whitespace().nth(1), Some("403"));
    assert!(!rejected.contains(workspace_token));
    assert!(!token_file(second.path()).exists());
    let control_token = control["token"].as_str().unwrap();
    let accepted = register(control_token);
    assert_eq!(accepted.split_whitespace().nth(1), Some("201"));
    let other = wait_credential(&mut engine, &token_file(second.path()));
    assert!(!accepted.contains(control_token));
    assert!(!accepted.contains(other["token"].as_str().unwrap()));
    let record: Value = serde_json::from_str(accepted.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(record["workspace"]["id"], other["workspace_id"]);
}

#[test]
fn oversized_headers_and_deferred_routes_have_explicit_errors() {
    let dir = project();
    let mut engine = Engine(server_command(dir.path()).spawn().unwrap());
    let credential = wait_credential(&mut engine, &token_file(dir.path()));
    let addr = authority(&credential);
    let headers = "X-Padding: a\r\n".repeat(70);
    assert_eq!(exchange(addr, "GET /v1/engine", addr, &headers).0, 431);
    let id = credential["workspace_id"].as_str().unwrap();
    let token = credential["token"].as_str().unwrap();
    let auth = format!("X-Orchestrator-Workspace: {id}\r\nAuthorization: Bearer {token}\r\n");
    let post = format!("{auth}Content-Type: application/json\r\n");
    for (line, headers) in [
        ("POST /v1/tasks", post.clone()),
        ("POST /v1/tasks/missing/cancel", post),
        ("GET /v1/events", format!("{auth}Upgrade: websocket\r\n")),
    ] {
        assert_eq!(
            exchange(addr, line, addr, &headers),
            (501, serde_json::json!({"error":"not_implemented"}))
        );
    }
}

#[test]
fn corrupt_workspace_database_does_not_break_other_projects() {
    let broken = project();
    let healthy = project();
    let database = broken.path().join(".orchestrator/data/orchestrator.db");
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    fs::write(database, b"not a SQLite database").unwrap();
    let mut engine = Engine(
        server_command(broken.path())
            .arg("--workspace")
            .arg(healthy.path())
            .spawn()
            .unwrap(),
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
}

#[cfg(unix)]
#[test]
fn sigint_cleans_up_both_credentials() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };

    let dir = project();
    let mut engine = Engine(server_command(dir.path()).spawn().unwrap());
    let workspace = token_file(dir.path());
    let control = workspace.with_file_name("engine-server-control.json");
    let credential = wait_credential(&mut engine, &control);
    let addr = authority(&credential);
    assert_eq!(exchange(addr, "GET /v1/engine", addr, "").0, 200);
    kill(Pid::from_raw(engine.0.id() as i32), Signal::SIGINT).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = engine.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "servidor não encerrou após SIGINT"
        );
        sleep(Duration::from_millis(25));
    }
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
fn head_engine_returns_headers_without_a_body() {
    let dir = project();
    let mut engine = Engine(server_command(dir.path()).spawn().unwrap());
    let credential = wait_credential(&mut engine, &token_file(dir.path()));
    let addr = authority(&credential);
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    write!(
        stream,
        "HEAD /v1/engine HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    assert_eq!(head.split_whitespace().nth(1), Some("200"));
    assert!(body.is_empty());
}

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join(".orchestrator/runtime")).unwrap();
    dir
}

fn server_command(root: &std::path::Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_orchestrator-runtime-rs"));
    cmd.current_dir(root)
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
            return serde_json::from_slice(&bytes).unwrap();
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
    let mut engine = Engine(
        server_command(first.path())
            .arg("--workspace")
            .arg(second.path())
            .spawn()
            .unwrap(),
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
    let (status, body) = request(&format!("{header}Authorization: Bearer {b_token}\r\n"));
    assert_eq!(status, 200);
    assert_eq!(body["workspaces"].as_array().unwrap().len(), 1);
    assert_eq!(body["workspaces"][0]["id"], workspace);
    assert!(!body.to_string().contains(b_token));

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
    let mut previous = Engine(server_command(root).spawn().unwrap());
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
    let mut engine = Engine(server_command(dir.path()).spawn().unwrap());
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
    let mut engine = Engine(server_command(first.path()).spawn().unwrap());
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
    let mut first = Engine(server_command(dir.path()).spawn().unwrap());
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
    let mut next = Engine(server_command(dir.path()).spawn().unwrap());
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
