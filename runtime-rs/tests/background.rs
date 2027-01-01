//! O executável como o Claude o usa: pelo MCP e em segundo plano, contra um ai-host de mentira.

mod common;

use common::{Reply, Server, TestProject, calls, text};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, ChildStdout, Command, Output, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

struct TestChild(Child);

trait SpawnGuarded {
    fn spawn_guarded(&mut self) -> std::io::Result<TestChild>;
}

impl SpawnGuarded for Command {
    fn spawn_guarded(&mut self) -> std::io::Result<TestChild> {
        self.spawn().map(TestChild)
    }
}

impl std::ops::Deref for TestChild {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}

impl std::ops::DerefMut for TestChild {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl TestChild {
    fn wait_with_output(mut self) -> std::io::Result<Output> {
        std::thread::scope(|scope| {
            fn read(pipe: Option<impl Read>) -> std::io::Result<Vec<u8>> {
                let mut bytes = Vec::new();
                if let Some(mut pipe) = pipe {
                    pipe.read_to_end(&mut bytes)?;
                }
                Ok(bytes)
            }
            drop(self.stdin.take());
            let stdout = self.stdout.take();
            let stderr = self.stderr.take();
            let stdout = scope.spawn(move || read(stdout));
            let stderr = scope.spawn(move || read(stderr));
            let status = self.wait()?;
            Ok(Output {
                status,
                stdout: stdout.join().unwrap()?,
                stderr: stderr.join().unwrap()?,
            })
        })
    }
}

impl Drop for TestChild {
    fn drop(&mut self) {
        if !matches!(self.try_wait(), Ok(Some(_))) {
            let _ = self.kill();
            let _ = self.wait();
        }
    }
}

fn project() -> TestProject {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join(".orchestrator")).unwrap();
    TestProject(dir)
}

fn replies() -> Vec<Reply> {
    let done = json!({
        "status": "done", "summary": "gravei", "remaining": [], "question": "", "options": [],
    });
    let approved = json!({
        "approved": true, "score": 1.0, "blocking_issues": [], "non_blocking_issues": [],
        "summary": "conferi",
    });
    vec![
        text("1. gravar"),
        calls(&[(
            "write_file",
            json!({"path": "valor.txt", "content": "certo"}),
        )]),
        text(&done.to_string()),
        text(&approved.to_string()),
    ]
}

fn command(project: &Path, url: &str) -> Command {
    let config = project.join(".orchestrator/data/ai-host.env");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    let lines = format!("ORCHESTRATOR_AI_HOST_URL={url}\nORCHESTRATOR_AI_HOST_TOKEN=segredo\n");
    fs::write(&config, lines).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_orchestrator-runtime-rs"));
    command
        .current_dir(project)
        .env("ORCHESTRATOR_AI_HOST_CONFIG", config)
        .env_remove("ORCHESTRATOR_AI_HOST_URL")
        .env_remove("ORCHESTRATOR_AI_HOST_TOKEN")
        .env_remove("ORCHESTRATOR_AI_HOST_TOKEN_FILE")
        .env_remove("ORCHESTRATOR_AI_HOST_CA_FILE")
        .env_remove("ORCHESTRATOR_CHILD_AGENT")
        .env_remove("ORCHESTRATOR_PROJECT")
        .env_remove("ORCHESTRATOR_WORKSPACE")
        .env_remove("WORKSPACE_FOLDER_PATHS");
    command
}

fn json_of(output: &Output) -> Value {
    let error = String::from_utf8_lossy(&output.stderr);
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| panic!("{e}: {error}"))
}

fn query(project: &Path, what: &str, id: &str) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_orchestrator-runtime-rs"))
        .args(["task", what, id, "--project"])
        .arg(project)
        .output();
    json_of(&output.unwrap())
}

fn wait_for_the_end(project: &Path, id: &str) -> Value {
    let started = Instant::now();
    loop {
        let status = query(project, "status", id);
        if status["terminal"] == true {
            return status;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{status}");
        sleep(Duration::from_millis(100));
    }
}

fn assert_delivered(project: &Path, id: &str) {
    let status = wait_for_the_end(project, id);
    let result = query(project, "result", id);
    assert_eq!(status["status"], "COMPLETED", "{result}");
    assert_eq!(result["report"], "gravei", "{result}");
    assert_eq!(result["changed_files"], json!(["valor.txt"]));
    assert_eq!(result["validation"]["status"], "approved");
    assert_eq!(fs::read(project.join("valor.txt")).unwrap(), b"certo");
}

struct Client {
    server: TestChild,
    output: BufReader<ChildStdout>,
}

impl Client {
    fn open(mut command: Command) -> Self {
        command
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut server = command.spawn_guarded().unwrap();
        let output = BufReader::new(server.stdout.take().unwrap());
        Self { server, output }
    }

    fn write(&mut self, line: &str) {
        writeln!(self.server.stdin.as_mut().unwrap(), "{line}").unwrap();
    }

    fn receive(&mut self) -> Value {
        let mut reply = String::new();
        self.output.read_line(&mut reply).unwrap();
        serde_json::from_str(&reply).unwrap()
    }

    fn send(&mut self, line: &str) -> Value {
        self.write(line);
        self.receive()
    }

    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.send(
            &json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params}).to_string(),
        )
    }

    /// O conteúdo da ferramenta e se ela falhou.
    fn call(&mut self, name: &str, arguments: Value) -> (String, bool) {
        let reply = self.ask("tools/call", json!({"name": name, "arguments": arguments}));
        let result = &reply["result"];
        let text = result["content"][0]["text"].as_str();
        let text = text.unwrap_or_else(|| panic!("{reply}")).to_owned();
        (text, result["isError"].as_bool().unwrap())
    }

    fn ok(&mut self, name: &str, arguments: Value) -> Value {
        let (text, failed) = self.call(name, arguments);
        assert!(!failed, "{text}");
        serde_json::from_str(&text).unwrap()
    }

    /// Encerra o servidor e tudo que desce dele, como faz quem pausa a sessão.
    fn kill_tree(mut self) {
        let pid = self.server.id().to_string();
        let mut kill = if cfg!(windows) {
            let mut kill = Command::new("taskkill");
            kill.args(["/T", "/F", "/PID", &pid]);
            kill
        } else {
            let mut kill = Command::new("kill");
            kill.args(["-9", "--", &format!("-{pid}")]);
            kill
        };
        assert!(kill.output().unwrap().status.success());
        self.server.wait().unwrap();
    }
}

#[test]
fn node_runtime_install_reports_the_real_binary_identity() {
    let root = tempfile::tempdir().unwrap();
    let launcher = Path::new(env!("CARGO_MANIFEST_DIR")).join("../bin/orchestrator.js");
    let original = env!("CARGO_BIN_EXE_orchestrator-runtime-rs");
    let destination = root
        .path()
        .join(".orchestrator-ia/bin")
        .join(Path::new(original).file_name().unwrap());
    let node = || {
        let mut command = Command::new("node");
        command
            .arg(&launcher)
            .current_dir(root.path())
            .env("HOME", root.path())
            .env("USERPROFILE", root.path())
            .env("ORCHESTRATOR_RUNTIME_BIN", &destination);
        command
    };
    let installed = node()
        .args(["runtime", "install", "--from", original])
        .output()
        .unwrap();
    assert!(installed.status.success(), "{installed:?}");
    let identity = Command::new(&destination).arg("identity").output().unwrap();
    assert!(identity.status.success(), "{identity:?}");
    let identity = json_of(&identity);
    let status = node().args(["runtime", "status"]).output().unwrap();
    assert!(status.status.success(), "{status:?}");
    let stdout = String::from_utf8(status.stdout).unwrap();
    for field in ["runtime_version", "code_fingerprint"] {
        assert!(
            stdout.contains(identity[field].as_str().unwrap()),
            "{stdout}"
        );
    }
}

#[test]
fn node_launcher_initializes_mcp_and_reports_the_same_identity() {
    let project = project();
    let catalog = json!({"data": [{"id": "claude/default"}, {"id": "codex/default"}]});
    let host = Server::start(vec![(200, catalog.clone()), (200, catalog)]);
    let config = project.path().join(".orchestrator/data/ai-host.env");
    let _configured = command(project.path(), &host.url);
    let launcher = Path::new(env!("CARGO_MANIFEST_DIR")).join("../bin/orchestrator.js");
    let home = tempfile::tempdir().unwrap();
    let node = || {
        let mut command = Command::new("node");
        command
            .arg(&launcher)
            .current_dir(project.path())
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("ORCHESTRATOR_AI_HOST_CONFIG", &config)
            .env_remove("ORCHESTRATOR_AI_HOST_URL")
            .env_remove("ORCHESTRATOR_AI_HOST_TOKEN")
            .env_remove("ORCHESTRATOR_AI_HOST_TOKEN_FILE")
            .env_remove("ORCHESTRATOR_AI_HOST_CA_FILE")
            .env(
                "ORCHESTRATOR_RUNTIME_BIN",
                env!("CARGO_BIN_EXE_orchestrator-runtime-rs"),
            );
        command
    };
    let status = node().args(["runtime", "status"]).output().unwrap();
    assert!(status.status.success(), "{status:?}");
    let status_text = String::from_utf8(status.stdout).unwrap();
    assert!(
        status_text
            .lines()
            .any(|line| line == "ai-host: configurado")
    );
    assert!(!status_text.contains(&host.url));
    assert!(!status_text.contains("segredo"));
    let mut server = node()
        .args(["mcp", "serve", "--transport", "stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn_guarded()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let stdout = server.stdout.take().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let mut ask = |message: Value| -> Value {
        writeln!(stdin, "{message}").unwrap();
        let line = receive
            .recv_timeout(Duration::from_secs(60))
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap_or_else(|error| panic!("{error}: {line}"))
    };
    let initialize = ask(json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-11-25"}
    }));
    assert_eq!(initialize["id"], 1);
    assert!(initialize["result"]["serverInfo"].is_object());
    let handshake = ask(json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "orchestrator_handshake", "arguments": {}}
    }));
    let identity: Value =
        serde_json::from_str(handshake["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let agents = ask(json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": {"name": "orchestrator_agents", "arguments": {}}
    }));
    let expected: Value =
        serde_json::from_str(agents["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(expected["agents"].is_array());
    let catalog = node().args(["agents", "--json"]).output().unwrap();
    assert!(
        catalog.status.success(),
        "{}",
        String::from_utf8_lossy(&catalog.stderr)
    );
    assert_eq!(json_of(&catalog), expected);
    host.finish();
    drop(stdin);
    let output = node().args(["version", "--json"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let version = json_of(&output);
    assert!(version["code_fingerprint"].is_string());
    assert_eq!(version["code_fingerprint"], identity["code_fingerprint"]);
    assert_eq!(version["runtime_version"], identity["runtime_version"]);
}

#[test]
fn run_accepts_an_option_name_as_the_literal_prompt() {
    let dir = project();
    let host = Server::start(replies());
    let output = command(dir.path(), &host.url)
        .args(["run", "--prompt", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let tasks = command(dir.path(), &host.url)
        .args(["task", "list", "--json"])
        .output()
        .unwrap();
    assert!(tasks.status.success(), "{tasks:?}");
    assert_eq!(json_of(&tasks)[0]["prompt"], "--dry-run");
    host.finish();
}

fn git(project: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .current_dir(project)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

/// Derruba quem executa a tarefa, sem aviso, como o Windows faz ao fechar a sessão.
fn kill_worker(project: &Path, id: &str) {
    let logs = query(project, "logs", id);
    let mut signal = logs.as_array().unwrap().iter();
    let signal = signal
        .rfind(|e| e["type"] == "loop_progress")
        .expect("sem sinal");
    let pid = signal["data"]["pid"].to_string();
    let mut kill = if cfg!(windows) {
        let mut kill = Command::new("taskkill");
        kill.args(["/F", "/PID", &pid]);
        kill
    } else {
        let mut kill = Command::new("kill");
        kill.args(["-9", &pid]);
        kill
    };
    let output = kill.output().unwrap();
    assert!(output.status.success(), "{pid}: {output:?}");
}

fn wait_for(what: &str, ready: impl FnMut() -> bool) {
    wait_for_with_timeout(what, Duration::from_secs(30), ready);
}

fn wait_for_with_timeout(what: &str, timeout: Duration, mut ready: impl FnMut() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(started.elapsed() < timeout, "{what}");
        sleep(Duration::from_millis(20));
    }
}

#[test]
fn interrupted_mcp_status_suggests_cancel_without_a_recoverable_checkpoint() {
    use orchestrator_runtime::{
        checkpoint::{Checkpoint, Owner},
        models::TaskRecord,
        repository::Repository,
        state::TaskState,
        workspace::database_path,
    };

    for (iteration, checkpoint, expected) in [
        (0, None, "orchestrator_resume"),
        (1, None, "orchestrator_cancel"),
        (1, Some(false), "orchestrator_cancel"),
        (1, Some(true), "orchestrator_resume"),
    ] {
        let dir = project();
        let path = dir.path();
        let host = Server::start(vec![]);
        let database = database_path(path);
        fs::create_dir_all(database.parent().unwrap()).unwrap();
        let mut repo = Repository::open(&database).unwrap();
        let mut task = TaskRecord::new("Tarefa interrompida", &path.to_string_lossy());
        task.status = TaskState::Planning;
        task.iteration = iteration;
        repo.create(&task).unwrap();
        let mut owner = Owner::claim(path, &task.id).unwrap();
        owner.park();
        drop(owner);
        match checkpoint {
            Some(true) => Checkpoint::default().save(path, &task.id).unwrap(),
            Some(false) => fs::write(
                database
                    .with_file_name("runs")
                    .join(format!("{}.json", task.id)),
                b"{",
            )
            .unwrap(),
            None => (),
        }
        let mut client = Client::open(command(path, &host.url));
        let status = client.ok(
            "orchestrator_status",
            json!({"task_id": task.id, "wait_seconds": 0}),
        );
        assert_eq!(status["interrupted"], true, "{status}");
        assert_eq!(status["next_action"], expected, "{status}");
        assert!(
            status["message"].as_str().unwrap().contains(expected),
            "{status}"
        );
        assert!(host.finish().is_empty());
    }
}

#[test]
fn mcp_status_waits_through_an_exclusive_database_lock() {
    use orchestrator_runtime::{
        models::TaskRecord, repository::Repository, state::TaskState, workspace::database_path,
    };
    use std::sync::mpsc;

    let dir = project();
    let path = dir.path();
    let host = Server::start(vec![]);
    let database = database_path(path);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut task = TaskRecord::new("Consulta com banco ocupado", &path.to_string_lossy());
    task.status = TaskState::Completed;
    Repository::open(&database).unwrap().create(&task).unwrap();

    for wait in [None, Some(10)] {
        let writer = rusqlite::Connection::open(&database).unwrap();
        writer
            .execute_batch("PRAGMA journal_mode=DELETE; BEGIN EXCLUSIVE")
            .unwrap();
        let mut client = Client::open(command(path, &host.url));
        let mut arguments = json!({"task_id": task.id});
        if let Some(seconds) = wait {
            arguments["wait_seconds"] = json!(seconds);
        }
        std::thread::scope(|scope| {
            let (sent, issued) = mpsc::channel();
            let (reply, received) = mpsc::channel();
            scope.spawn(move || {
                client.write(
                    &json!({
                        "jsonrpc": "2.0", "id": 10, "method": "tools/call",
                        "params": {"name": "orchestrator_status", "arguments": arguments}
                    })
                    .to_string(),
                );
                sent.send(()).unwrap();
                reply.send(client.receive()).unwrap();
            });
            issued.recv_timeout(Duration::from_secs(30)).unwrap();
            let early = received.recv_timeout(Duration::from_millis(750));
            writer.execute_batch("COMMIT").unwrap();
            let response =
                early.unwrap_or_else(|_| received.recv_timeout(Duration::from_secs(30)).unwrap());
            assert_eq!(response["result"]["isError"], false, "{response}");
            let status: Value =
                serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            assert_eq!(status["status"], "COMPLETED", "{status}");
        });
    }
    assert!(host.finish().is_empty());
}

#[test]
fn mcp_status_offers_opt_in_compact_responses_with_a_cursor() {
    let dir = project();
    let host = Server::holding(replies(), 0);
    let mut client = Client::open(command(dir.path(), &host.url));
    let instructions = client.ask("initialize", json!({"protocolVersion": "2025-11-25"}));
    let instructions = instructions["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("wait_seconds: 50") && instructions.contains("cursor"));
    assert!(instructions.contains("Quando o sistema permite separar o processo"));
    let tools = client.ask("tools/list", json!({}));
    let tool = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "orchestrator_status")
        .unwrap();
    assert!(
        tool["description"]
            .as_str()
            .unwrap()
            .contains("wait_seconds: 50")
    );
    let properties = &tool["inputSchema"]["properties"];
    assert_eq!(properties["wait_seconds"]["minimum"], 0);
    assert_eq!(properties["wait_seconds"]["maximum"], 50);
    assert_eq!(properties["wait_seconds"]["default"], 0);
    assert_eq!(properties["cursor"]["type"], "string");
    assert_eq!(properties["details"]["type"], "boolean");
    std::fs::create_dir(dir.path().join("src")).unwrap();
    let objective = "Grave o valor em src/valor.txt para testar o acompanhamento MCP";
    let started = client.ok("orchestrator_run", json!({"objective": objective}));
    let message = started["message"].as_str().unwrap();
    assert!(message.contains("wait_seconds: 50") && message.contains("cursor"));
    let id = started["task_id"].as_str().unwrap();
    wait_for("o planejador recebeu a tarefa", || host.is_holding());

    let legacy = client.ok("orchestrator_status", json!({"task_id": id}));
    assert_eq!(legacy["scope"], json!(["src/valor.txt"]));
    assert_eq!(legacy["scope_origin"], "inferred");
    assert!(legacy["chain"].is_array(), "{legacy}");
    assert!(legacy["progress"].is_array(), "{legacy}");
    assert!(legacy.get("cursor").is_none(), "{legacy}");
    let compact = client.ok(
        "orchestrator_status",
        json!({"task_id": id, "wait_seconds": 0}),
    );
    assert_eq!(compact["scope"], legacy["scope"]);
    assert_eq!(compact["scope_origin"], legacy["scope_origin"]);
    assert!(compact.get("chain").is_none(), "{compact}");
    assert!(compact.get("progress").is_none(), "{compact}");
    let cursor = compact["cursor"].as_str().expect("cursor ausente");
    let detailed = client.ok(
        "orchestrator_status",
        json!({"task_id": id, "cursor": cursor, "details": true}),
    );
    assert!(detailed["chain"].is_array(), "{detailed}");
    assert!(detailed["progress"].is_array(), "{detailed}");
    assert_eq!(detailed["cursor"], cursor);
    for seconds in [-1, 51] {
        let (text, failed) = client.call(
            "orchestrator_status",
            json!({"task_id": id, "wait_seconds": seconds}),
        );
        assert!(failed && text.contains("wait_seconds"), "{text}");
    }
    host.release();
    assert_delivered(dir.path(), id);
    let terminal = client.ok(
        "orchestrator_status",
        json!({"task_id": id, "wait_seconds": 50, "cursor": cursor}),
    );
    assert_eq!(terminal["status"], "COMPLETED");
    assert_ne!(terminal["cursor"], cursor);
    let result = client.ok("orchestrator_result", json!({"task_id": id}));
    assert_eq!(result["scope"], legacy["scope"]);
    assert_eq!(result["scope_origin"], "inferred");
    let requests = host.finish();
    assert!(requests[0]["input"].to_string().contains(objective));
}

#[test]
fn mcp_status_wait_keeps_input_responsive_and_releases_cancelled_slots() {
    let dir = project();
    let host = Server::holding(replies(), 0);
    let mut client = Client::open(command(dir.path(), &host.url));
    let objective = "Grave o valor em valor.txt para testar esperas simultâneas";
    let task = client.ok("orchestrator_run", json!({"objective": objective}));
    let id = task["task_id"].as_str().unwrap();
    wait_for("o modelo recebeu a tarefa", || host.is_holding());
    let snapshot = client.ok(
        "orchestrator_status",
        json!({"task_id": id, "wait_seconds": 0}),
    );
    let request = |request_id| {
        json!({
            "jsonrpc": "2.0", "id": request_id, "method": "tools/call",
            "params": {"name": "orchestrator_status", "arguments": {
                "task_id": id, "wait_seconds": 50, "cursor": snapshot["cursor"]
            }}
        })
    };
    for request_id in 10..=18 {
        client.write(&request(request_id).to_string());
    }
    let overflow = client.receive();
    assert_eq!(overflow["id"], 18, "{overflow}");
    assert_eq!(overflow["result"]["isError"], true, "{overflow}");
    assert!(
        overflow["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("8 esperas")
    );
    assert_eq!(client.ask("ping", json!({}))["id"], 7);
    assert_eq!(
        client.ok("orchestrator_status", json!({"task_id": id}))["status"],
        snapshot["status"]
    );
    for request_id in 10..=17 {
        client.write(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": request_id}}).to_string());
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        assert!(
            Instant::now() < deadline,
            "as esperas canceladas não liberaram vagas"
        );
        client.write(&request(19).to_string());
        client.write(&json!({"jsonrpc": "2.0", "id": 20, "method": "ping"}).to_string());
        let reply = client.receive();
        if reply["id"] == 20 {
            break;
        }
        assert_eq!(reply["id"], 19, "uma espera cancelada respondeu: {reply}");
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        assert_eq!(client.receive()["id"], 20);
        std::thread::sleep(Duration::from_millis(25));
    }
    drop(client.server.stdin.take());
    wait_for("EOF encerra o MCP mesmo com espera ativa", || {
        client.server.try_wait().unwrap().is_some()
    });
    host.release();
    assert_delivered(dir.path(), id);
    assert!(host.finish()[0]["input"].to_string().contains(objective));
}

#[test]
fn mcp_status_wait_ignores_ordinary_progress_and_detects_changes_since_cursor() {
    use orchestrator_runtime::{
        repository::{Event, Repository},
        workspace::database_path,
    };

    let dir = project();
    let objective = "Grave o valor em valor.txt para testar o cursor MCP";
    let host = Server::holding(replies(), 0);
    let mut client = Client::open(command(dir.path(), &host.url));
    let started = client.ok("orchestrator_run", json!({"objective": objective}));
    let id = started["task_id"].as_str().unwrap();
    wait_for("o planejador recebeu a tarefa", || host.is_holding());
    let snapshot = client.ok(
        "orchestrator_status",
        json!({"task_id": id, "wait_seconds": 0}),
    );
    let request = |request_id, seconds, cursor: &Value| {
        json!({
            "jsonrpc": "2.0", "id": request_id, "method": "tools/call",
            "params": {"name": "orchestrator_status", "arguments": {
                "task_id": id, "wait_seconds": seconds, "cursor": cursor
            }}
        })
    };
    let payload = |reply: Value, request_id| -> Value {
        assert_eq!(reply["id"], request_id, "{reply}");
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let start = Instant::now();
    client.write(&request(10, 2, &snapshot["cursor"]).to_string());
    let mut repo = Repository::open(&database_path(dir.path())).unwrap();
    for kind in ["loop_progress", "agent_progress"] {
        repo.add_event(id, &Event::new(kind, json!({"tool": "read_file"})))
            .unwrap();
    }
    drop(repo);
    let expired = payload(client.receive(), 10);
    assert!(start.elapsed() >= Duration::from_millis(1900));
    assert_eq!(expired["cursor"], snapshot["cursor"]);

    // A mudança ocorreu entre consultas. Mesmo com o estado atual igual,
    // o cursor anterior não pode esconder as transições intermediárias.
    let mut repo = Repository::open(&database_path(dir.path())).unwrap();
    for (from, to) in [
        ("PLANNING", "WAITING_FOR_USER"),
        ("WAITING_FOR_USER", "PLANNING"),
    ] {
        repo.add_event(
            id,
            &Event::new("state_changed", json!({"from": from, "to": to})),
        )
        .unwrap();
    }
    drop(repo);
    let start = Instant::now();
    let caught_up = payload(
        client.send(&request(12, 50, &expired["cursor"]).to_string()),
        12,
    );
    assert!(start.elapsed() < Duration::from_secs(15));
    assert_eq!(caught_up["status"], expired["status"]);
    assert_ne!(caught_up["cursor"], expired["cursor"]);

    let start = Instant::now();
    client.write(&request(13, 50, &caught_up["cursor"]).to_string());
    let mut repo = Repository::open(&database_path(dir.path())).unwrap();
    let mut task = repo.require(id).unwrap();
    task.iteration += 1;
    repo.save(&mut task).unwrap();
    drop(repo);
    let next_iteration = payload(client.receive(), 13);
    assert!(start.elapsed() < Duration::from_secs(40));
    assert_eq!(next_iteration["status"], caught_up["status"]);
    assert_eq!(next_iteration["current_stage"], caught_up["current_stage"]);
    assert_eq!(next_iteration["iteration"], task.iteration);
    assert_ne!(next_iteration["cursor"], caught_up["cursor"]);

    let start = Instant::now();
    client.write(&request(14, 50, &next_iteration["cursor"]).to_string());
    let mut repo = Repository::open(&database_path(dir.path())).unwrap();
    repo.add_event(
        id,
        &Event::new(
            "subtask_started",
            json!({"stage": next_iteration["current_stage"]}),
        ),
    )
    .unwrap();
    drop(repo);
    let next_stage_attempt = payload(client.receive(), 14);
    assert!(start.elapsed() < Duration::from_secs(40));
    assert_eq!(next_stage_attempt["status"], next_iteration["status"]);
    assert_eq!(next_stage_attempt["iteration"], next_iteration["iteration"]);
    assert_ne!(next_stage_attempt["cursor"], next_iteration["cursor"]);

    let start = Instant::now();
    client.write(&request(11, 50, &next_stage_attempt["cursor"]).to_string());
    assert_eq!(client.ask("ping", json!({}))["id"], 7);
    host.release();
    let changed = payload(client.receive(), 11);
    assert!(start.elapsed() < Duration::from_secs(40));
    assert_ne!(changed["cursor"], next_stage_attempt["cursor"]);
    assert_delivered(dir.path(), id);
    assert!(host.finish()[0]["input"].to_string().contains(objective));
}

#[cfg(target_os = "linux")]
#[test]
fn an_open_mcp_can_launch_a_task_after_atomic_runtime_replacement() {
    let dir = project();
    let host = Server::start(replies());
    let binary = env!("CARGO_BIN_EXE_orchestrator-runtime-rs");
    let installed = dir.path().join("installed-runtime");
    let staged = dir.path().join("staged-runtime");
    fs::copy(binary, &installed).unwrap();
    fs::copy(binary, &staged).unwrap();
    let config = command(dir.path(), &host.url);
    let mut installed_command = Command::new(&installed);
    installed_command.current_dir(dir.path());
    for (key, value) in config.get_envs() {
        if let Some(value) = value {
            installed_command.env(key, value);
        } else {
            installed_command.env_remove(key);
        }
    }
    let mut client = Client::open(installed_command);
    assert_eq!(client.ask("ping", json!({}))["id"], 7);
    fs::rename(staged, installed).unwrap();
    let task = client.ok(
        "orchestrator_run",
        json!({"objective": "Grave o valor em valor.txt"}),
    );
    assert_delivered(dir.path(), task["task_id"].as_str().unwrap());
    host.finish();
}

#[test]
fn a_task_outlives_the_mcp_server_that_started_it() {
    let dir = project();
    let host = Server::holding(replies(), 0);
    let mut client = Client::open(command(dir.path(), &host.url));
    let task = client.ok(
        "orchestrator_run",
        json!({"objective": "Grave o valor em valor.txt"}),
    );
    let id = task["task_id"].as_str().unwrap();
    let status = client.ok("orchestrator_status", json!({"task_id": id}));
    assert_eq!(status["terminal"], false, "{status}");
    assert_eq!(status["models"]["executor"], "codex/default");
    // Uma tarefa por projeto.
    let (text, failed) = client.call(
        "orchestrator_run",
        json!({"objective": "Outra coisa", "queue": false}),
    );
    assert!(failed && text.contains(id), "{text}");
    client.kill_tree();
    host.release();
    assert_delivered(dir.path(), id);
    host.finish();
}

#[test]
fn executor_advances_queue_while_engine_has_no_ai_host() {
    let dir = project();
    let path = dir.path();
    let home = tempfile::tempdir().unwrap();
    let host = Server::holding([replies(), replies()].concat(), 0);
    let mut engine = command(path, &host.url)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env(
            "ORCHESTRATOR_AI_HOST_CONFIG",
            home.path().join("absent.env"),
        )
        .args(["server", "--port", "0", "--workspace"])
        .arg(path)
        .stdout(Stdio::null())
        .spawn_guarded()
        .unwrap();
    let publication = path.join(".orchestrator/runtime/engine-server-queue.json");
    wait_for("o Engine Server publicou que não despacha a fila", || {
        assert!(engine.try_wait().unwrap().is_none());
        fs::read(&publication)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .is_some_and(|owner| owner["manages_queue"] == false)
    });

    let submit = |objective: &str| {
        let output = command(path, &host.url)
            .args(["run", "--background", "--json", "--prompt", objective])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        json_of(&output)
    };
    let first_objective = "Grave o valor em valor.txt na primeira tarefa";
    let second_objective = "Grave o valor em valor.txt após o repasse do executor";
    let first = submit(first_objective);
    wait_for("a primeira tarefa chegou ao modelo", || host.is_holding());
    let second = submit(second_objective);
    assert_eq!(second["status"], "QUEUED", "{second}");
    host.release();
    // task status e task result são somente leitura: não podem iniciar a segunda tarefa.
    assert_delivered(path, first["task_id"].as_str().unwrap());
    assert_delivered(path, second["task_id"].as_str().unwrap());
    assert!(engine.try_wait().unwrap().is_none());
    let requests = host.finish();
    assert_eq!(requests.len(), 8);
    assert!(requests[0]["input"].to_string().contains(first_objective));
    assert!(requests[4]["input"].to_string().contains(second_objective));
}

#[test]
fn repeated_scope_reaches_database_through_node_and_rust() {
    use orchestrator_runtime::{repository::Repository, workspace::database_path};

    for through_node in [false, true] {
        let dir = project();
        let path = dir.path();
        let host = Server::start(replies());
        let configured = command(path, &host.url);
        let mut launcher = if through_node {
            let mut node = Command::new("node");
            node.arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../bin/orchestrator.js"))
                .current_dir(path)
                .env("ORCHESTRATOR_RUNTIME_BIN", configured.get_program());
            for (key, value) in configured.get_envs() {
                if let Some(value) = value {
                    node.env(key, value);
                } else {
                    node.env_remove(key);
                }
            }
            node
        } else {
            configured
        };
        let output = launcher
            .args([
                "run",
                "--background",
                "--json",
                "--prompt",
                "Grave o valor",
                "--scope",
                "./valor.txt",
                "--scope=docs\\new",
                "--scope",
                "docs/new",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let started = json_of(&output);
        let id = started["task_id"].as_str().unwrap();
        let row = Repository::open(&database_path(path))
            .unwrap()
            .require(id)
            .unwrap();
        assert_eq!(row.constraints.scope, ["docs/new", "valor.txt"]);
        assert_delivered(path, id);
        for command_name in ["status", "result"] {
            let shown = query(path, command_name, id);
            assert_eq!(shown["scope"], json!(["docs/new", "valor.txt"]));
            assert_eq!(shown["scope_origin"], "declared");
            let output = command(path, &host.url)
                .args(["task", command_name, id, "--text"])
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("docs/new, valor.txt (declared)")
            );
        }
        host.finish();
    }
}

#[test]
fn cli_and_mcp_reject_invalid_scope_without_registering_a_task() {
    use orchestrator_runtime::{repository::Repository, workspace::database_path};

    let dir = project();
    let path = dir.path();
    let host = Server::start(vec![]);
    let mut client = Client::open(command(path, &host.url));
    for invalid in ["", "/src", "C:src", "src/../docs"] {
        let output = command(path, &host.url)
            .args(["run", "--background", "--prompt", "Não criar"])
            .arg(format!("--scope={invalid}"))
            .output()
            .unwrap();
        assert!(!output.status.success());
        let expected = format!("{invalid:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(&expected),
            "{output:?}"
        );
        let (error, failed) = client.call(
            "orchestrator_run",
            json!({"objective": "Não criar", "scope": [invalid]}),
        );
        assert!(failed && error.contains(&expected), "{error}");
    }
    if let Some(repo) = Repository::open_read_only(&database_path(path)).unwrap() {
        assert!(repo.list_tasks(10).unwrap().is_empty());
    }
    assert!(host.finish().is_empty());
}

#[test]
fn disjoint_background_tasks_write_concurrently_without_mixing_results() {
    let dir = project();
    let path = dir.path();
    let config = path.join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("policies.json"), r#"{"max_parallel_tasks":2}"#).unwrap();
    let git = Command::new("git")
        .current_dir(path)
        .args(["init", "-q"])
        .output()
        .unwrap();
    assert!(git.status.success(), "{git:?}");

    let script = |file: &str| {
        let mut turns = replies();
        turns[1] = calls(&[("write_file", json!({"path": file, "content": "certo"}))]);
        Server::holding(turns, 2)
    };
    let first = script("primeira.txt");
    let second = script("segunda.txt");
    let start = |host: &Server, file: &str| {
        let out = command(path, &host.url)
            .args([
                "run",
                "--background",
                "--json",
                "--scope",
                file,
                "--prompt",
                file,
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let task = json_of(&out);
        assert_ne!(task["status"], "QUEUED", "{task}");
        task["task_id"].as_str().unwrap().to_owned()
    };
    let a = start(&first, "primeira.txt");
    wait_for("a primeira tarefa gravou e aguarda o modelo", || {
        first.is_holding()
    });
    let b = start(&second, "segunda.txt");
    wait_for(
        "a segunda tarefa gravou enquanto a primeira aguarda",
        || second.is_holding(),
    );
    assert!(first.is_holding());
    assert!(path.join("primeira.txt").is_file());
    assert!(path.join("segunda.txt").is_file());
    second.release();
    wait_for_the_end(path, &b);
    first.release();
    wait_for_the_end(path, &a);
    for (id, file) in [(&a, "primeira.txt"), (&b, "segunda.txt")] {
        let result = query(path, "result", id);
        assert_eq!(result["changed_files"], json!([file]), "{result}");
    }
    let result = query(path, "result", &a);
    let excluded = result["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|warning| {
            warning
                .as_str()
                .is_some_and(|text| text.contains("segunda.txt") && text.contains(&b))
        })
        .count();
    assert_eq!(excluded, 1, "{result}");
    let second_requests = second.finish();
    let executor = second_requests[1].to_string();
    assert!(
        executor.contains(&a)
            && executor.contains("primeira.txt")
            && executor.contains("não use comandos git que mexam na árvore inteira"),
        "{executor}"
    );
    let first_requests = first.finish();
    let validation = first_requests[3].to_string();
    assert!(
        validation.contains("primeira.txt") && !validation.contains("segunda.txt"),
        "{validation}"
    );
}

#[test]
fn cancelling_an_unscoped_waiter_starts_both_disjoint_queued_tasks() {
    let dir = project();
    let path = dir.path();
    let config = path.join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("policies.json"), r#"{"max_parallel_tasks":2}"#).unwrap();
    let question = json!({
        "status": "needs_decision", "summary": "Escolha o formato", "remaining": [],
        "question": "Qual formato?", "options": ["txt", "json"],
    });
    let asking = Server::start(vec![
        text("Confirme o formato"),
        text(&question.to_string()),
    ]);
    let mut client = Client::open(command(path, &asking.url));
    let front = client.ok(
        "orchestrator_run",
        json!({"objective": "Confirme o formato"}),
    );
    let front = front["task_id"].as_str().unwrap();
    wait_for("a tarefa sem escopo espera resposta", || {
        query(path, "status", front)["status"] == "WAITING_FOR_USER"
    });
    let mut ids = Vec::new();
    for file in ["primeira.txt", "segunda.txt"] {
        let queued = client.ok(
            "orchestrator_run",
            json!({"objective": file, "scope": [file]}),
        );
        assert_eq!(queued["status"], "QUEUED", "{queued}");
        assert_eq!(queued["wait_reason"], "undeclared_scope", "{queued}");
        ids.push(queued["task_id"].as_str().unwrap().to_owned());
    }
    drop(client);
    asking.finish();

    let host = Server::holding_first(vec![text("Plano"); 2], 2);
    let mut client = Client::open(command(path, &host.url));
    assert_eq!(
        client.ok("orchestrator_cancel", json!({"task_id": front}))["status"],
        "CANCELLED"
    );
    wait_for(
        "os dois planejadores chegam ao host sem nova consulta de status pelo MCP",
        || host.is_holding(),
    );
    for id in ids {
        assert_eq!(query(path, "status", &id)["status"], "SELECTING_AGENTS");
        assert_eq!(
            client.ok("orchestrator_cancel", json!({"task_id": id}))["status"],
            "CANCELLED"
        );
    }
    host.release();
    let requests = host.finish();
    for file in ["primeira.txt", "segunda.txt"] {
        assert!(
            requests
                .iter()
                .any(|request| request["input"].to_string().contains(file)),
            "{requests:?}"
        );
    }
}

#[test]
fn a_third_scoped_task_waits_until_one_of_two_slots_is_released() {
    let dir = project();
    let path = dir.path();
    let config = path.join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("policies.json"), r#"{"max_parallel_tasks":2}"#).unwrap();

    let script = |file: &str| {
        let mut turns = replies();
        turns[1] = calls(&[("write_file", json!({"path": file, "content": "certo"}))]);
        turns
    };
    let first = Server::holding(
        script("um.txt")
            .into_iter()
            .chain(script("tres.txt"))
            .collect(),
        2,
    );
    let second = Server::holding(script("dois.txt"), 2);
    let start = |host: &Server, file: &str| {
        let out = command(path, &host.url)
            .args([
                "run",
                "--background",
                "--json",
                "--scope",
                file,
                "--prompt",
                file,
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        json_of(&out)
    };
    start(&first, "um.txt");
    wait_for("primeira vaga ocupada", || first.is_holding());
    let second_task = start(&second, "dois.txt");
    wait_for("segunda vaga ocupada", || second.is_holding());
    let third = start(&first, "tres.txt");
    assert_eq!(third["status"], "QUEUED", "{third}");
    assert_eq!(third["wait_reason"], "project_limit", "{third}");
    assert_eq!(first.received(), 3);
    first.release();
    let third_id = third["task_id"].as_str().unwrap();
    assert_eq!(wait_for_the_end(path, third_id)["status"], "COMPLETED");
    assert!(second.is_holding());
    assert_eq!(
        query(path, "result", third_id)["changed_files"],
        json!(["tres.txt"])
    );
    second.release();
    wait_for_the_end(path, second_task["task_id"].as_str().unwrap());
    first.finish();
    second.finish();
}

#[test]
fn interrupted_scoped_task_resumes_while_its_neighbor_is_still_running() {
    let dir = project();
    let path = dir.path();
    let config = path.join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("policies.json"), r#"{"max_parallel_tasks":2}"#).unwrap();
    git(path, &["init", "-q"]);

    let original = Server::holding(replies(), 2);
    let mut turns = replies();
    turns[1] = calls(&[(
        "write_file",
        json!({"path": "vizinha.txt", "content": "vizinha"}),
    )]);
    let neighbor = Server::holding(turns, 2);
    let start = |host: &Server, file: &str| {
        let output = command(path, &host.url)
            .args([
                "run",
                "--background",
                "--json",
                "--scope",
                file,
                "--prompt",
                file,
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let task = json_of(&output);
        assert_ne!(task["status"], "QUEUED", "{task}");
        task["task_id"].as_str().unwrap().to_owned()
    };
    let first = start(&original, "valor.txt");
    wait_for("primeira tarefa gravou", || original.is_holding());
    let second = start(&neighbor, "vizinha.txt");
    wait_for("vizinha gravou enquanto a primeira executava", || {
        neighbor.is_holding()
    });
    kill_worker(path, &first);
    original.release();
    wait_for("primeira tarefa interrompida", || {
        query(path, "status", &first)["interrupted"] == true
    });

    let resumed = Server::start(replies().into_iter().skip(1).collect());
    let output = command(path, &resumed.url)
        .args(["resume", &first, "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(neighbor.is_holding());
    let result = query(path, "result", &first);
    assert_eq!(result["changed_files"], json!(["valor.txt"]), "{result}");
    assert!(
        result["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| {
                warning
                    .as_str()
                    .is_some_and(|text| text.contains(&second) && text.contains("vizinha.txt"))
            }),
        "{result}"
    );
    let requests = resumed.finish();
    assert!(requests[0].to_string().contains(&second));
    assert!(!requests[2].to_string().contains("vizinha.txt"));
    neighbor.release();
    wait_for_the_end(path, &second);
    neighbor.finish();
}

fn scoped_parallel_project(path: &Path) {
    let config = path.join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("policies.json"), r#"{"max_parallel_tasks":2}"#).unwrap();
    fs::write(path.join(".gitignore"), "/.orchestrator/\n").unwrap();
    git(path, &["init", "-q"]);
}

fn start_scoped_background(path: &Path, host: &Server, scope: &str, prompt: &str) -> String {
    let output = command(path, &host.url)
        .args([
            "run",
            "--background",
            "--json",
            "--scope",
            scope,
            "--prompt",
            prompt,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let task = json_of(&output);
    assert_ne!(task["status"], "QUEUED", "{task}");
    task["task_id"].as_str().unwrap().to_owned()
}

fn held_suite_project(path: &Path) {
    scoped_parallel_project(path);
    fs::write(
        path.join("package.json"),
        r#"{"scripts":{"test":"node suite.cjs"}}"#,
    )
    .unwrap();
    fs::write(path.join("suite.cjs"), r#"
const fs = require('node:fs');
const root = '.orchestrator/data/';
const log = root + 'suite-order';
const n = fs.existsSync(log) ? fs.readFileSync(log, 'utf8').split('\n').filter(s => s.startsWith('start ')).length + 1 : 1;
fs.appendFileSync(log, `start ${n}\n`);
const deadline = Date.now() + 45000;
const timer = setInterval(() => {
    if (n !== 1 || fs.existsSync(root + 'suite-release')) {
        fs.appendFileSync(log, `end ${n}\n`);
        clearInterval(timer);
    } else if (Date.now() >= deadline) {
        process.exit(1);
    }
}, 25);
"#).unwrap();
}

#[test]
fn suite_runs_when_the_lock_owner_cannot_be_written() {
    let dir = project();
    let path = dir.path();
    scoped_parallel_project(path);
    fs::create_dir_all(path.join(".orchestrator/data/test-suites.owner")).unwrap();
    fs::write(
        path.join("package.json"),
        r#"{"scripts":{"test":"node --version"}}"#,
    )
    .unwrap();
    let host = Server::start(replies());
    let id = start_scoped_background(path, &host, "valor.txt", "Grave valor.txt");
    assert_delivered(path, &id);
    let requests = host.finish();
    let input = requests.last().unwrap()["input"].to_string();
    assert!(
        input.contains("npm test") && input.contains("passed"),
        "{input}"
    );
}

#[test]
fn parallel_tasks_serialize_baseline_and_iteration_suites() {
    let dir = project();
    let path = dir.path();
    held_suite_project(path);
    let first_host = Server::start(replies());
    let first = start_scoped_background(path, &first_host, "valor.txt", "Grave valor.txt");
    let log = path.join(".orchestrator/data/suite-order");
    wait_for("primeira suíte começou", || {
        fs::read_to_string(&log).is_ok_and(|text| text == "start 1\n")
    });
    let mut script = replies();
    script[1] = calls(&[(
        "write_file",
        json!({"path": "second.txt", "content": "certo"}),
    )]);
    let second_host = Server::start(script);
    let second = start_scoped_background(path, &second_host, "second.txt", "Grave second.txt");
    wait_for("segunda tarefa aguarda a primeira", || {
        let status = query(path, "status", &second);
        status["wait_reason"] == "test_suites" && status["blocked_by"] == first
    });
    assert_eq!(fs::read_to_string(&log).unwrap(), "start 1\n");
    let text = Command::new(env!("CARGO_BIN_EXE_orchestrator-runtime-rs"))
        .current_dir(path)
        .args(["task", "status", &second, "--text"])
        .output()
        .unwrap();
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(
        text.contains("test_suites") && text.contains(&first),
        "{text}"
    );
    let mut client = Client::open(command(path, &second_host.url));
    let status = client.ok("orchestrator_status", json!({"task_id": second}));
    assert_eq!(status["blocked_by"], first);
    assert_eq!(status["wait_reason"], "test_suites");
    fs::write(path.join(".orchestrator/data/suite-release"), "").unwrap();
    assert_eq!(wait_for_the_end(path, &first)["status"], "COMPLETED");
    assert_eq!(wait_for_the_end(path, &second)["status"], "COMPLETED");
    let watch = Command::new(env!("CARGO_BIN_EXE_orchestrator-runtime-rs"))
        .current_dir(path)
        .args(["task", "watch", &second, "--all"])
        .output()
        .unwrap();
    let watch = String::from_utf8(watch.stdout).unwrap();
    assert!(
        watch
            .lines()
            .any(|line| line.contains("test_suites") && line.contains(&first)),
        "{watch}"
    );
    assert_eq!(
        fs::read_to_string(log).unwrap(),
        "start 1\nend 1\nstart 2\nend 2\nstart 3\nend 3\nstart 4\nend 4\n"
    );
    for requests in [first_host.finish(), second_host.finish()] {
        assert!(
            requests.last().unwrap()["input"]
                .to_string()
                .contains("npm test")
        );
    }
}

#[test]
fn suite_waiter_cancels_before_the_owner_finishes() {
    exercise_suite_lock_interruption(false);
}

#[test]
fn suite_waiter_proceeds_after_the_owner_worker_dies() {
    exercise_suite_lock_interruption(true);
}

fn exercise_suite_lock_interruption(kill_owner: bool) {
    let dir = project();
    let path = dir.path();
    held_suite_project(path);
    let first_host = Server::start(replies());
    let first = start_scoped_background(path, &first_host, "valor.txt", "Grave valor.txt");
    let log = path.join(".orchestrator/data/suite-order");
    wait_for("dona entrou na suíte", || log.is_file());
    let mut script = replies();
    script[1] = calls(&[(
        "write_file",
        json!({"path": "second.txt", "content": "certo"}),
    )]);
    let second_host = Server::start(script);
    let second = start_scoped_background(path, &second_host, "second.txt", "Grave second.txt");
    wait_for("vizinha aguarda a trava", || {
        let status = query(path, "status", &second);
        status["wait_reason"] == "test_suites" && status["blocked_by"] == first
    });
    let release = path.join(".orchestrator/data/suite-release");
    if kill_owner {
        kill_worker(path, &first);
        // O filho da dona pode sobreviver ao worker. Ele não pode manter a trava.
        wait_for("vizinha ganhou a trava sem liberar a suíte órfã", || {
            fs::read_to_string(&log).is_ok_and(|text| text.contains("start 2\n"))
        });
        fs::write(release, "").unwrap();
        assert_eq!(wait_for_the_end(path, &second)["status"], "COMPLETED");
        let requests = second_host.finish();
        assert!(
            requests.last().unwrap()["input"]
                .to_string()
                .contains("npm test")
        );
    } else {
        let mut client = Client::open(command(path, &second_host.url));
        client.ok("orchestrator_cancel", json!({"task_id": second}));
        assert_eq!(wait_for_the_end(path, &second)["status"], "CANCELLED");
        assert_eq!(fs::read_to_string(&log).unwrap(), "start 1\n");
        fs::write(release, "").unwrap();
        assert_eq!(wait_for_the_end(path, &first)["status"], "COMPLETED");
        let requests = first_host.finish();
        assert!(
            requests.last().unwrap()["input"]
                .to_string()
                .contains("npm test")
        );
    }
}

#[test]
fn neighbor_retry_releases_the_lock_for_the_other_tasks_iteration() {
    use orchestrator_runtime::{repository::Repository, workspace::database_path};

    let dir = project();
    let path = dir.path();
    scoped_parallel_project(path);
    fs::write(
        path.join(".orchestrator/config/policies.json"),
        r#"{"max_parallel_tasks":2,"maximum_iterations":1}"#,
    )
    .unwrap();
    fs::write(
        path.join("package.json"),
        r#"{"scripts":{"test":"node suite.cjs"}}"#,
    )
    .unwrap();
    fs::write(
        path.join("suite.cjs"),
        "const fs = require('node:fs'); process.exitCode = Number(fs.existsSync('valor.txt') && fs.existsSync('second.txt'));",
    )
    .unwrap();

    let first_host = Server::holding(replies(), 2);
    let first = start_scoped_background(path, &first_host, "valor.txt", "Grave valor.txt");
    wait_for("primeiro executor aguardando resposta", || {
        first_host.is_holding()
    });
    let mut script = replies();
    script[1] = calls(&[(
        "write_file",
        json!({"path": "second.txt", "content": "certo"}),
    )]);
    let second_host = Server::holding(script, 2);
    let second = start_scoped_background(path, &second_host, "second.txt", "Grave second.txt");
    wait_for("segundo executor aguardando resposta", || {
        second_host.is_holding()
    });

    first_host.release();
    wait_for("primeira tarefa aguarda a escrita da segunda", || {
        let status = query(path, "status", &first);
        status["wait_reason"] == "neighbor_writing" && status["blocked_by"] == second
    });
    second_host.release();
    for id in [&first, &second] {
        assert_eq!(wait_for_the_end(path, id)["status"], "INCOMPLETE");
    }
    let repo = Repository::open(&database_path(path)).unwrap();
    let first_events = repo.list_events(&first).unwrap();
    let second_events = repo.list_events(&second).unwrap();
    let first_retry = first_events
        .iter()
        .filter(|event| event.kind == "test_started" && event.data["phase"] == "")
        .nth(1)
        .expect("primeira tarefa repetiu a suíte");
    let second_suite = second_events
        .iter()
        .find(|event| event.kind == "test_started" && event.data["phase"] == "")
        .expect("segunda tarefa entrou nos testes da volta");
    assert!(second_suite.sequence < first_retry.sequence);
    let first_requests = first_host.finish();
    let second_requests = second_host.finish();
    let input = first_requests.last().unwrap()["input"].to_string();
    assert!(
        input.contains("Suíte repetida") && input.contains(&second),
        "{input}"
    );
    assert!(
        second_requests.last().unwrap()["input"]
            .to_string()
            .contains("npm test")
    );
}

#[test]
fn interference_retry_waits_for_neighbor_and_sends_both_notes_to_validator() {
    exercise_interference_retry(false, false);
}

#[test]
fn interference_retry_keeps_real_failure_blocking() {
    exercise_interference_retry(true, false);
}

#[test]
fn interference_retry_preserves_preexisting_failure_classification() {
    exercise_interference_retry(false, true);
}

fn exercise_interference_retry(real_failure: bool, preexisting_failure: bool) {
    let dir = project();
    let path = dir.path();
    scoped_parallel_project(path);
    fs::create_dir(path.join("vizinha")).unwrap();
    let neighbor_file = "vizinha/alteracao.txt";
    let neighbor = held_neighbor(neighbor_file);
    let other = start_scoped_background(
        path,
        &neighbor,
        "vizinha",
        "Grave o arquivo da tarefa vizinha",
    );
    wait_for("vizinha está escrevendo", || {
        neighbor.is_holding() && path.join(neighbor_file).is_file()
    });
    fs::write(
        path.join("package.json"),
        r#"{"scripts":{"test":"node suite.cjs"}}"#,
    )
    .unwrap();
    fs::write(
        path.join("suite.cjs"),
        r#"
const fs = require('node:fs');
const failures = [];
if (fs.existsSync('.orchestrator/data/preexisting-failure')) failures.push('falha de base');
if (fs.existsSync('valor.txt') && (fs.existsSync('vizinha/alteracao.txt') || fs.existsSync('.orchestrator/data/real-failure'))) failures.push('falha nova');
console.log('TAP version 13');
failures.forEach((name, i) => {
    console.log('not ok ' + (i + 1) + ' - ' + name);
    console.log('  ---');
    console.log("  location: 'suite.cjs:" + (i + 1) + ":1'");
    console.log('  ...');
});
console.log('1..' + failures.length);
console.log('# fail ' + failures.length);
fs.appendFileSync('.orchestrator/data/interference-runs', failures.length ? 'failed\n' : 'passed\n');
process.exitCode = Number(failures.length > 0);
"#,
    )
    .unwrap();
    if preexisting_failure {
        fs::write(path.join(".orchestrator/data/preexisting-failure"), "").unwrap();
    }
    if real_failure {
        fs::write(path.join(".orchestrator/data/real-failure"), "").unwrap();
        fs::write(
            path.join(".orchestrator/config/policies.json"),
            r#"{"max_parallel_tasks":2,"maximum_iterations":1}"#,
        )
        .unwrap();
    }
    let host = Server::start(replies());
    let retry_log = path.join(".orchestrator/data/retry-stderr");
    let (id, mut foreground) = if !real_failure && !preexisting_failure {
        let child = command(path, &host.url)
            .args([
                "run",
                "--scope",
                "valor.txt",
                "--prompt",
                "Grave valor.txt em primeiro plano",
            ])
            .stdout(Stdio::null())
            .stderr(fs::File::create(&retry_log).unwrap())
            .spawn_guarded()
            .unwrap();
        let mut id = None;
        wait_for("a segunda tarefa aparece na lista", || {
            let output = command(path, &host.url)
                .args(["task", "list", "--json"])
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            id = json_of(&output)
                .as_array()
                .unwrap()
                .iter()
                .find_map(|task| {
                    let id = task["id"].as_str()?;
                    (id != other).then(|| id.to_owned())
                });
            id.is_some()
        });
        (id.unwrap(), Some(child))
    } else {
        (
            start_scoped_background(path, &host, "valor.txt", "Grave valor.txt"),
            None,
        )
    };
    wait_for_with_timeout(
        "suíte aguarda a vizinha antes de repetir",
        Duration::from_secs(120),
        || {
            let status = query(path, "status", &id);
            status["wait_reason"] == "neighbor_writing" && status["blocked_by"] == other
        },
    );
    fs::remove_file(path.join(neighbor_file)).unwrap();
    if real_failure || preexisting_failure {
        let mut client = Client::open(command(path, &host.url));
        client.ok("orchestrator_cancel", json!({"task_id": other}));
        assert_eq!(wait_for_the_end(path, &other)["status"], "CANCELLED");
    }
    neighbor.release();
    if real_failure {
        assert_eq!(wait_for_the_end(path, &id)["status"], "INCOMPLETE");
        let result = query(path, "result", &id);
        assert_eq!(result["validation"]["status"], "rejected", "{result}");
    } else {
        assert_delivered(path, &id);
    }
    let requests = host.finish();
    assert_eq!(requests.len(), 4, "não deve chamar o corretor");
    let input = requests.last().unwrap()["input"].to_string();
    for expected in ["A suíte de base rodou", "Suíte repetida", other.as_str()] {
        assert!(input.contains(expected), "{expected}: {input}");
    }
    if preexisting_failure {
        assert!(input.contains("preexisting"), "{input}");
    }
    let log = fs::read_to_string(path.join(".orchestrator/data/interference-runs")).unwrap();
    assert_eq!(
        log.lines().filter(|line| *line == "failed").count(),
        if preexisting_failure {
            3
        } else if real_failure {
            2
        } else {
            1
        },
        "{log}"
    );
    if !real_failure && !preexisting_failure {
        assert_eq!(wait_for_the_end(path, &other)["status"], "COMPLETED");
        neighbor.finish();
    }
    if let Some(child) = foreground.as_mut() {
        assert!(child.wait().unwrap().success());
        let stderr = fs::read_to_string(retry_log).unwrap();
        assert!(
            stderr.lines().any(|line| line.contains("npm test")
                && line.contains("(repetição)")
                && line.contains("passed")),
            "{stderr}"
        );
    }
}

fn held_neighbor(file: &str) -> Server {
    let mut script = replies();
    script[1] = calls(&[("write_file", json!({"path": file, "content": "vizinha"}))]);
    Server::holding(script, 2)
}

#[test]
fn command_output_does_not_report_a_parallel_neighbors_file_as_outside_scope() {
    let dir = project();
    let path = dir.path();
    scoped_parallel_project(path);
    fs::create_dir(path.join("vizinha")).unwrap();
    let file = "vizinha/alteracao.txt";
    // O comando sinaliza que começou, mas só termina depois que a vizinha gravar.
    // O marcador fica no estado interno, fora da comparação de mudanças.
    let shell = if cfg!(windows) {
        "Set-Content .orchestrator/data/command-started ready; while (-not (Test-Path .orchestrator/data/command-release)) { Start-Sleep -Milliseconds 50 }; Write-Output command-finished"
    } else {
        "echo ready > .orchestrator/data/command-started; while [ ! -f .orchestrator/data/command-release ]; do sleep 0.05; done; echo command-finished"
    };
    let mut script = replies();
    script.insert(
        1,
        calls(&[(
            "run_command",
            json!({"command": shell, "timeout_seconds": 90}),
        )]),
    );
    let host = Server::start(script);
    let id = start_scoped_background(
        path,
        &host,
        "valor.txt",
        "Execute o comando e grave valor.txt",
    );
    wait_for("comando em execução", || {
        path.join(".orchestrator/data/command-started").is_file()
    });
    assert!(!path.join(file).exists());

    let neighbor = held_neighbor(file);
    let other = start_scoped_background(
        path,
        &neighbor,
        "vizinha",
        "Grave o arquivo da tarefa vizinha",
    );
    wait_for("vizinha gravou durante o comando", || {
        neighbor.is_holding() && path.join(file).is_file()
    });
    fs::write(path.join(".orchestrator/data/command-release"), "").unwrap();
    assert_delivered(path, &id);
    neighbor.release();
    assert_eq!(wait_for_the_end(path, &other)["status"], "COMPLETED");
    neighbor.finish();

    let requests = host.finish();
    let tool_output = requests[2]["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| {
            item["type"] == "function_call_output" && item["call_id"] == "call_run_command_0"
        })
        .and_then(|item| item["output"].as_str())
        .expect("saída do comando enviada ao modelo");
    assert!(tool_output.contains("command-finished"), "{tool_output}");
    assert!(
        !tool_output.contains("mudanças detectadas fora do escopo declarado"),
        "{tool_output}"
    );
    assert!(!tool_output.contains(file), "{tool_output}");
}

#[test]
fn resuming_preparation_keeps_baseline_when_only_a_parallel_neighbor_wrote() {
    use orchestrator_runtime::{
        checkpoint::Checkpoint, repository::Repository, workspace::database_path,
    };

    let dir = project();
    let path = dir.path();
    scoped_parallel_project(path);
    fs::create_dir(path.join("vizinha")).unwrap();
    fs::write(
        path.join("package.json"),
        r#"{"scripts":{"test":"node --version"}}"#,
    )
    .unwrap();
    git(path, &["add", "--", ".gitignore", "package.json"]);
    git(path, &["commit", "-qm", "base"]);

    // Segura o planejador para garantir que a suíte terminou, mas o executor não começou.
    let original = Server::holding(vec![text("1. gravar")], 0);
    let id = start_scoped_background(
        path,
        &original,
        "valor.txt",
        "Grave valor.txt depois da preparação",
    );
    let repo = Repository::open(&database_path(path)).unwrap();
    wait_for("planejador retido e suíte de base salva", || {
        original.is_holding()
            && Checkpoint::load(path, &id).unwrap().is_some_and(|saved| {
                saved.plan.is_none() && saved.baseline_tests.len() == 1 && !saved.developed
            })
            && repo
                .list_events(&id)
                .unwrap()
                .iter()
                .any(|event| event.kind == "loop_progress")
    });
    kill_worker(path, &id);
    original.release();
    wait_for("tarefa interrompida antes da primeira alteração", || {
        query(path, "status", &id)["interrupted"] == true
    });
    assert!(!path.join("valor.txt").exists());
    original.finish();

    let file = "vizinha/alteracao.txt";
    let neighbor = held_neighbor(file);
    let other = start_scoped_background(
        path,
        &neighbor,
        "vizinha",
        "Grave na pasta vizinha durante a interrupção",
    );
    wait_for("vizinha gravou entre a queda e a retomada", || {
        neighbor.is_holding() && path.join(file).is_file()
    });

    let resumed = Server::start(replies());
    let output = command(path, &resumed.url)
        .args(["resume", &id, "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_delivered(path, &id);
    let result = query(path, "result", &id);
    let warnings = result["warnings"].to_string();
    assert!(!warnings.contains("Suítes de base descartadas"), "{result}");
    assert!(
        warnings.contains(file) && warnings.contains(&other),
        "{result}"
    );
    let starts = repo
        .list_events(&id)
        .unwrap()
        .into_iter()
        .filter(|event| event.kind == "test_started" && event.data["phase"] == "baseline:")
        .count();
    assert_eq!(
        starts, 1,
        "a suíte de base não deve ser repetida na retomada"
    );
    resumed.finish();
    neighbor.release();
    assert_eq!(wait_for_the_end(path, &other)["status"], "COMPLETED");
    neighbor.finish();
}

#[test]
fn cli_and_mcp_queue_in_fifo_order_and_watch_follows_the_handoff() {
    let dir = project();
    let path = dir.path();
    let host = Server::holding((0..3).flat_map(|_| replies()).collect(), 0);
    let mut client = Client::open(command(path, &host.url));
    let front = client.ok("orchestrator_run", json!({"objective": "Grave o valor"}));
    let front = front["task_id"].as_str().unwrap();
    wait_for("planejador da tarefa da frente", || host.is_holding());

    let request = |extra: &[&str]| {
        command(path, &host.url)
            .args(["run", "--background", "--json", "--prompt", "Grave o valor"])
            .args(extra)
            .output()
            .unwrap()
    };
    let refused = request(&["--no-queue"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains(front));
    let output = request(&[]);
    assert!(output.status.success(), "{output:?}");
    let first = json_of(&output);
    let second = client.ok("orchestrator_run", json!({"objective": "Grave o valor"}));
    for (position, task) in [(1, &first), (2, &second)] {
        let id = task["task_id"].as_str().unwrap();
        assert_eq!(task["status"], "QUEUED");
        assert_eq!(task["queue_position"], position);
        assert_eq!(task["blocked_by"], front);
        let before = query(path, "logs", id);
        let events = before.as_array().unwrap();
        let queued: Vec<_> = events
            .iter()
            .filter(|e| e["type"] == "task_queued")
            .collect();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0]["data"]["queue_position"], position);
        let status = query(path, "status", id);
        assert_eq!(status["queue_position"], position);
        assert_eq!(status.get("current_stage"), Some(&Value::Null));
        assert_eq!(status["chain"], json!([]));
        assert_eq!(
            client.ok("orchestrator_status", json!({"task_id": id}))["blocked_by"],
            front
        );
        assert_eq!(query(path, "logs", id), before);
    }

    let first = first["task_id"].as_str().unwrap();
    let second = second["task_id"].as_str().unwrap();
    let mut watch = command(path, &host.url)
        .args([
            "task",
            "watch",
            second,
            "--interval",
            "0.05",
            "--timeout",
            "60",
        ])
        .stdout(Stdio::piped())
        .spawn_guarded()
        .unwrap();
    let mut lines = BufReader::new(watch.stdout.take().unwrap());
    let mut queued = String::new();
    while !queued.contains("Na fila: posição 2") {
        assert_ne!(lines.read_line(&mut queued).unwrap(), 0, "{queued}");
    }
    assert!(queued.contains(front), "{queued}");
    host.release();
    let mut rest = String::new();
    lines.read_to_string(&mut rest).unwrap();
    assert!(watch.wait().unwrap().success(), "{rest}");
    assert!(rest.contains("COMPLETED"), "{rest}");
    assert_eq!(
        rest.lines()
            .filter(|line| line.contains("etapa EXECUTING"))
            .count(),
        1,
        "{rest}"
    );
    assert!(
        !rest.contains("subtarefa ") && !rest.contains("subtask_"),
        "{rest}"
    );

    let bounds = |id: &str| {
        let logs = query(path, "logs", id);
        let sequence = |state: &str| {
            logs.as_array()
                .unwrap()
                .iter()
                .find(|e| e["type"] == "state_changed" && e["data"]["to"] == state)
                .unwrap_or_else(|| panic!("{id}: sem {state}: {logs}"))["sequence"]
                .as_i64()
                .unwrap()
        };
        (sequence("ANALYZING"), sequence("COMPLETED"))
    };
    assert!(bounds(front).1 < bounds(first).0);
    assert!(bounds(first).1 < bounds(second).0);
    host.finish();
}

#[test]
fn mcp_status_recovers_an_expired_launch_but_cli_queries_leave_it_alone() {
    use orchestrator_runtime::{
        models::TaskRecord,
        repository::{Registration, Repository, TransitionNote, WhenBusy},
        workspace::database_path,
    };

    let dir = project();
    let path = dir.path();
    let host = Server::start(replies());
    let database = database_path(path);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&database).unwrap();
    let project_name = path.to_string_lossy();
    let mut front = TaskRecord::new("Tarefa da frente", &project_name);
    repo.admit(&mut front, TransitionNote::new("início"))
        .unwrap();
    let mut waiting = TaskRecord::new("Grave o valor", &project_name);
    waiting.constraints.maximum_duration_seconds = 180;
    assert!(matches!(
        repo.register(&waiting, WhenBusy::Queue).unwrap(),
        Registration::Queued(_)
    ));
    repo.cancel(&front.id, "fim da tarefa da frente").unwrap();
    assert_eq!(
        repo.claim_next(&project_name, "").unwrap().unwrap().id,
        waiting.id
    );
    assert!(repo.claim_next(&project_name, "").unwrap().is_none());
    rusqlite::Connection::open(&database).unwrap().execute(
        "UPDATE tasks SET created_at = '2000-01-01 00:00:00', analysis_json = json_set(analysis_json, '$.queue_launch_at', 1) WHERE id = ?1",
        [&waiting.id],
    ).unwrap();

    let before = query(path, "logs", &waiting.id);
    let list = command(path, &host.url)
        .args(["task", "list", "--json"])
        .output()
        .unwrap();
    assert!(list.status.success(), "{list:?}");
    assert_eq!(query(path, "status", &waiting.id)["status"], "QUEUED");
    assert_eq!(query(path, "logs", &waiting.id), before);

    let mut client = Client::open(command(path, &host.url));
    client.ok("orchestrator_status", json!({"task_id": waiting.id}));
    assert_delivered(path, &waiting.id);
    host.finish();
}

#[test]
fn the_background_command_returns_while_the_task_runs() {
    let dir = project();
    let host = Server::holding(replies(), 0);
    // `output` só volta quando ninguém mais segura a saída do comando.
    let output = command(dir.path(), &host.url)
        .args([
            "run",
            "--background",
            "--json",
            "--prompt",
            "Grave o valor em valor.txt",
        ])
        .output()
        .unwrap();
    let status = json_of(&output);
    assert_eq!(status["terminal"], false, "{status}");
    host.release();
    assert_delivered(dir.path(), status["task_id"].as_str().unwrap());
    host.finish();
}

#[test]
fn a_question_is_answered_over_mcp() {
    let dir = project();
    let question = json!({
        "status": "needs_decision", "summary": "há duas formas", "remaining": [],
        "question": "Qual formato?", "options": ["txt", "json"],
    });
    let mut script = vec![text("plano"), text(&question.to_string())];
    script.extend(replies());
    let host = Server::start(script);
    let mut client = Client::open(command(dir.path(), &host.url));
    let run = json!({"objective": "Grave o valor", "planner": "claude/opus"});
    let task = client.ok("orchestrator_run", run);
    let id = task["task_id"].as_str().unwrap();
    let started = Instant::now();
    let status = loop {
        let status = client.ok("orchestrator_status", json!({"task_id": id}));
        if status["status"] == "WAITING_FOR_USER" {
            break status;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "{status}");
        sleep(Duration::from_millis(50));
    };
    assert_eq!(status["question"], "Qual formato?");
    assert_eq!(status["options"], json!(["txt", "json"]));
    let before_wait = Instant::now();
    let compact = client.ok(
        "orchestrator_status",
        json!({"task_id": id, "wait_seconds": 50}),
    );
    assert!(before_wait.elapsed() < Duration::from_secs(35));
    assert_eq!(compact["status"], "WAITING_FOR_USER");
    assert_eq!(compact["question"], status["question"]);
    assert_eq!(compact["options"], status["options"]);
    assert_eq!(compact["next_action"], "orchestrator_message");
    assert!(compact["cursor"].is_string());
    assert!(compact.get("chain").is_none());
    let queued = client.ok("orchestrator_run", json!({"objective": "Outra tarefa"}));
    assert_eq!(queued["status"], "QUEUED");
    assert_eq!(queued["blocked_by"], id);
    assert_eq!(queued["blocked_reason"], "waiting_for_user");
    assert!(
        queued["message"]
            .as_str()
            .unwrap()
            .contains("orchestrator_message")
    );
    let queued_id = queued["task_id"].as_str().unwrap();
    assert_eq!(
        client.ok("orchestrator_cancel", json!({"task_id": queued_id}))["status"],
        "CANCELLED"
    );
    assert_eq!(
        client.ok("orchestrator_status", json!({"task_id": id}))["question"],
        status["question"]
    );
    client.ok(
        "orchestrator_message",
        json!({"task_id": id, "message": "txt"}),
    );
    assert_delivered(dir.path(), id);
    let bodies = host.finish();
    // Continua com o modelo pedido no começo.
    assert_eq!(bodies[2]["model"], "claude/opus");
    assert!(bodies[2]["input"].to_string().contains("txt"));
}

#[test]
fn scope_question_survives_process_exit_and_can_be_answered_or_cancelled() {
    use orchestrator_runtime::checkpoint::Checkpoint;

    for cancel in [false, true] {
        let dir = project();
        let path = dir.path();
        let question = json!({
            "status": "scope_needed", "summary": "O índice deve ficar na raiz",
            "scope_paths": ["INDICE.md"],
        });
        let mut script = vec![text("plano original"), text(&question.to_string())];
        if !cancel {
            script.push(calls(&[(
                "write_file",
                json!({"path": "INDICE.md", "content": "índice"}),
            )]));
            script.extend(replies().into_iter().skip(2));
        }
        let host = Server::start(script);
        let output = command(path, &host.url)
            .args([
                "run",
                "--json",
                "--scope",
                "src",
                "--prompt",
                "Prepare um índice para a entrega",
            ])
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(3),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let run = json_of(&output);
        let id = run["task"]["id"].as_str().unwrap();
        assert!(Checkpoint::load(path, id).unwrap().is_some());
        let mut client = Client::open(command(path, &host.url));
        let compact = client.ok(
            "orchestrator_status",
            json!({"task_id": id, "wait_seconds": 50}),
        );
        let result = client.ok("orchestrator_result", json!({"task_id": id}));
        for shown in [&compact, &result] {
            let message = shown["message"].as_str().unwrap();
            assert!(
                message.contains("A decisão é do usuário")
                    && message.contains("não responda por ele"),
                "{message}"
            );
        }
        for shown in [
            run.clone(),
            compact,
            result,
            query(path, "status", id),
            query(path, "result", id),
        ] {
            assert_eq!(shown["scope_paths"], json!(["INDICE.md"]));
            assert_eq!(
                shown["options"],
                json!(["Ampliar o escopo", "Manter o escopo"])
            );
            let question = shown["question"].as_str().unwrap();
            assert!(
                question.contains("INDICE.md") && question.contains("O índice deve ficar na raiz")
            );
        }
        for query_name in ["status", "result"] {
            let shown = command(path, &host.url)
                .args(["task", query_name, id, "--text"])
                .output()
                .unwrap();
            assert!(shown.status.success());
            let shown = String::from_utf8(shown.stdout).unwrap();
            assert!(
                shown.contains("INDICE.md")
                    && shown.contains("Ampliar o escopo")
                    && shown.contains("Manter o escopo")
            );
        }
        if cancel {
            assert_eq!(
                client.ok("orchestrator_cancel", json!({"task_id": id}))["status"],
                "CANCELLED"
            );
            assert!(Checkpoint::load(path, id).unwrap().is_none());
            assert_eq!(host.finish().len(), 2);
        } else {
            client.ok(
                "orchestrator_message",
                json!({"task_id": id, "message": "Ampliar o escopo"}),
            );
            let status = wait_for_the_end(path, id);
            assert_eq!(status["status"], "COMPLETED", "{status}");
            assert_eq!(status["scope"], json!(["INDICE.md", "src"]));
            let bodies = host.finish();
            let resumed = bodies[2]["input"].to_string();
            assert!(
                resumed.contains("plano original")
                    && resumed.contains("Resposta: Ampliar o escopo"),
                "{resumed}"
            );
        }
    }
}

#[test]
fn expanding_scope_resolves_the_warning_in_status_events_and_watch() {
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
    let question = json!({
        "status": "scope_needed", "summary": "O índice precisa ficar na raiz",
        "scope_paths": ["valor.txt"],
    });
    let mut script = vec![
        text("plano"),
        calls(&[("run_command", json!({"command": "echo indice > valor.txt"}))]),
        text(&question.to_string()),
    ];
    script.extend(replies().into_iter().skip(1));
    let host = Server::start(script);
    let output = command(path, &host.url)
        .args([
            "run",
            "--json",
            "--scope",
            "src",
            "--prompt",
            "Prepare valor.txt",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let waiting = json_of(&output);
    let id = waiting["task"]["id"].as_str().unwrap();
    let status = command(path, &host.url)
        .args(["task", "status", id, "--text"])
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
    let shown = String::from_utf8(status.stdout).unwrap();
    assert!(
        shown
            .lines()
            .any(|line| line.contains("aviso:") && line.contains("valor.txt")),
        "{shown}"
    );
    let mut client = Client::open(command(path, &host.url));
    client.ok(
        "orchestrator_message",
        json!({"task_id": id, "message": "Ampliar o escopo"}),
    );
    let status = wait_for_the_end(path, id);
    assert_eq!(status["status"], "COMPLETED", "{status}");
    assert_eq!(status["warnings"], json!([]));
    let repo = orchestrator_runtime::repository::Repository::open(
        &orchestrator_runtime::workspace::database_path(path),
    )
    .unwrap();
    let events = orchestrator_runtime::view::events(&repo, id, 0, 500).unwrap();
    assert!(
        events.to_string().contains("Desvio de escopo resolvido"),
        "{events}"
    );
    let output = watch(path, &host.url, id, &["--all"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let shown = String::from_utf8(output.stdout).unwrap();
    assert!(shown.contains("Desvio de escopo resolvido"), "{shown}");
    assert!(!shown.contains("fora do escopo declarado (0)"), "{shown}");
    assert_eq!(host.finish().len(), 6);
}

#[test]
fn scope_expansion_waits_for_a_running_neighbor_without_losing_the_answer() {
    use orchestrator_runtime::checkpoint::Checkpoint;

    let dir = project();
    let path = dir.path();
    let config = path.join(".orchestrator/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("policies.json"), r#"{"max_parallel_tasks":2}"#).unwrap();
    let question = json!({
        "status": "scope_needed", "summary": "Preciso editar o índice",
        "scope_paths": ["valor.txt"],
    });
    let mut script = vec![text("plano original"), text(&question.to_string())];
    script.extend(replies());
    script.extend(replies().into_iter().skip(1));
    let host = Server::holding(script, 2);
    let output = command(path, &host.url)
        .args([
            "run",
            "--json",
            "--scope",
            "src",
            "--prompt",
            "Atualize o índice",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let waiting = json_of(&output);
    let id = waiting["task"]["id"].as_str().unwrap();
    let output = command(path, &host.url)
        .args([
            "run",
            "--background",
            "--json",
            "--scope",
            "valor.txt",
            "--prompt",
            "Prepare o valor",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let active = json_of(&output);
    assert_ne!(active["status"], "QUEUED", "{active}");
    wait_for(
        "vizinha admitida enquanto a primeira espera resposta",
        || host.is_holding(),
    );

    let mut client = Client::open(command(path, &host.url));
    let deferred = client.ok(
        "orchestrator_message",
        json!({"task_id": id, "message": "Ampliar o escopo"}),
    );
    assert_eq!(deferred["resume_pending"], true, "{deferred}");
    assert_eq!(deferred["wait_reason"], "scope_overlap", "{deferred}");
    let status = query(path, "status", id);
    assert_eq!(status["scope"], json!(["src"]), "{status}");
    assert!(Checkpoint::load(path, id).unwrap().is_some());
    assert_eq!(host.received(), 3);
    host.release();
    let result = wait_for_the_end(path, id);
    assert_eq!(result["status"], "COMPLETED", "{result}");
    assert_eq!(result["scope"], json!(["src", "valor.txt"]), "{result}");
    let bodies = host.finish();
    assert!(
        bodies[6].to_string().contains("Ampliar o escopo"),
        "{}",
        bodies[6]
    );
}

#[test]
fn expanded_neighbor_scope_is_forwarded_to_the_running_executor() {
    let dir = project();
    let path = dir.path();
    scoped_parallel_project(path);
    let question = json!({
        "status": "scope_needed", "summary": "Preciso editar o índice",
        "scope_paths": ["INDICE.md"],
    });
    let neighbor = Server::holding(
        vec![
            text("plano"),
            text(&question.to_string()),
            text("resposta retida"),
        ],
        2,
    );
    let other = start_scoped_background(path, &neighbor, "src", "Atualize o índice");
    wait_for("vizinha aguarda decisão de escopo", || {
        query(path, "status", &other)["status"] == "WAITING_FOR_USER"
    });

    let mut script = replies();
    script.insert(
        2,
        calls(&[("run_command", json!({"command": "echo conferencia"}))]),
    );
    let executor = Server::holding(script, 2);
    let id = start_scoped_background(path, &executor, "valor.txt", "Grave valor.txt");
    wait_for("executor recebeu o escopo inicial", || {
        executor.is_holding()
    });
    let mut client = Client::open(command(path, &neighbor.url));
    client.ok(
        "orchestrator_message",
        json!({"task_id": other, "message": "Ampliar o escopo"}),
    );
    wait_for("vizinha retomou com escopo ampliado", || {
        let status = query(path, "status", &other);
        neighbor.is_holding()
            && status["scope"].as_array().is_some_and(|scope| {
                scope.len() == 2
                    && scope.contains(&json!("src"))
                    && scope.contains(&json!("INDICE.md"))
            })
    });
    executor.release();
    assert_delivered(path, &id);
    let requests = executor.finish();
    assert!(
        requests[1]["instructions"]
            .as_str()
            .unwrap()
            .contains(&other)
    );
    let input = requests[3]["input"].to_string();
    assert!(
        input.contains("Tarefas vizinhas no mesmo projeto")
            && input.contains(&other)
            && input.contains("INDICE.md"),
        "{input}"
    );
    client.ok("orchestrator_cancel", json!({"task_id": other}));
    neighbor.release();
    assert_eq!(wait_for_the_end(path, &other)["status"], "CANCELLED");
    neighbor.finish();
}

#[test]
fn stage_chain_is_visible_in_mcp_and_both_cli_formats() {
    let dir = project();
    let path = dir.path();
    let host = Server::holding(replies(), 0);
    let mut client = Client::open(command(path, &host.url));
    let task = client.ok(
        "orchestrator_run",
        json!({"objective": "Grave o valor em valor.txt"}),
    );
    let id = task["task_id"].as_str().unwrap();
    wait_for("planejador com cadeia aberta", || host.is_holding());

    let mcp = client.ok("orchestrator_status", json!({"task_id": id}));
    let cli = |format: &str| {
        let output = command(path, &host.url)
            .args(["task", "status", id, format])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        output
    };
    let status = json_of(&cli("--json"));
    assert_eq!(mcp["current_stage"], "plan");
    assert_eq!(status["current_stage"], "plan");
    assert_eq!(mcp["chain"], status["chain"]);
    assert_eq!(status["chain"].as_array().unwrap().len(), 6);
    let text = String::from_utf8(cli("--text").stdout).unwrap();
    let status_lines: Vec<_> = text.lines().skip(1).collect();
    assert_eq!(
        status_lines,
        [
            "escopo: — (unknown)",
            "analyze: DONE (tentativa 1)",
            "plan: RUNNING (tentativa 1)",
            "execute: PENDING (tentativa 1)",
            "test: PENDING (tentativa 1)",
            "validate: PENDING (tentativa 1)",
            "document: PENDING (tentativa 1)",
        ]
    );

    host.release();
    assert_delivered(path, id);
    let terminal = json_of(&cli("--json"));
    host.finish();
    assert_eq!(terminal.get("current_stage"), Some(&Value::Null));
    assert!(
        terminal["chain"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["status"] == "DONE")
    );
}

#[test]
fn a_task_can_be_cancelled_over_mcp() {
    let dir = project();
    let host = Server::holding(replies(), 0);
    let mut client = Client::open(command(dir.path(), &host.url));
    let task = client.ok("orchestrator_run", json!({"objective": "Grave o valor"}));
    let id = task["task_id"].as_str().unwrap();
    wait_for("planejador da tarefa a cancelar", || host.is_holding());
    let active = client.ok("orchestrator_status", json!({"task_id": id}));
    assert_eq!(active["current_stage"], "plan");
    client.ok(
        "orchestrator_cancel",
        json!({"task_id": id, "reason": "mudei de ideia"}),
    );
    let status = wait_for_the_end(dir.path(), id);
    assert_eq!(status["status"], "CANCELLED");
    assert_eq!(status["error"], "mudei de ideia");
    assert_eq!(status.get("current_stage"), Some(&Value::Null));
    let chain = status["chain"].as_array().unwrap();
    assert_eq!(chain.len(), 6);
    assert_eq!(chain[0]["status"], "DONE");
    assert!(chain[1..].iter().all(|row| row["status"] == "CANCELLED"));
    host.release();
}

#[test]
fn cancelled_scope_question_result_keeps_files_already_written() {
    let dir = project();
    let path = dir.path();
    let question = json!({
        "status": "scope_needed",
        "summary": "O índice precisa ficar na raiz",
        "scope_paths": ["INDICE.md"],
    });
    let host = Server::start(vec![
        text("plano"),
        calls(&[(
            "write_file",
            json!({"path": "valor.txt", "content": "certo"}),
        )]),
        text(&question.to_string()),
    ]);
    let id = start_scoped_background(
        path,
        &host,
        "valor.txt",
        "Grave valor.txt e prepare o índice",
    );
    wait_for("executor aguarda decisão de escopo", || {
        query(path, "status", &id)["status"] == "WAITING_FOR_USER"
    });
    let mut client = Client::open(command(path, &host.url));
    assert_eq!(
        client.ok("orchestrator_cancel", json!({"task_id": id}))["status"],
        "CANCELLED"
    );
    let result = query(path, "result", &id);
    assert_eq!(result["status"], "CANCELLED", "{result}");
    assert_eq!(result["changed_files"], json!(["valor.txt"]), "{result}");
    let requests = host.finish();
    let input = requests[2]["input"].to_string();
    assert!(
        input.contains("function_call_output") && input.contains("valor.txt"),
        "{input}"
    );
}

#[test]
fn cancelled_executor_result_keeps_files_already_written() {
    let dir = project();
    let path = dir.path();
    let host = Server::holding(replies().into_iter().take(3).collect(), 2);
    let id = start_scoped_background(path, &host, "valor.txt", "Grave valor.txt");
    wait_for("executor escreveu e aguarda o modelo", || {
        host.is_holding() && path.join("valor.txt").is_file()
    });
    let mut client = Client::open(command(path, &host.url));
    client.ok("orchestrator_cancel", json!({"task_id": id}));
    host.release();
    wait_for("resultado cancelado com arquivos", || {
        let result = query(path, "result", &id);
        result["status"] == "CANCELLED" && result["changed_files"] == json!(["valor.txt"])
    });
    let requests = host.finish();
    assert!(
        requests[2]["input"]
            .to_string()
            .contains("function_call_output")
    );
}

#[test]
fn speaks_the_protocol() {
    let dir = project();
    let catalog = json!({"data": [{"id": "claude/default"}, {"id": "codex/default"}]});
    let host = Server::start(vec![(200, catalog.clone()), (200, catalog)]);
    let mut client = Client::open(command(dir.path(), &host.url));
    // Um cliente da revisão de 2026 sonda antes de voltar ao `initialize`.
    assert_eq!(
        client.ask("server/discover", json!({}))["error"]["code"],
        -32601
    );
    for (asked, given) in [("2025-06-18", "2025-06-18"), ("2099-01-01", "2025-11-25")] {
        let reply = client.ask("initialize", json!({"protocolVersion": asked}));
        assert_eq!(reply["result"]["protocolVersion"], given);
        assert_eq!(reply["id"], 7);
    }
    // Notificação não tem resposta: a próxima linha já é a do `ping`.
    let stdin = client.server.stdin.as_mut().unwrap();
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
    )
    .unwrap();
    assert_eq!(client.ask("ping", json!({}))["result"], json!({}));
    assert_eq!(client.send("{quebrado")["error"]["code"], -32700);
    let tools = client.ask("tools/list", json!({}));
    let tools = tools["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().all(|t| t["inputSchema"]["type"] == "object"));
    assert_eq!(tools.len(), 13);
    for (name, read_only) in [
        ("orchestrator_analyze", true),
        ("orchestrator_agents", true),
        ("orchestrator_memory_search", true),
        ("orchestrator_handshake", true),
        ("orchestrator_delegate", false),
    ] {
        let tool = tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("falta {name}"));
        assert_eq!(tool["annotations"]["readOnlyHint"], read_only, "{name}");
    }
    let unknown = client.ask("tools/call", json!({"name": "nada"}));
    assert_eq!(unknown["error"]["code"], -32602);

    let health = client.ok("orchestrator_health", json!({}));
    assert_eq!(health["status"], "healthy", "{health}");
    assert_eq!(
        health["ai_host"]["models"],
        json!(["claude/default", "codex/default"])
    );
    let agents = client.ok("orchestrator_agents", json!({}));
    assert_eq!(
        agents["agents"],
        json!([
            {"id": "claude/default", "provider": "claude"},
            {"id": "codex/default", "provider": "codex"}
        ])
    );
    assert_eq!(agents["default_roles"]["executor"], "codex/default");
    host.finish();

    let (text, failed) = client.call("orchestrator_status", json!({"task_id": "nenhuma"}));
    assert!(failed && text.contains("nenhuma"), "{text}");
    let same = json!({"objective": "x", "executor": "claude"});
    let (text, failed) = client.call("orchestrator_run", same);
    assert!(failed && text.contains("provedor diferente"), "{text}");
    let outside = project();
    let run = json!({"objective": "x", "workspace": outside.path()});
    let (text, failed) = client.call("orchestrator_run", run);
    assert!(failed && text.contains("fora do projeto"), "{text}");
}

#[test]
fn mcp_delegate_does_not_wait_for_the_active_run_or_occupy_its_queue() {
    let dir = project();
    let path = dir.path();
    let writer = Server::holding(replies(), 0);
    let mut client = Client::open(command(path, &writer.url));
    let task = client.ok("orchestrator_run", json!({"objective": "Grave o valor"}));
    let id = task["task_id"].as_str().unwrap();
    wait_for("run ativo no primeiro ai-host", || writer.is_holding());

    let reviewer = Server::start(vec![text("Opinião independente")]);
    let mut review_client = Client::open(command(path, &reviewer.url));
    let review = review_client.ok("orchestrator_delegate", json!({
        "agent": "claude", "role": "validator", "objective": "Revise o projeto", "timeout_seconds": 30
    }));
    assert_eq!(review["status"], "completed");
    assert_eq!(review["validated"], false);
    assert!(!path.join("valor.txt").exists());
    let review_id = review["task_id"].as_str().unwrap();
    assert_ne!(review_id, id);
    let result = review_client.ok("orchestrator_result", json!({"task_id": review_id}));
    assert_ne!(result["approved"], true);
    assert_eq!(reviewer.finish().len(), 1);

    drop(command(path, &writer.url));
    writer.release();
    assert_delivered(path, id);
    assert_eq!(writer.finish().len(), 4);
}

#[test]
fn mcp_delegate_persists_a_terminal_record_when_the_deadline_expires() {
    use orchestrator_runtime::{repository::Repository, workspace::database_path};

    let dir = project();
    let host = Server::holding(vec![text("Resposta depois do prazo")], 0);
    let mut client = Client::open(command(dir.path(), &host.url));
    let (body, failed) = client.call("orchestrator_delegate", json!({
        "agent": "claude", "role": "planner", "objective": "Revise o projeto", "timeout_seconds": 1
    }));
    assert!(failed, "{body}");
    let result: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(result["status"], "timeout");
    assert_eq!(result["timeout_seconds"], 1);
    assert_eq!(result["validated"], false);
    let db = database_path(dir.path());
    let task = Repository::open(&db)
        .unwrap()
        .require(result["task_id"].as_str().unwrap())
        .unwrap();
    assert_eq!(task.status.as_str(), "INCOMPLETE");
    host.release();
}

#[test]
fn mcp_delegate_cancels_on_notification_or_eof() {
    use orchestrator_runtime::{repository::Repository, workspace::database_path};

    for notify in [true, false] {
        let dir = project();
        let host = Server::holding(vec![text("resposta tardia")], 0);
        let mut client = Client::open(command(dir.path(), &host.url));
        let input = client.server.stdin.as_mut().unwrap();
        writeln!(input, "{}", json!({"jsonrpc":"2.0", "id":"pending", "method":"tools/call", "params":{"name":"orchestrator_delegate", "arguments":{"agent":"claude", "role":"planner", "objective":"Revise o projeto"}}})).unwrap();
        wait_for("modelo recebeu a consulta", || host.is_holding());
        if notify {
            writeln!(input, "{}", json!({"jsonrpc":"2.0", "method":"notifications/cancelled", "params":{"requestId":"pending"}})).unwrap();
        } else {
            drop(client.server.stdin.take());
            wait_for("MCP encerrou sem aguardar o modelo", || {
                client.server.try_wait().unwrap().is_some()
            });
        }
        let db = database_path(dir.path());
        wait_for("registro final da delegação cancelada", || {
            Repository::open_read_only(&db)
                .ok()
                .flatten()
                .and_then(|repo| repo.list_tasks(2).ok())
                .is_some_and(|tasks| tasks.len() == 1 && tasks[0].status.as_str() == "CANCELLED")
        });
        let conn = rusqlite::Connection::open(&db).unwrap();
        let status: String = conn
            .query_row("SELECT status FROM agent_runs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(status, "cancelled");
        let memories: i64 = conn
            .query_row("SELECT count(*) FROM memories", [], |row| row.get(0))
            .unwrap();
        assert_eq!(memories, 0);
        assert!(!dir.path().join(".orchestrator/memory/learnings").exists());
        host.release();
        if notify {
            assert_eq!(client.ask("ping", json!({}))["id"], 7);
        }
        assert_eq!(host.finish().len(), 1);
    }
}

#[test]
fn mcp_delegate_keeps_stdio_responsive_and_records_only_at_completion() {
    use orchestrator_runtime::{repository::Repository, workspace::database_path};

    let dir = project();
    let rules = dir.path().join(".cursor/rules");
    fs::create_dir_all(&rules).unwrap();
    fs::write(
        rules.join("review.md"),
        "---\nalwaysApply: true # revisão\n---",
    )
    .unwrap();
    let review = "- Plano  \r\n  - Etapa\r\n\r\n    cargo test";
    let host = Server::holding(vec![text(review)], 0);
    let mut server = command(dir.path(), &host.url);
    let mut child = server
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn_guarded()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (send, replies) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let receive = || -> Value {
        let line = replies
            .recv_timeout(Duration::from_secs(30))
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let input = child.stdin.as_mut().unwrap();
    writeln!(input, "{}", json!({"jsonrpc": "2.0", "id": "review", "method": "tools/call", "params": {"name": "orchestrator_delegate", "arguments": {"agent": "claude", "role": "validator", "objective": "Revise o projeto", "context": {"scope": "marcador de contexto"}}}})).unwrap();
    wait_for("delegação retida no ai-host", || {
        if let Ok(early) = replies.try_recv() {
            panic!("resposta da delegação antes de chegar ao ai-host: {early:?}");
        }
        host.is_holding()
    });
    let db = database_path(dir.path());
    assert!(!db.exists());
    writeln!(
        input,
        "{}",
        json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})
    )
    .unwrap();
    assert_eq!(receive()["id"], 1);
    writeln!(input, "{}", json!({"jsonrpc": "2.0", "id": "review", "method": "tools/call", "params": {"name": "orchestrator_delegate", "arguments": {"agent": "claude", "role": "validator", "objective": "Revise novamente"}}})).unwrap();
    let duplicate = receive();
    assert_eq!(duplicate["id"], "review");
    assert_eq!(duplicate["error"]["code"], -32600, "{duplicate}");
    writeln!(input, "{}", json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "orchestrator_status", "arguments": {"task_id": "inexistente"}}})).unwrap();
    let status = receive();
    assert_eq!(status["id"], 2);
    assert_eq!(status["result"]["isError"], true);
    assert!(!db.exists());
    host.release();
    let reply = receive();
    assert_eq!(reply["id"], "review");
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    let result: Value =
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(result["validated"], false);
    assert_eq!(result["summary"], review);
    let task = Repository::open(&db)
        .unwrap()
        .require(result["task_id"].as_str().unwrap())
        .unwrap();
    assert_eq!(task.status.as_str(), "COMPLETED");
    let bodies = host.finish();
    assert!(
        bodies[0]["instructions"]
            .as_str()
            .unwrap()
            .contains(".cursor/rules/review.md")
    );
    assert_eq!(bodies.len(), 1);
    assert!(
        bodies[0]["input"]
            .to_string()
            .contains("marcador de contexto")
    );
    assert!(!bodies[0]["tools"].to_string().contains("write_file"));
}

#[test]
fn mcp_delegate_rejects_write_access_before_connecting_to_the_host() {
    let dir = project();
    let path = dir.path();
    let mut server = command(path, "");
    server.env("ORCHESTRATOR_AI_HOST_CONFIG", path.join("missing.env"));
    let mut client = Client::open(server);
    for (role, read_only) in [("executor", true), ("corrector", true), ("planner", false)] {
        let (reason, failed) = client.call(
            "orchestrator_delegate",
            json!({"agent": "claude", "role": role, "objective": "Revise o projeto", "read_only": read_only}),
        );
        assert!(failed && reason.contains("orchestrator_run"), "{reason}");
    }
    assert!(!orchestrator_runtime::workspace::database_path(path).exists());
}

#[test]
fn mcp_delegate_rejects_recursive_calls_before_contacting_the_model() {
    let dir = project();
    let host = Server::start(vec![text("leitura concluída"), text("leitura concluída")]);
    for (flag, rejected) in [("1", true), ("", false), ("0", false)] {
        let mut server = command(dir.path(), &host.url);
        server.env("ORCHESTRATOR_CHILD_AGENT", flag);
        let mut client = Client::open(server);
        let (reply, failed) = client.call(
            "orchestrator_delegate",
            json!({
                "agent": "claude", "role": "planner", "objective": "Revise a estrutura do catálogo"
            }),
        );
        assert_eq!(failed, rejected, "{flag:?}: {reply}");
        if rejected {
            assert!(reply.contains("recursiva"), "{reply}");
        }
    }
    let bodies = host.finish();
    assert_eq!(bodies.len(), 2);
    assert!(bodies.iter().all(|body| {
        body["input"]
            .to_string()
            .contains("Revise a estrutura do catálogo")
    }));
}

#[test]
fn mcp_analyze_rejects_a_workspace_outside_the_project() {
    let dir = project();
    let outside = project();
    let mut client = Client::open(command(dir.path(), ""));
    let (reply, failed) = client.call(
        "orchestrator_analyze",
        json!({
            "objective": "Analise o catálogo", "workspace": outside.path()
        }),
    );
    assert!(failed, "{reply}");
}

#[test]
fn mcp_delegate_rejects_a_fifth_concurrent_request() {
    let dir = project();
    let host = Server::holding_first(vec![text("revisão concluída"); 4], 4);
    let Client { mut server, output } = Client::open(command(dir.path(), &host.url));
    let (send, replies) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in output.lines() {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let receive = || -> Value {
        let line = replies
            .recv_timeout(Duration::from_secs(30))
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let mut request = |id| {
        writeln!(
            server.stdin.as_mut().unwrap(),
            "{}",
            json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
                    "name": "orchestrator_delegate", "arguments": {
                        "agent": "claude", "role": "planner", "objective": "Revise o catálogo"
                    }
                }
            })
        )
        .unwrap();
    };
    for id in 1..=4 {
        request(id);
    }
    wait_for("quatro pedidos retidos no ai-host", || host.is_holding());
    request(5);
    let refused = receive();
    assert_eq!(refused["id"], 5);
    assert_eq!(refused["result"]["isError"], true);
    assert!(refused.to_string().contains("Limite de 4"), "{refused}");
    host.release();
    let mut ids = Vec::new();
    for _ in 0..4 {
        let reply = receive();
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        ids.push(reply["id"].as_u64().unwrap());
    }
    ids.sort_unstable();
    assert_eq!(ids, [1, 2, 3, 4]);
    let bodies = host.finish();
    assert_eq!(bodies.len(), 4);
    assert!(
        bodies
            .iter()
            .all(|body| body["input"].to_string().contains("Revise o catálogo"))
    );
}

#[test]
fn mcp_delegate_reuses_slots_after_success_failure_and_cancellation() {
    use orchestrator_runtime::{repository::Repository, workspace::database_path};

    let args =
        |objective: String| json!({"agent":"claude", "role":"planner", "objective":objective});
    let dir = project();
    let mut scripted = vec![text("revisão concluída"); 6];
    scripted.extend(vec![
        (
            401,
            json!({"error":{"code":"simulado","message":"falhou"}})
        );
        6
    ]);
    let host = Server::start(scripted);
    let mut client = Client::open(command(dir.path(), &host.url));
    for index in 0..12 {
        let objective = format!("Revise o catálogo {index}");
        let (content, failed) = client.call("orchestrator_delegate", args(objective));
        let result: Value = serde_json::from_str(&content).unwrap_or_else(|_| panic!("{content}"));
        assert_eq!(failed, index >= 6, "{result}");
        assert_eq!(
            result["status"],
            if index < 6 { "completed" } else { "failed" }
        );
    }
    let bodies = host.finish();
    for (index, body) in bodies.iter().enumerate() {
        assert!(
            body["input"]
                .to_string()
                .contains(&format!("Revise o catálogo {index}"))
        );
    }

    let dir = project();
    // Mantenha as chamadas antigas retidas para verificar que não seguram as vagas.
    let host = Server::holding_first(vec![text("resposta tardia"); 6], 6);
    let mut client = Client::open(command(dir.path(), &host.url));
    let db = database_path(dir.path());
    for index in 1..=6 {
        let input = client.server.stdin.as_mut().unwrap();
        writeln!(input, "{}", json!({"jsonrpc":"2.0", "id":index, "method":"tools/call", "params":{"name":"orchestrator_delegate", "arguments":args(format!("Confira o catálogo {index}"))}})).unwrap();
        wait_for("modelo recebeu a delegação", || host.received() == index);
        writeln!(input, "{}", json!({"jsonrpc":"2.0", "method":"notifications/cancelled", "params":{"requestId":index}})).unwrap();
        wait_for("registro final da delegação cancelada", || {
            Repository::open_read_only(&db)
                .ok()
                .flatten()
                .and_then(|repo| repo.list_tasks(10).ok())
                .is_some_and(|tasks| {
                    tasks.len() == index
                        && tasks.iter().all(|task| task.status.as_str() == "CANCELLED")
                })
        });
    }
    host.release();
    for (index, body) in host.finish().iter().enumerate() {
        assert!(
            body["input"]
                .to_string()
                .contains(&format!("Confira o catálogo {}", index + 1))
        );
    }
}

#[test]
fn mcp_delegate_describes_and_requires_a_qualified_model() {
    let dir = project();
    let host = Server::start(vec![]);
    let mut client = Client::open(command(dir.path(), &host.url));
    let tools = client.ask("tools/list", json!({}));
    let delegate = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "orchestrator_delegate")
        .unwrap();
    assert!(
        delegate["inputSchema"]["properties"]["model"]["description"]
            .as_str()
            .unwrap()
            .contains("provedor/modelo")
    );
    let (reason, failed) = client.call("orchestrator_delegate", json!({"agent":"claude", "role":"planner", "objective":"Revise o projeto", "model":"default"}));
    assert!(failed && reason.contains("provedor/modelo"), "{reason}");
    assert!(host.finish().is_empty());
}

#[test]
fn result_in_cli_and_mcp_reports_only_available_learning_artifacts() {
    let dir = project();
    let host = Server::start(replies());
    let mut client = Client::open(command(dir.path(), &host.url));
    let started = client.ok(
        "orchestrator_run",
        json!({"objective": "Implemente o valor em valor.txt"}),
    );
    let id = started["task_id"].as_str().unwrap();
    wait_for("resultado e aprendizado publicados", || {
        let result = query(dir.path(), "result", id);
        result["report"].is_string() && result["learning_path"].is_string()
    });
    let cli = query(dir.path(), "result", id);
    let mcp = client.ok("orchestrator_result", json!({"task_id": id}));
    assert_eq!(cli["status"], "COMPLETED");
    assert!(
        cli["session_digest"]
            .as_str()
            .unwrap()
            .contains("valor.txt")
    );
    for key in ["session_digest", "learning_path"] {
        assert_eq!(cli[key], mcp[key], "{key}");
    }
    let path = dir.path().join(cli["learning_path"].as_str().unwrap());
    assert!(path.is_file());
    fs::remove_file(path).unwrap();
    let result = query(dir.path(), "result", id);
    assert_eq!(result["session_digest"], cli["session_digest"]);
    assert!(result.get("learning_path").is_none());
    let bodies = host.finish();
    assert!(bodies[0]["input"].to_string().contains("valor.txt"));
}

#[test]
fn mcp_memory_filters_before_limiting_and_hides_before_truncation() {
    use orchestrator_runtime::{repository::Repository, workspace::database_path};

    let dir = project();
    let db = database_path(dir.path());
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    drop(Repository::open(&db).unwrap());
    let mut conn = rusqlite::Connection::open(db).unwrap();
    let tx = conn.transaction().unwrap();
    let insert = "INSERT INTO memories (kind, task_id, content) VALUES (?1, ?2, ?3)";
    for _ in 0..55 {
        tx.execute(
            insert,
            (
                "episode",
                "task-example",
                "regressão antiga de catálogo com dados para revisão",
            ),
        )
        .unwrap();
    }
    let marker = ["seg", "redo"].concat();
    let content = format!("regressão {} {marker} fim", "x".repeat(385));
    assert!(
        content.find(&marker).unwrap() >= 400
            || content
                .chars()
                .take(400)
                .collect::<String>()
                .ends_with("segr")
    );
    tx.execute(insert, ("episode", "task-example", &content))
        .unwrap();
    for _ in 0..101 {
        tx.execute(insert, ("other", "unrelated", "regressão recente"))
            .unwrap();
    }
    tx.commit().unwrap();
    drop(conn);

    let host = Server::start(vec![]);
    let mut client = Client::open(command(dir.path(), &host.url));
    let result = client.ok(
        "orchestrator_memory_search",
        json!({
            "query": format!("regressão {marker}"), "types": ["episode"], "limit": 999
        }),
    );
    let entries = result["results"].as_array().unwrap();
    assert_eq!(entries.len(), 50);
    assert!(
        entries
            .iter()
            .all(|entry| entry["kind"] == "episode" && entry["task_id"] == "task-example")
    );
    assert!(!result["query"].as_str().unwrap().contains(&marker));
    let excerpt = entries[0]["content"].as_str().unwrap();
    assert!(excerpt.chars().count() <= 401);
    assert!(!excerpt.contains("segr"), "fragmento do segredo no trecho");
    for query in ["de com para", "gress"] {
        let result = client.ok(
            "orchestrator_memory_search",
            json!({"query": query, "types": ["episode"]}),
        );
        assert_eq!(result["results"], json!([]), "{query}: {result}");
    }
    assert!(host.finish().is_empty());
}

#[test]
fn mcp_read_only_tools_work_without_creating_a_database() {
    let dir = project();
    let path = dir.path();
    let mut server = command(path, "");
    server.env("ORCHESTRATOR_AI_HOST_CONFIG", path.join("missing.env"));
    let mut client = Client::open(server);
    let analysis = client.ok(
        "orchestrator_analyze",
        json!({"objective": "Corrija um bug em Rust\nAC-001: Teste de regressão passa"}),
    );
    assert!(analysis["confidence"].is_null());
    assert!(
        analysis["languages"]
            .as_array()
            .unwrap()
            .contains(&json!("rust"))
    );
    assert!(
        !analysis["acceptance_criteria"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(analysis["recommended_roles"]["executor"], "codex/default");
    assert_eq!(analysis["read_only"], true);
    let handshake = client.ok("orchestrator_handshake", json!({}));
    let schema: Value = serde_json::from_str(include_str!(
        "../../packages/protocol/schemas/handshake.json"
    ))
    .unwrap();
    assert_eq!(
        handshake["protocol_version"],
        schema["properties"]["protocol_version"]["const"]
    );
    assert_eq!(handshake["runtime_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        handshake["capabilities"],
        json!(["events", "mcp", "messages", "runs", "tasks"])
    );
    use sha2::{Digest, Sha256};
    let binary = fs::read(env!("CARGO_BIN_EXE_orchestrator-runtime-rs")).unwrap();
    let expected: String = Sha256::digest(binary)[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(handshake["code_fingerprint"], expected);
    let search = client.ok("orchestrator_memory_search", json!({"query": "regressão"}));
    assert_eq!(search["results"], json!([]));
    assert!(!orchestrator_runtime::workspace::database_path(path).exists());
    let (reason, failed) = client.call("orchestrator_agents", json!({}));
    assert!(failed && reason.contains("missing.env"), "{reason}");
}

#[test]
fn finished_baseline_is_saved_while_the_planner_is_still_running() {
    use orchestrator_runtime::{
        checkpoint::Checkpoint, repository::Repository, workspace::database_path,
    };

    let dir = project();
    let path = dir.path();
    fs::write(
        path.join("package.json"),
        r#"{"scripts":{"test":"node --version"}}"#,
    )
    .unwrap();
    let host = Server::holding(replies(), 0);
    let mut client = Client::open(command(path, &host.url));
    let task = client.ok(
        "orchestrator_run",
        json!({"objective": "Grave o valor após a preparação"}),
    );
    let id = task["task_id"].as_str().unwrap();
    wait_for("planejador ainda em andamento", || host.is_holding());
    let database = database_path(path);
    wait_for("a suíte de base terminou", || {
        Repository::open(&database)
            .unwrap()
            .list_events(id)
            .unwrap()
            .iter()
            .any(|event| event.kind == "test_completed" && event.data["phase"] == "baseline:")
    });
    // O evento pode chegar pouco antes da troca atômica do arquivo.
    wait_for(
        "a suíte concluída foi gravada no ponto de retomada antes do plano",
        || {
            Checkpoint::load(path, id).unwrap().is_some_and(|saved| {
                saved.plan.is_none() && saved.baseline_tests.len() == 1 && !saved.developed
            })
        },
    );
    host.release();
    assert_delivered(path, id);
    assert_eq!(host.finish().len(), replies().len());
}

#[test]
fn resuming_preparation_reuses_the_plan_and_checks_whether_the_base_changed() {
    use orchestrator_runtime::{
        checkpoint::Checkpoint, repository::Repository, workspace::database_path,
    };

    for changed in [false, true] {
        let dir = project();
        let path = dir.path();
        let control = tempfile::tempdir().unwrap();
        let first = control.path().join("first");
        let second = control.path().join("second");
        let released = control.path().join("released");
        fs::write(path.join(".gitignore"), "/.orchestrator/\n").unwrap();
        fs::write(
            path.join("package.json"),
            r#"{"scripts":{"test":"node suite.cjs"}}"#,
        )
        .unwrap();
        fs::write(
            path.join("suite.cjs"),
            format!("const fs = require('node:fs'); if (!fs.existsSync('../valor.txt')) fs.appendFileSync({}, 'x');", json!(first),),
        )
        .unwrap();
        // A segunda suíte npm precisa estar em outra subpasta, sem npm na raiz.
        fs::create_dir(path.join("a")).unwrap();
        fs::create_dir(path.join("b")).unwrap();
        for name in ["package.json", "suite.cjs"] {
            fs::rename(path.join(name), path.join("a").join(name)).unwrap();
        }
        fs::copy(path.join("a/package.json"), path.join("b/package.json")).unwrap();
        fs::write(path.join("b/suite.cjs"), format!(
            "const fs = require('node:fs'); if (!fs.existsSync('../valor.txt')) fs.appendFileSync({}, 'x'); const timer = setInterval(() => {{ if (fs.existsSync({})) clearInterval(timer); }}, 25);",
            json!(second), json!(released),
        )).unwrap();
        git(path, &["init", "-q"]);
        git(path, &["add", "--", ".gitignore", "a", "b"]);
        git(path, &["commit", "-qm", "base"]);
        let host = Server::start(replies());
        let mut client = Client::open(command(path, &host.url));
        let task = client.ok(
            "orchestrator_run",
            json!({"objective": "Grave o valor após a preparação"}),
        );
        let id = task["task_id"].as_str().unwrap();
        wait_for("plano pronto e segunda suíte em andamento", || {
            second.exists()
                && Checkpoint::load(path, id).unwrap().is_some_and(|saved| {
                    saved.plan.is_some() && saved.baseline_tests.len() == 1 && !saved.developed
                })
        });
        let database = database_path(path);
        wait_for("sinal com o PID do worker", || {
            Repository::open(&database)
                .unwrap()
                .list_events(id)
                .unwrap()
                .iter()
                .any(|event| event.kind == "loop_progress")
        });
        kill_worker(path, id);
        fs::write(&released, "").unwrap();
        if changed {
            fs::write(path.join("mudanca.txt"), "mudança entre queda e retomada").unwrap();
        }
        wait_for("worker interrompido", || {
            query(path, "status", id)["interrupted"] == true
        });
        client.ok("orchestrator_resume", json!({"task_id": id}));
        assert_delivered(path, id);
        assert_eq!(fs::read(&first).unwrap().len(), if changed { 2 } else { 1 });
        assert_eq!(fs::read(&second).unwrap().len(), 2);
        let result = query(path, "result", id);
        assert_eq!(
            result["warnings"]
                .to_string()
                .contains("Suítes de base descartadas"),
            changed
        );
        assert_eq!(host.finish().len(), replies().len());
    }
}

#[test]
fn an_interrupted_task_continues_from_where_it_stopped() {
    let dir = project();
    fs::write(dir.path().join(".gitignore"), "/.orchestrator/\n").unwrap();
    git(dir.path(), &["init", "-q"]);
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-qm", "base"]);
    let part = calls(&[(
        "write_file",
        json!({"path": "parte.txt", "content": "feito antes da queda"}),
    )]);
    let mut script = vec![text("1. gravar parte.txt 2. gravar valor.txt"), part];
    // O executor é derrubado à espera desta resposta, que se perde com ele.
    script.push(text("perdida"));
    script.extend(replies().drain(1..));
    let host = Server::holding(script, 2);
    let mut client = Client::open(command(dir.path(), &host.url));
    let run = json!({"objective": "Grave os dois arquivos"});
    let task = client.ok("orchestrator_run", run);
    let id = task["task_id"].as_str().unwrap();
    let (text, failed) = client.call("orchestrator_resume", json!({"task_id": id}));
    assert!(failed && text.contains("não foi interrompida"), "{text}");

    wait_for("parte.txt", || host.is_holding());
    assert!(dir.path().join("parte.txt").exists());
    let before = client.ok(
        "orchestrator_status",
        json!({"task_id": id, "wait_seconds": 0}),
    );
    kill_worker(dir.path(), id);
    host.release();
    wait_for("interrompida", || {
        query(dir.path(), "status", id)["interrupted"] == true
    });
    let started_wait = Instant::now();
    let stopped = client.ok(
        "orchestrator_status",
        json!({"task_id": id, "wait_seconds": 50, "cursor": before["cursor"]}),
    );
    assert!(started_wait.elapsed() < Duration::from_secs(40));
    assert_eq!(stopped["interrupted"], true);
    assert_eq!(stopped["next_action"], "orchestrator_resume");
    assert_ne!(stopped["cursor"], before["cursor"]);

    let database = orchestrator_runtime::workspace::database_path(dir.path());
    let runs = database.with_file_name("runs");
    let refuse = |client: &mut Client| {
        let (text, failed) = client.call(
            "orchestrator_run",
            json!({"objective": "Outra tarefa", "queue": false}),
        );
        assert!(failed, "{text}");
        for expected in [id, "interrompida", "resume", "cancel"] {
            assert!(text.contains(expected), "{text}");
        }
    };
    refuse(&mut client);
    rusqlite::Connection::open(database)
        .unwrap()
        .execute(
            "UPDATE task_events SET timestamp = '2020-01-01T00:00:00+00:00' WHERE task_id = ?1",
            [id],
        )
        .unwrap();
    refuse(&mut client);
    let queued = client.ok("orchestrator_run", json!({"objective": "Outra tarefa"}));
    assert_eq!(queued["status"], "QUEUED");
    assert_eq!(queued["blocked_by"], id);
    assert_eq!(queued["blocked_reason"], "interrupted");
    let hint = queued["message"].as_str().unwrap();
    assert!(hint.contains(&format!("resume {id}")) && hint.contains(&format!("cancel {id}")));
    let queued_id = queued["task_id"].as_str().unwrap();
    assert_eq!(
        client.ok("orchestrator_cancel", json!({"task_id": queued_id}))["status"],
        "CANCELLED"
    );
    assert_eq!(query(dir.path(), "status", id)["interrupted"], true);
    assert!(runs.join(format!("{id}.json")).is_file());
    assert!(runs.join(format!("{id}.lock")).is_file());

    client.ok("orchestrator_resume", json!({"task_id": id}));
    let status = wait_for_the_end(dir.path(), id);
    let result = query(dir.path(), "result", id);
    assert_eq!(status["status"], "COMPLETED", "{result}");
    assert_eq!(status["interrupted"], false);
    // O que foi feito antes da queda conta, e a volta interrompida não.
    assert_eq!(result["changed_files"], json!(["parte.txt", "valor.txt"]));
    assert_eq!(result["iteration"], 1);
    assert!(result["warnings"].to_string().contains("interrompida"));
    // Sem planejar de novo: plano, dois pedidos antes da queda e três depois.
    let bodies = host.finish();
    assert_eq!(bodies.len(), 6);
    let again = bodies[3]["input"].to_string();
    assert!(
        again.contains("parte.txt") && again.contains("2. gravar valor.txt"),
        "{again}"
    );
    let runs = dir.path().join(".orchestrator/data/runs");
    // O estado final é gravado pouco antes de o executor soltar a trava e sair.
    wait_for("limpeza dos arquivos da execução", || {
        fs::read_dir(&runs).unwrap().count() == 0
    });
}

#[cfg(unix)]
#[test]
fn ctrl_c_cancels_a_foreground_run_and_removes_its_checkpoint() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    use orchestrator_runtime::{
        repository::Repository, state::TaskState, workspace::database_path,
    };

    let dir = project();
    let host = Server::holding(replies().into_iter().take(2).collect(), 1);
    let mut child = command(dir.path(), &host.url)
        .args(["run", "--prompt", "Grave o valor"])
        .spawn_guarded()
        .unwrap();
    wait_for("executor", || host.is_holding());
    let database = database_path(dir.path());
    let runs = database.with_file_name("runs");
    let id = fs::read_dir(&runs)
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().into_string().unwrap();
            name.strip_suffix(".json").map(str::to_owned)
        })
        .next()
        .expect("executor sem checkpoint");
    assert!(runs.join(format!("{id}.lock")).exists());
    kill(Pid::from_raw(child.id() as i32), Signal::SIGINT).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(130));
    host.release();
    assert_eq!(host.finish().len(), 2);
    assert_eq!(
        Repository::open(&database)
            .unwrap()
            .require(&id)
            .unwrap()
            .status,
        TaskState::Cancelled
    );
    assert_eq!(fs::read_dir(runs).unwrap().count(), 0);
}

/// Os três recomeços já foram gastos antes de uma queda do processo, que não os devolve: a
/// primeira falha para a tarefa, sem as esperas reais de 15, 30 e 60 s.
#[test]
fn an_outage_pauses_the_task_and_every_interface_says_so() {
    use orchestrator_runtime::{
        models::TaskRecord,
        repository::{Repository, TransitionNote},
        workspace::database_path,
    };

    let dir = project();
    let down = || (504, json!({"error": {"code": "x", "message": "fora"}}));
    let mut script = vec![text("1. gravar"), down(), down()];
    script.extend(replies().drain(1..));
    let host = Server::start(script);
    let mut resume = command(dir.path(), &host.url);

    let database = database_path(dir.path());
    let mut task = TaskRecord::new("Grave o valor em valor.txt", &dir.path().to_string_lossy());
    task.analysis = Some(json!({"ai_host_restarts": 3}));
    let id = task.id.clone();
    Repository::open(&database)
        .unwrap()
        .admit(&mut task, TransitionNote::new("início"))
        .unwrap();
    let runs = database.with_file_name("runs");
    fs::create_dir_all(&runs).unwrap();
    fs::write(runs.join(format!("{id}.lock")), []).unwrap();

    let output = resume.args(["resume", &id]).output().unwrap();
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let shown = String::from_utf8_lossy(&output.stdout);
    assert!(shown.contains("ai-host não respondeu"), "{shown}");
    assert!(shown.contains(&format!("resume {id}")), "{shown}");

    let followed = String::from_utf8_lossy(&output.stderr);
    assert!(followed.contains("HTTP 504"), "{followed}");
    assert!(followed.contains("tentativa 2/2"), "{followed}");
    let output = watch(dir.path(), &host.url, &id, &[]).output().unwrap();
    assert_eq!(output.status.code(), Some(4), "{output:?}");

    let mut client = Client::open(command(dir.path(), &host.url));
    let asked = json!({"task_id": id});
    for shown in [
        query(dir.path(), "status", &id),
        query(dir.path(), "result", &id),
        client.ok("orchestrator_status", asked.clone()),
        client.ok("orchestrator_result", asked.clone()),
    ] {
        assert_eq!(shown["paused"], true, "{shown}");
        assert_eq!(shown["error"], "ai_host_unavailable");
        let message = shown["message"].as_str().unwrap();
        assert!(message.contains("ai-host não respondeu"), "{message}");
        assert!(message.contains("orchestrator_resume"), "{message}");
    }

    let queued = client.ok("orchestrator_run", json!({"objective": "Outra tarefa"}));
    assert_eq!(queued["status"], "QUEUED");
    assert_eq!(queued["blocked_by"], id);
    assert_eq!(queued["blocked_reason"], "paused");
    let hint = queued["message"].as_str().unwrap();
    assert!(hint.contains(&format!("resume {id}")) && hint.contains(&format!("cancel {id}")));
    let queued_id = queued["task_id"].as_str().unwrap();
    assert_eq!(
        client.ok("orchestrator_cancel", json!({"task_id": queued_id}))["status"],
        "CANCELLED"
    );
    let before_wait = Instant::now();
    let paused = client.ok(
        "orchestrator_status",
        json!({"task_id": id, "wait_seconds": 50}),
    );
    assert!(before_wait.elapsed() < Duration::from_secs(35));
    assert_eq!(paused["paused"], true, "{paused}");
    assert_eq!(paused["next_action"], "orchestrator_resume");
    assert!(paused["cursor"].is_string());
    assert!(paused.get("chain").is_none());
    assert_eq!(
        client.ok("orchestrator_status", asked.clone())["paused"],
        true
    );
    client.ok("orchestrator_resume", asked);
    assert_delivered(dir.path(), &id);
    let status = query(dir.path(), "status", &id);
    assert!(status["error"].is_null(), "{status}");
    assert!(status.get("paused").is_none(), "{status}");
    host.finish();
}

fn watch(project: &Path, url: &str, id: &str, extra: &[&str]) -> Command {
    let mut watch = command(project, url);
    watch
        .args(["task", "watch", id, "--interval", "0.05"])
        .args(extra);
    watch
}

#[test]
fn a_foreground_run_exits_with_four_after_an_ai_host_outage() {
    let unavailable = || (504, json!({"error": {"message": "indisponível"}}));
    let mut script = vec![text("plano")];
    script.extend((0..8).map(|_| unavailable()));
    let dir = project();
    let host = Server::start(script);
    let output = command(dir.path(), &host.url)
        .args(["run", "--json", "--prompt", "Grave o valor"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let summary = json_of(&output);
    let id = summary["task"]["id"].as_str().unwrap();
    assert!(
        summary["paused"]
            .as_str()
            .unwrap()
            .contains("ai-host não respondeu")
    );
    assert_eq!(query(dir.path(), "status", id)["paused"], true);
    let output = watch(dir.path(), &host.url, id, &["--all"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let shown = String::from_utf8(output.stdout).unwrap();
    for (attempt, wait) in [(1, 15), (2, 30), (3, 60)] {
        let line = shown
            .lines()
            .find(|line| line.contains(&format!("recomeço {attempt}/3")))
            .expect("linha do recomeço");
        assert_eq!(line.matches("HTTP 504").count(), 1, "{line}");
        assert!(line.contains(&format!("espera de {wait} s")), "{line}");
    }
    host.finish();
}

#[test]
fn the_model_plan_is_private_in_events_and_watch() {
    use orchestrator_runtime::{repository::Repository, workspace::database_path};

    let dir = project();
    let marker = "PLANNER_PRIVATE_TEXT_7F24";
    let mut script = replies();
    script[0] = text(marker);
    let host = Server::start(script);
    let output = command(dir.path(), &host.url)
        .args(["run", "--json", "--prompt", "Grave o valor em valor.txt"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let result = json_of(&output);
    let id = result["task"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{result}"));
    let repo = Repository::open(&database_path(dir.path())).unwrap();
    let task = repo.require(id).unwrap();
    assert_eq!(task.analysis.unwrap()["plan_text"], marker);
    let events = repo.list_events(id).unwrap();
    assert!(events.iter().any(|event| event.kind == "plan_created"));
    assert!(!serde_json::to_string(&events).unwrap().contains(marker));
    let output = watch(dir.path(), &host.url, id, &["--json", "--all"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let watched = String::from_utf8(output.stdout).unwrap();
    assert!(watched.contains("plan_created"), "{watched}");
    assert!(!watched.contains(marker));
    host.finish();
}

#[test]
fn watch_lists_command_created_and_changed_files_without_duplicates() {
    use orchestrator_runtime::{repository::Repository, workspace::database_path};

    let dir = project();
    git(dir.path(), &["init"]);
    fs::write(dir.path().join("tracked.txt"), "antes").unwrap();
    git(dir.path(), &["add", "tracked.txt"]);
    git(dir.path(), &["commit", "-m", "base"]);
    let mut script = replies();
    script.insert(2, calls(&[("run_command", json!({"command": "echo depois > tracked.txt; echo novo > novo.txt; echo novo > api_key=inventado123.txt; echo atualizado > valor.txt"}))]));
    script.insert(
        3,
        calls(&[("run_command", json!({"command": "echo sem mudanca"}))]),
    );
    let host = Server::start(script);
    let output = command(dir.path(), &host.url)
        .args(["run", "--json", "--prompt", "Grave o valor em valor.txt"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let result = json_of(&output);
    let id = result["task"]["id"].as_str().unwrap();
    let repo = Repository::open(&database_path(dir.path())).unwrap();
    let events = repo.list_events(id).unwrap();
    let commands: Vec<_> = events
        .iter()
        .filter(|event| event.data["tool"] == "run_command" && event.data["phase"] == "finished")
        .collect();
    assert_eq!(commands.len(), 2);
    let files = commands[0].data["files"]
        .as_array()
        .expect("arquivos detectados pelo comando");
    assert_eq!(files.len(), 3, "{files:?}");
    for file in [
        json!({"path": "tracked.txt", "effect": "changed"}),
        json!({"path": "novo.txt", "effect": "created"}),
        json!({"path": "api_key=***", "effect": "created"}),
    ] {
        assert!(files.contains(&file), "{files:?}");
    }
    assert_eq!(commands[1].data["files"], json!([]));
    let output = watch(dir.path(), &host.url, id, &["--all"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let shown = String::from_utf8(output.stdout).unwrap();
    assert!(
        shown.contains("criou novo.txt") && shown.contains("alterou tracked.txt"),
        "{shown}"
    );
    assert_eq!(shown.matches("criou valor.txt").count(), 1, "{shown}");
    assert!(
        !shown.contains("alterou valor.txt") && !shown.contains("inventado123"),
        "{shown}"
    );
    host.finish();
}

#[test]
fn watch_shows_each_step_until_the_task_ends() {
    let dir = project();
    let mut script = replies();
    let failing = json!({"command": "echo segredo; exit 3"});
    script.insert(1, calls(&[("run_command", failing)]));
    let host = Server::holding(script, 2);
    let output = command(dir.path(), &host.url)
        .args(["run", "--background", "--json", "--prompt", "Grave o valor"])
        .output()
        .unwrap();
    let task = json_of(&output);
    let id = task["task_id"].as_str().unwrap();
    wait_for("executor", || host.is_holding());

    // Com o modelo retido: o que já aconteceu na etapa e a espera em andamento.
    let mut live = watch(dir.path(), &host.url, id, &[])
        .stdout(Stdio::piped())
        .spawn_guarded()
        .unwrap();
    let mut lines = BufReader::new(live.stdout.take().unwrap());
    let mut shown = String::new();
    let waiting = |shown: &str| {
        let last = shown.lines().last().unwrap_or_default();
        shown.contains("código de saída 3") && last.contains("esperando a resposta do modelo")
    };
    while !waiting(&shown) {
        assert!(lines.read_line(&mut shown).unwrap() > 0, "{shown}");
    }
    assert!(shown.contains("etapa EXECUTING"), "{shown}");
    assert!(shown.contains("rodando echo ***"), "{shown}");
    assert!(!shown.contains("etapa PLANNING"), "{shown}");
    let status = query(dir.path(), "status", id);
    let step = &status["current_step"];
    assert_eq!(step["role"], "executor", "{status}");
    assert!(step["what"].as_str().unwrap().contains("modelo"));
    assert!(step["seconds"].is_number() && status["last_signal_at"].is_string());
    let gave_up = watch(dir.path(), &host.url, id, &["--timeout", "0.2"]).output();
    assert_eq!(gave_up.unwrap().status.code(), Some(2));
    // Zero é sem limite: segue até a tarefa terminar.
    let mut unlimited = watch(dir.path(), &host.url, id, &["--timeout", "0"])
        .stdout(Stdio::null())
        .spawn_guarded()
        .unwrap();
    sleep(Duration::from_millis(500));
    assert_eq!(unlimited.try_wait().unwrap(), None);

    host.release();
    lines.read_to_string(&mut shown).unwrap();
    assert_eq!(live.wait().unwrap().code(), Some(0), "{shown}");
    assert!(shown.contains("criou valor.txt"), "{shown}");
    assert!(shown.contains("terminou: COMPLETED"), "{shown}");
    assert_eq!(unlimited.wait().unwrap().code(), Some(0));
    println!("{shown}");
    host.finish();

    let output = watch(
        dir.path(),
        "http://127.0.0.1:9/v1",
        id,
        &["--all", "--json"],
    )
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let all = String::from_utf8(output.stdout).unwrap();
    let events: Vec<Value> = all
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(events.iter().any(|e| e["data"]["to"] == "PLANNING"));

    let log = orchestrator_runtime::background::log_path(dir.path(), id);
    let end = format!("tarefa {id} COMPLETED");
    wait_for("fim do log", || {
        fs::read_to_string(&log).unwrap().contains(&end)
    });
    let log = fs::read_to_string(log).unwrap();
    for line in log.lines() {
        let bytes = line.as_bytes();
        assert!(
            bytes.len() > 8 && bytes[2] == b':' && bytes[5] == b':',
            "{line}"
        );
    }
    let logs = query(dir.path(), "logs", id).to_string();
    for text in [&shown, &all, &log, &logs] {
        assert!(!text.contains("segredo"), "{text}");
        // A resposta do modelo fica só em `task result`.
        assert!(!text.contains("gravei"), "{text}");
    }
}

#[test]
fn foreground_run_waits_for_the_project_and_keeps_stdout_as_json() {
    let dir = project();
    let path = dir.path();
    let host = Server::holding((0..2).flat_map(|_| replies()).collect(), 0);
    let mut client = Client::open(command(path, &host.url));
    let front = client.ok("orchestrator_run", json!({"objective": "Grave o valor"}));
    let front = front["task_id"].as_str().unwrap();
    wait_for("planejador da tarefa da frente", || host.is_holding());
    let mut child = command(path, &host.url)
        .args(["run", "--json", "--prompt", "Grave o valor"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_guarded()
        .unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    assert_ne!(stderr.read_line(&mut line).unwrap(), 0);
    assert!(line.contains("posição 1") && line.contains(front), "{line}");
    let id = line
        .split_once(": Na fila:")
        .unwrap()
        .0
        .split_whitespace()
        .last()
        .unwrap();
    assert_eq!(query(path, "status", id)["status"], "QUEUED");
    assert!(child.try_wait().unwrap().is_none());
    let drain =
        std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()).unwrap());
    host.release();
    let output = child.wait_with_output().unwrap();
    drain.join().unwrap();
    assert!(output.status.success(), "{output:?}");
    let result = json_of(&output);
    assert_eq!(result["task"]["id"], id);
    assert_eq!(result["task"]["status"], "COMPLETED");
    host.finish();
}

#[cfg(unix)]
#[test]
fn ctrl_c_cancels_only_the_queued_foreground_run() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };

    let dir = project();
    let path = dir.path();
    let host = Server::holding(replies(), 0);
    let mut client = Client::open(command(path, &host.url));
    let front = client.ok("orchestrator_run", json!({"objective": "Grave o valor"}));
    let front = front["task_id"].as_str().unwrap();
    wait_for("planejador da tarefa da frente", || host.is_holding());
    let mut child = command(path, &host.url)
        .args(["run", "--json", "--prompt", "Outra tarefa"])
        .stderr(Stdio::piped())
        .spawn_guarded()
        .unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    assert_ne!(stderr.read_line(&mut line).unwrap(), 0);
    assert!(line.contains("posição 1") && line.contains(front), "{line}");
    let id = line
        .split_once(": Na fila:")
        .unwrap()
        .0
        .split_whitespace()
        .last()
        .unwrap();
    kill(Pid::from_raw(child.id() as i32), Signal::SIGINT).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(130));
    assert_eq!(query(path, "status", id)["status"], "CANCELLED");
    assert_eq!(query(path, "status", front)["terminal"], false);
    host.release();
    assert_delivered(path, front);
    host.finish();
}

#[test]
fn a_foreground_run_keeps_stdout_as_json_and_watch_stops_at_the_question() {
    let dir = project();
    let question = json!({
        "status": "needs_decision", "summary": "há duas formas", "remaining": [],
        "question": "Qual formato?", "options": ["txt", "json"],
    });
    let host = Server::start(vec![text("plano"), text(&question.to_string())]);
    let output = command(dir.path(), &host.url)
        .args(["run", "--json", "--prompt", "Grave o valor"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let summary = json_of(&output);
    let followed = String::from_utf8_lossy(&output.stderr);
    assert!(followed.contains("etapa EXECUTING"), "{followed}");
    assert!(followed.contains("esperando a resposta"), "{followed}");
    let id = summary["task"]["id"].as_str().unwrap();
    let output = watch(dir.path(), &host.url, id, &[]).output().unwrap();
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert!(query(dir.path(), "status", id)["current_step"].is_null());
    host.finish();
}

#[cfg(unix)]
#[test]
fn ctrl_c_ends_only_the_watch() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };

    let dir = project();
    let host = Server::holding(replies(), 0);
    let output = command(dir.path(), &host.url)
        .args(["run", "--background", "--json", "--prompt", "Grave o valor"])
        .output()
        .unwrap();
    let task = json_of(&output);
    let id = task["task_id"].as_str().unwrap();
    let mut live = watch(dir.path(), &host.url, id, &[])
        .stdout(Stdio::piped())
        .spawn_guarded()
        .unwrap();
    let mut line = String::new();
    let mut lines = BufReader::new(live.stdout.take().unwrap());
    lines.read_line(&mut line).unwrap();
    kill(Pid::from_raw(live.id() as i32), Signal::SIGINT).unwrap();
    assert_eq!(live.wait().unwrap().code(), Some(130));
    host.release();
    assert_delivered(dir.path(), id);
    host.finish();
}

#[test]
fn a_closed_error_output_does_not_stop_the_task() {
    let dir = project();
    let host = Server::start(replies());
    let mut child = command(dir.path(), &host.url)
        .args(["run", "--json", "--prompt", "Grave o valor"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_guarded()
        .unwrap();
    drop(child.stderr.take());
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(json_of(&output)["task"]["status"], "COMPLETED");
    host.finish();
}

/// Um evento antigo ilegível só atrapalha quem lê todos.
#[test]
fn background_start_reads_only_the_recent_events() {
    use orchestrator_runtime::{
        models::TaskRecord,
        repository::{Event, Repository, TransitionNote},
        workspace::database_path,
    };

    let dir = project();
    let host = Server::start(replies());
    let mut resume = command(dir.path(), &host.url);
    let database = database_path(dir.path());
    let mut task = TaskRecord::new("Grave o valor em valor.txt", &dir.path().to_string_lossy());
    let id = task.id.clone();
    let mut repo = Repository::open(&database).unwrap();
    repo.admit(&mut task, TransitionNote::new("início"))
        .unwrap();
    for _ in 0..80 {
        let event = Event::new("agent_progress", json!({"tool": "read_file"}));
        repo.add_event(&id, &event).unwrap();
    }
    drop(repo);
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute(
            "UPDATE task_events SET data_json = '{' WHERE sequence = (SELECT min(sequence) \
             FROM task_events WHERE task_id = ?1 AND type = 'agent_progress')",
            [&id],
        )
        .unwrap();
    let runs = database.with_file_name("runs");
    fs::create_dir_all(&runs).unwrap();
    fs::write(runs.join(format!("{id}.lock")), []).unwrap();

    let output = resume
        .args(["resume", &id, "--background"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_delivered(dir.path(), &id);
    host.finish();
}

#[test]
fn an_unreadable_recent_event_does_not_stop_a_foreground_run() {
    use orchestrator_runtime::{
        models::TaskRecord,
        repository::{Event, Repository, TransitionNote},
        workspace::database_path,
    };

    let dir = project();
    let host = Server::start(replies());
    let mut resume = command(dir.path(), &host.url);
    let database = database_path(dir.path());
    let mut task = TaskRecord::new("Grave o valor em valor.txt", &dir.path().to_string_lossy());
    let id = task.id.clone();
    let mut repo = Repository::open(&database).unwrap();
    repo.admit(&mut task, TransitionNote::new("início"))
        .unwrap();
    let event = Event::new("agent_progress", json!({"tool": "read_file"}));
    repo.add_event(&id, &event).unwrap();
    drop(repo);
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute(
            "UPDATE task_events SET data_json = '{' WHERE task_id = ?1 AND type = 'agent_progress'",
            [&id],
        )
        .unwrap();
    let runs = database.with_file_name("runs");
    fs::create_dir_all(&runs).unwrap();
    fs::write(runs.join(format!("{id}.lock")), []).unwrap();

    let output = resume.args(["resume", &id, "--json"]).output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(json_of(&output)["task"]["status"], "COMPLETED");
    let followed = String::from_utf8_lossy(&output.stderr);
    assert!(followed.contains("etapa EXECUTING"), "{followed}");
    host.finish();
}

#[test]
fn watch_says_when_the_process_died() {
    let dir = project();
    let host = Server::holding(replies(), 0);
    let output = command(dir.path(), &host.url)
        .args(["run", "--background", "--json", "--prompt", "Grave o valor"])
        .output()
        .unwrap();
    let task = json_of(&output);
    let id = task["task_id"].as_str().unwrap();
    wait_for("planejador", || host.is_holding());
    kill_worker(dir.path(), id);
    wait_for("interrompida", || {
        query(dir.path(), "status", id)["interrupted"] == true
    });
    let before = query(dir.path(), "logs", id);
    let output = watch(dir.path(), &host.url, id, &[]).output().unwrap();
    let shown = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{shown}");
    assert!(shown.contains("morreu"), "{shown}");
    assert!(shown.contains(&format!("resume {id}")), "{shown}");
    assert_eq!(query(dir.path(), "logs", id), before);
    assert!(query(dir.path(), "status", id)["current_step"].is_null());
}

#[test]
fn an_interrupted_task_can_be_cancelled() {
    let dir = project();
    let host = Server::holding(replies(), 0);
    let mut client = Client::open(command(dir.path(), &host.url));
    let task = client.ok("orchestrator_run", json!({"objective": "Grave o valor"}));
    let id = task["task_id"].as_str().unwrap();
    wait_for("planejador", || host.is_holding());
    kill_worker(dir.path(), id);
    wait_for("interrompida", || {
        query(dir.path(), "status", id)["interrupted"] == true
    });
    let done = client.ok("orchestrator_cancel", json!({"task_id": id}));
    assert_eq!(done["status"], "CANCELLED");
    let runs = dir.path().join(".orchestrator/data/runs");
    assert_eq!(fs::read_dir(runs).unwrap().count(), 0);
}

#[test]
fn unreadable_checkpoint_warning_reaches_cli_and_mcp() {
    let warning =
        "Não foi possível identificar os arquivos alterados: o ponto de retomada está ilegível.";
    for via_mcp in [false, true] {
        let dir = project();
        let path = dir.path();
        let host = Server::holding(replies().into_iter().take(3).collect(), 2);
        let id = start_scoped_background(path, &host, "valor.txt", "Grave valor.txt");
        wait_for_with_timeout("executor escreveu", Duration::from_secs(90), || {
            host.is_holding() && path.join("valor.txt").is_file()
        });
        kill_worker(path, &id);
        wait_for("executor interrompido", || {
            query(path, "status", &id)["interrupted"] == true
        });
        fs::write(
            path.join(format!(".orchestrator/data/runs/{id}.json")),
            b"{",
        )
        .unwrap();
        let mut client = Client::open(command(path, &host.url));
        if via_mcp {
            assert_eq!(
                client.ok("orchestrator_cancel", json!({"task_id": id}))["status"],
                "CANCELLED"
            );
        } else {
            let output = command(path, &host.url)
                .args(["task", "cancel", &id])
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        }
        let result = query(path, "result", &id);
        assert_eq!(result["status"], "CANCELLED");
        assert_eq!(result["warnings"], json!([warning]));
        assert_eq!(
            client.ok("orchestrator_result", json!({"task_id": id}))["warnings"],
            json!([warning])
        );
        let output = command(path, &host.url)
            .args(["task", "result", &id, "--text"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains(warning));
        host.release();
        let input = host.finish()[2]["input"].to_string();
        assert!(
            input.contains("function_call_output") && input.contains("valor.txt"),
            "{input}"
        );
    }
}

#[test]
fn cancelling_a_crashed_executor_reports_files_written_before_the_crash() {
    let dir = project();
    let path = dir.path();
    git(path, &["init", "-q"]);
    let host = Server::holding(replies().into_iter().take(3).collect(), 2);
    let id = start_scoped_background(path, &host, "valor.txt", "Grave valor.txt");
    wait_for("executor escreveu antes da queda", || {
        host.is_holding() && path.join("valor.txt").is_file()
    });
    kill_worker(path, &id);
    wait_for("executor interrompido", || {
        query(path, "status", &id)["interrupted"] == true
    });
    let mut client = Client::open(command(path, &host.url));
    assert_eq!(
        client.ok("orchestrator_cancel", json!({"task_id": id}))["status"],
        "CANCELLED"
    );
    let result = query(path, "result", &id);
    assert_eq!(result["changed_files"], json!(["valor.txt"]), "{result}");
    host.release();
    let requests = host.finish();
    let input = requests[2]["input"].to_string();
    assert!(
        input.contains("function_call_output") && input.contains("valor.txt"),
        "{input}"
    );
}

#[test]
fn mcp_cancel_hands_off_unmanaged_queue_before_replying() {
    use orchestrator_runtime::{repository::Repository, workspace::database_path};

    let dir = project();
    let path = dir.path();
    let question = json!({
        "status": "needs_decision", "summary": "Escolha o formato", "remaining": [],
        "question": "Qual formato?", "options": ["txt", "json"],
    });
    let host = Server::holding(
        [text("1. Confirmar o formato"), text(&question.to_string())]
            .into_iter()
            .chain(replies())
            .collect(),
        2,
    );
    let mut client = Client::open(command(path, &host.url));
    let front = client.ok(
        "orchestrator_run",
        json!({"objective": "Confirme o formato da saída"}),
    );
    let front = front["task_id"].as_str().unwrap();
    let lock = path.join(format!(".orchestrator/data/runs/{front}.lock"));
    wait_for("a tarefa deve esperar resposta sem executor", || {
        query(path, "status", front)["status"] == "WAITING_FOR_USER" && !lock.exists()
    });
    let objective = "Grave o valor em valor.txt depois do cancelamento";
    let next = client.ok("orchestrator_run", json!({"objective": objective}));
    assert_eq!(next["status"], "QUEUED");
    let next = next["task_id"].as_str().unwrap();
    let repo = Repository::open_read_only(&database_path(path))
        .unwrap()
        .unwrap();
    assert_eq!(
        client.ok("orchestrator_cancel", json!({"task_id": front}))["status"],
        "CANCELLED"
    );
    drop(client.server.stdin.take());
    let row = repo.require(next).unwrap();
    assert!(
        row.status.as_str() != "QUEUED"
            || row
                .analysis
                .as_ref()
                .is_some_and(|analysis| analysis["queue_launch_at"].is_i64()),
        "o MCP respondeu antes de reservar a próxima tarefa"
    );
    wait_for("o repasse chegou ao modelo sem consultar o MCP", || {
        host.is_holding()
    });
    host.release();
    assert_delivered(path, next);
    let requests = host.finish();
    assert!(requests[2]["input"].to_string().contains(objective));
}

#[test]
fn cli_cancel_of_interrupted_task_starts_next_without_mcp_polling() {
    let dir = project();
    let path = dir.path();
    let host = Server::holding(
        std::iter::once(text("resposta perdida"))
            .chain(replies())
            .collect(),
        0,
    );
    let mut client = Client::open(command(path, &host.url));
    let front = client.ok("orchestrator_run", json!({"objective": "Grave o valor"}));
    let front = front["task_id"].as_str().unwrap();
    wait_for("planejador", || host.is_holding());
    kill_worker(path, front);
    wait_for("interrompida", || {
        query(path, "status", front)["interrupted"] == true
    });
    let next = client.ok("orchestrator_run", json!({"objective": "Grave o valor"}));
    assert_eq!(next["status"], "QUEUED");
    let output = command(path, &host.url)
        .args(["cancel", front])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(query(path, "status", front)["status"], "CANCELLED");
    host.release();
    assert_delivered(path, next["task_id"].as_str().unwrap());
    host.finish();
}

#[test]
fn rust_cli_accepts_task_resume_and_task_cancel() {
    let dir = project();
    let path = dir.path();
    let question = json!({
        "status": "needs_decision", "summary": "Escolha o formato", "remaining": [],
        "question": "Qual formato?", "options": ["txt", "json"],
    });
    let host = Server::start(
        [text("1. Confirmar o formato"), text(&question.to_string())]
            .into_iter()
            .chain(replies())
            .collect(),
    );
    let output = command(path, &host.url)
        .args(["run", "--prompt", "Grave o valor em valor.txt"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    let id = text
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap();
    assert!(
        text.contains(&format!("task resume {id} --message")),
        "{text}"
    );
    let output = command(path, &host.url)
        .args(["task", "resume", id, "--message", "txt"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_delivered(path, id);
    let output = command(path, &host.url)
        .args(["task", "cancel", id])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("COMPLETED"));
    let requests = host.finish();
    assert!(requests[2]["input"].to_string().contains("txt"));
}

#[test]
fn cli_cancel_without_host_warns_only_when_work_is_pending() {
    let dir = project();
    let path = dir.path();
    let host = Server::holding(replies(), 0);
    let mut client = Client::open(command(path, &host.url));
    let front = client.ok("orchestrator_run", json!({"objective": "Grave o valor"}));
    let front = front["task_id"].as_str().unwrap();
    wait_for("planejador", || host.is_holding());
    kill_worker(path, front);
    wait_for("interrompida", || {
        query(path, "status", front)["interrupted"] == true
    });
    let next = client.ok("orchestrator_run", json!({"objective": "Grave o valor"}));
    let next = next["task_id"].as_str().unwrap();
    let cancel = |id| {
        let output = command(path, &host.url)
            .env("ORCHESTRATOR_AI_HOST_CONFIG", path.join("missing.env"))
            .args(["cancel", id])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(query(path, "status", id)["status"], "CANCELLED");
        String::from_utf8(output.stderr).unwrap()
    };
    let warning = cancel(front);
    assert!(
        warning.contains(next)
            && warning.contains("não foi iniciada")
            && warning.contains("orchestrator_status"),
        "{warning}"
    );
    assert_eq!(query(path, "status", next)["status"], "QUEUED");
    assert!(cancel(next).is_empty());
}

#[test]
fn status_without_host_does_not_warn_when_queue_head_has_an_owner() {
    use orchestrator_runtime::{
        checkpoint::Owner, models::TaskRecord, repository::Repository, state::TaskState,
        workspace::database_path,
    };

    let dir = project();
    let path = dunce::canonicalize(dir.path()).unwrap();
    let database = database_path(&path);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&database).unwrap();
    let mut task = TaskRecord::new("Cabeça da fila", &path.to_string_lossy());
    task.status = TaskState::Queued;
    repo.create(&task).unwrap();
    let owner = Owner::claim(&path, &task.id).unwrap();
    let mut server = command(&path, "");
    server
        .env("ORCHESTRATOR_AI_HOST_CONFIG", path.join("missing.env"))
        .stderr(Stdio::piped());
    let mut client = Client::open(server);
    let status = client.ok("orchestrator_status", json!({"task_id": task.id}));
    assert_eq!(status["status"], "QUEUED");
    let output = client.server.wait_with_output().unwrap();
    drop(owner);
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("não foi iniciada"), "{stderr}");
}

#[test]
fn cancelling_a_queued_task_without_host_is_silent_while_the_project_is_busy() {
    let dir = project();
    let path = dir.path();
    let host = Server::holding(replies(), 0);
    let mut client = Client::open(command(path, &host.url));
    let front = client.ok("orchestrator_run", json!({"objective": "Grave o valor"}));
    let front = front["task_id"].as_str().unwrap();
    wait_for("planejador da tarefa da frente", || host.is_holding());
    let first = client.ok("orchestrator_run", json!({"objective": "Primeira na fila"}));
    let second = client.ok("orchestrator_run", json!({"objective": "Segunda na fila"}));
    let first = first["task_id"].as_str().unwrap();
    let second = second["task_id"].as_str().unwrap();
    assert_eq!(query(path, "status", first)["status"], "QUEUED");
    assert_eq!(query(path, "status", second)["status"], "QUEUED");
    let cancel = |id: &str| {
        let output = command(path, &host.url)
            .env("ORCHESTRATOR_AI_HOST_CONFIG", path.join("missing.env"))
            .args(["cancel", id])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(query(path, "status", id)["status"], "CANCELLED");
        output.stderr
    };
    let warning = cancel(second);
    assert_eq!(query(path, "status", first)["status"], "QUEUED");
    assert_eq!(query(path, "status", front)["terminal"], false);
    cancel(first);
    host.release();
    assert_delivered(path, front);
    host.finish();
    assert!(warning.is_empty(), "{}", String::from_utf8_lossy(&warning));
}

#[test]
fn a_foreground_run_that_loses_its_turn_goes_back_to_the_queue() {
    use orchestrator_runtime::{
        models::TaskRecord, repository::Repository, state::TaskState, workspace::database_path,
    };

    let dir = project();
    let path = dir.path();
    let database = database_path(path);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&database).unwrap();
    let mut older = TaskRecord::new("Grave o valor: tarefa anterior", &path.to_string_lossy());
    older.status = TaskState::Completed;
    older.constraints.maximum_duration_seconds = 180;
    repo.create(&older).unwrap();
    // A tarefa anterior só se torna adotável depois de a nova passar pelo registro.
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute_batch(&format!(
            "CREATE TRIGGER orphan_after_registration AFTER INSERT ON tasks
             BEGIN
                 UPDATE tasks SET status = 'RECEIVED', created_at = datetime('now', '-2 minutes')
                 WHERE id = '{}';
             END;",
            older.id
        ))
        .unwrap();

    let host = Server::start((0..2).flat_map(|_| replies()).collect());
    let mut child = command(path, &host.url)
        .args(["run", "--prompt", "Grave o valor: tarefa em primeiro plano"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn_guarded()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "o run não cedeu a vez à tarefa anterior"
        );
        sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "{status}");
    assert_delivered(path, &older.id);
    let bodies = host.finish();
    assert_eq!(bodies.len(), 8);
    assert!(bodies[0]["input"].to_string().contains("tarefa anterior"));
    assert!(
        bodies[4]["input"]
            .to_string()
            .contains("tarefa em primeiro plano")
    );
}

#[test]
fn a_killed_foreground_waiter_is_delivered_in_the_background() {
    use orchestrator_runtime::{repository::Repository, workspace::database_path};

    let dir = project();
    let path = dir.path();
    let host = Server::holding((0..2).flat_map(|_| replies()).collect(), 0);
    let mut client = Client::open(command(path, &host.url));
    let front = client.ok("orchestrator_run", json!({"objective": "Grave o valor"}));
    let front = front["task_id"].as_str().unwrap();
    wait_for("planejador da frente", || host.is_holding());
    let mut child = command(path, &host.url)
        .args(["run", "--prompt", "Grave o valor em espera"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn_guarded()
        .unwrap();
    let repo = Repository::open(&database_path(path)).unwrap();
    let queued = || repo.list_queued(&path.to_string_lossy()).unwrap();
    wait_for("run na fila", || queued().len() == 1);
    let id = queued().remove(0).id;
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    host.release();
    assert_delivered(path, front);
    assert_delivered(path, &id);
    assert!(
        host.finish()[4]["input"]
            .to_string()
            .contains("Grave o valor em espera")
    );
}

#[cfg(unix)]
#[test]
fn ctrl_c_reports_files_written_by_the_foreground_executor() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };

    let dir = project();
    let path = dir.path();
    git(path, &["init", "-q"]);
    let host = Server::holding(replies().into_iter().take(3).collect(), 2);
    let mut child = command(path, &host.url)
        .args(["run", "--prompt", "Grave valor.txt em primeiro plano"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn_guarded()
        .unwrap();
    wait_for("executor escreveu antes do Ctrl+C", || {
        host.is_holding() && path.join("valor.txt").is_file()
    });
    let tasks = command(path, &host.url)
        .args(["task", "list", "--json"])
        .output()
        .unwrap();
    assert!(tasks.status.success(), "{tasks:?}");
    let tasks = json_of(&tasks);
    let id = tasks[0]["id"].as_str().unwrap();
    kill(Pid::from_raw(child.id() as i32), Signal::SIGINT).unwrap();
    let child_ref = std::cell::RefCell::new(&mut child);
    wait_for("saída do run após SIGINT", || {
        child_ref.borrow_mut().try_wait().unwrap().is_some()
    });
    assert_eq!(child.wait().unwrap().code(), Some(130));
    let result = query(path, "result", id);
    assert_eq!(result["status"], "CANCELLED", "{result}");
    assert_eq!(result["changed_files"], json!(["valor.txt"]), "{result}");
    host.release();
    let requests = host.finish();
    let input = requests[2]["input"].to_string();
    assert!(
        input.contains("function_call_output") && input.contains("valor.txt"),
        "{input}"
    );
}

#[cfg(unix)]
#[test]
fn ctrl_c_with_unreadable_checkpoint_preserves_warning_and_cleans_runs() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };

    let dir = project();
    let path = dir.path();
    let host = Server::holding(replies().into_iter().take(3).collect(), 2);
    let mut child = command(path, &host.url)
        .args(["run", "--prompt", "Grave valor.txt em primeiro plano"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn_guarded()
        .unwrap();
    wait_for_with_timeout(
        "executor escreveu antes do Ctrl+C",
        Duration::from_secs(90),
        || host.is_holding() && path.join("valor.txt").is_file(),
    );
    let output = command(path, &host.url)
        .args(["task", "list", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let tasks = json_of(&output);
    let id = tasks[0]["id"].as_str().unwrap();
    let runs = path.join(".orchestrator/data/runs");
    fs::write(runs.join(format!("{id}.json")), b"{").unwrap();
    kill(Pid::from_raw(child.id() as i32), Signal::SIGINT).unwrap();
    wait_for_with_timeout("saída após SIGINT", Duration::from_secs(90), || {
        child.try_wait().unwrap().is_some()
    });
    assert_eq!(child.wait().unwrap().code(), Some(130));
    assert_eq!(fs::read_dir(runs).unwrap().count(), 0);
    let result = query(path, "result", id);
    assert_eq!(result["status"], "CANCELLED");
    assert!(
        result["warnings"].as_array().unwrap().contains(&json!(
            "Não foi possível identificar os arquivos alterados: o ponto de retomada está ilegível."
        )),
        "{result}"
    );
    host.release();
    let input = host.finish()[2]["input"].to_string();
    assert!(
        input.contains("function_call_output") && input.contains("valor.txt"),
        "{input}"
    );
}

#[cfg(unix)]
#[test]
fn ctrl_c_during_iteration_suite_does_not_finish_it_or_advance_the_flow() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    use std::os::unix::fs::PermissionsExt;

    let dir = project();
    let path = dir.path();
    scoped_parallel_project(path);
    fs::write(
        path.join("package.json"),
        r#"{"scripts":{"test":"node suite.cjs"}}"#,
    )
    .unwrap();
    fs::write(
        path.join("suite.cjs"),
        r#"
const fs = require('node:fs');
if (fs.existsSync('valor.txt')) {
    fs.writeFileSync('.orchestrator/data/iteration-suite-started', '');
    setInterval(() => {}, 1000);
}
"#,
    )
    .unwrap();
    let shim_dir = tempfile::tempdir().unwrap();
    let search_path = std::env::var_os("PATH").unwrap();
    let real_git = std::env::split_paths(&search_path)
        .map(|p| p.join("git"))
        .find(|p| p.is_file())
        .unwrap();
    let shim = shim_dir.path().join("git");
    fs::write(&shim, "#!/bin/sh\nif [ -f \"$TEST_DELAY_GIT\" ]; then sleep 2; fi\nexec \"$TEST_REAL_GIT\" \"$@\"\n").unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o700)).unwrap();
    let delayed_path = std::env::join_paths(
        std::iter::once(shim_dir.path().to_owned()).chain(std::env::split_paths(&search_path)),
    )
    .unwrap();
    let marker = path.join(".orchestrator/data/delay-git");
    let host = Server::start(replies().into_iter().take(3).collect());
    let mut child = command(path, &host.url)
        .args([
            "run",
            "--timeout",
            "180",
            "--prompt",
            "Grave valor.txt em primeiro plano",
        ])
        .env("PATH", delayed_path)
        .env("TEST_REAL_GIT", real_git)
        .env("TEST_DELAY_GIT", &marker)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn_guarded()
        .unwrap();
    wait_for_with_timeout("suíte da volta iniciou", Duration::from_secs(90), || {
        path.join(".orchestrator/data/iteration-suite-started")
            .is_file()
    });
    let output = command(path, &host.url)
        .args(["task", "list", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let tasks = json_of(&output);
    let id = tasks[0]["id"].as_str().unwrap();
    assert_eq!(query(path, "status", id)["status"], "TESTING");
    fs::write(marker, b"").unwrap();
    let before = query(path, "logs", id);
    let count = before.as_array().unwrap().len();
    kill(Pid::from_raw(child.id() as i32), Signal::SIGINT).unwrap();
    wait_for_with_timeout(
        "saída após SIGINT na suíte",
        Duration::from_secs(90),
        || child.try_wait().unwrap().is_some(),
    );
    assert_eq!(child.wait().unwrap().code(), Some(130));
    assert_eq!(query(path, "result", id)["status"], "CANCELLED");
    let logs = query(path, "logs", id);
    let after = &logs.as_array().unwrap()[count..];
    assert!(
        !after.iter().any(|event| event["type"] == "test_completed"),
        "{after:?}"
    );
    let states = after
        .iter()
        .filter(|event| event["type"] == "state_changed")
        .map(|event| &event["data"]["to"])
        .collect::<Vec<_>>();
    assert_eq!(states, vec![&json!("CANCELLED")], "{after:?}");
    let requests = host.finish();
    assert_eq!(requests.len(), 3);
    let input = requests[2]["input"].to_string();
    assert!(
        input.contains("function_call_output") && input.contains("valor.txt"),
        "{input}"
    );
}

#[cfg(unix)]
#[test]
fn ctrl_c_advances_the_queue_after_releasing_the_foreground_owner() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };

    let dir = project();
    let path = dir.path();
    let host = Server::holding(
        std::iter::once(text("plano bloqueado"))
            .chain(replies())
            .collect(),
        0,
    );
    let mut child = command(path, &host.url)
        .args(["run", "--prompt", "Planeje a tarefa da frente"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn_guarded()
        .unwrap();
    wait_for("planejador da frente", || host.is_holding());
    let mut client = Client::open(command(path, &host.url));
    let next = client.ok(
        "orchestrator_run",
        json!({"objective": "Grave o valor seguinte"}),
    );
    let id = next["task_id"].as_str().unwrap();
    assert_eq!(query(path, "status", id)["status"], "QUEUED");
    kill(Pid::from_raw(child.id() as i32), Signal::SIGINT).unwrap();
    let exited = std::cell::RefCell::new(&mut child);
    wait_for("saída do run após SIGINT", || {
        exited.borrow_mut().try_wait().unwrap().is_some()
    });
    assert_eq!(child.wait().unwrap().code(), Some(130));
    host.release();
    assert_delivered(path, id);
    assert!(
        host.finish()[1]["input"]
            .to_string()
            .contains("Grave o valor seguinte")
    );
}

#[test]
fn mcp_status_adopts_a_received_task_after_the_start_window() {
    use orchestrator_runtime::{
        models::TaskRecord, repository::Repository, workspace::database_path,
    };

    let dir = project();
    let path = dir.path();
    let host = Server::start(replies());
    let database = database_path(path);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&database).unwrap();
    let mut task = TaskRecord::new("Grave o valor", &path.to_string_lossy());
    task.constraints.maximum_duration_seconds = 180;
    repo.create(&task).unwrap();
    rusqlite::Connection::open(database)
        .unwrap()
        .execute(
            "UPDATE tasks SET created_at = datetime('now', '-2 minutes') WHERE id = ?1",
            [&task.id],
        )
        .unwrap();
    assert_eq!(query(path, "status", &task.id)["status"], "RECEIVED");
    let mut client = Client::open(command(path, &host.url));
    client.ok("orchestrator_status", json!({"task_id": task.id}));
    assert_delivered(path, &task.id);
    host.finish();
}

#[test]
fn watch_stops_after_repeated_queue_lookup_errors() {
    use orchestrator_runtime::{
        models::TaskRecord,
        repository::{Repository, WhenBusy},
        workspace::database_path,
    };

    let dir = project();
    let path = dir.path();
    let host = Server::start(vec![]);
    let database = database_path(path);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&database).unwrap();
    let project_name = path.to_string_lossy();
    repo.create(&TaskRecord::new("Frente", &project_name))
        .unwrap();
    let watched = TaskRecord::new("Acompanhar", &project_name);
    let corrupt = TaskRecord::new("Inválida", &project_name);
    for task in [&watched, &corrupt] {
        repo.register(task, WhenBusy::Queue).unwrap();
    }
    rusqlite::Connection::open(database)
        .unwrap()
        .execute(
            "UPDATE tasks SET languages_json = 'not json' WHERE id = ?1",
            [&corrupt.id],
        )
        .unwrap();
    let output = watch(path, &host.url, &watched.id, &["--timeout", "30"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Banco de dados"),
        "{output:?}"
    );
    host.finish();
}

#[test]
fn background_resume_reports_the_blocker_and_preserves_the_interruption() {
    use orchestrator_runtime::{
        checkpoint::Owner, models::TaskRecord, repository::Repository, state::TaskState,
        workspace::database_path,
    };

    let dir = project();
    let path = dir.path();
    let host = Server::start(vec![]);
    let database = database_path(path);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&database).unwrap();
    let name = path.to_string_lossy();
    let mut stopped = TaskRecord::new("Retomar", &name);
    stopped.status = TaskState::Planning;
    repo.create(&stopped).unwrap();
    let mut owner = Owner::claim(path, &stopped.id).unwrap();
    owner.park();
    drop(owner);
    let mut blocker = TaskRecord::new("Aguardando resposta", &name);
    blocker.status = TaskState::WaitingForUser;
    repo.create(&blocker).unwrap();

    let output = command(path, &host.url)
        .args(["resume", &stopped.id, "--background"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains(&blocker.id) && !error.contains("não deu sinal"),
        "{error}"
    );
    assert_eq!(query(path, "status", &stopped.id)["interrupted"], true);

    let mut client = Client::open(command(path, &host.url));
    let (error, failed) = client.call("orchestrator_resume", json!({"task_id": stopped.id}));
    assert!(
        failed && error.contains(&blocker.id) && !error.contains("não deu sinal"),
        "{error}"
    );
    assert_eq!(query(path, "status", &stopped.id)["interrupted"], true);
    assert!(host.finish().is_empty());
}

#[test]
fn watch_shows_guidance_choices_without_exposing_the_host_token() {
    use orchestrator_runtime::{repository::Repository, workspace::database_path};

    let dir = project();
    let path = dir.path();
    let host = Server::start(replies());
    let rules = path.join(".cursor/rules");
    fs::create_dir_all(&rules).unwrap();
    fs::write(
        rules.join("segredo-regra.md"),
        "---\nalwaysApply: true\ndescription: Convenção da equipe\n---\n",
    )
    .unwrap();
    let mut client = Client::open(command(path, &host.url));
    let task = client.ok("orchestrator_run", json!({"objective": "Grave o valor"}));
    let id = task["task_id"].as_str().unwrap();
    assert_delivered(path, id);
    let output = watch(path, &host.url, id, &["--all"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let watched = String::from_utf8_lossy(&output.stdout);
    assert!(
        watched.contains("Regras selecionadas: .cursor/rules/***-regra.md"),
        "{watched}"
    );
    assert!(!watched.contains("segredo-regra.md"));
    let repo = Repository::open(&database_path(path)).unwrap();
    let events = repo.list_events(id).unwrap();
    let event = events
        .iter()
        .find(|event| event.kind == "routing_decided" && event.data["selected_rules"].is_array())
        .unwrap();
    assert_eq!(
        event.data["selected_rules"],
        json!([".cursor/rules/***-regra.md"])
    );
    assert!(!event.data.to_string().contains("segredo"));
    assert_eq!(host.finish().len(), 4);
}

#[test]
fn resumed_worker_does_not_refuse_start_or_leave_a_lock_after_completion() {
    use orchestrator_runtime::{
        checkpoint::Owner, models::TaskRecord, repository::Repository, state::TaskState,
        workspace::database_path,
    };

    let dir = project();
    let path = dir.path();
    let database = database_path(path);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&database).unwrap();
    let mut task = TaskRecord::new("Grave o valor retomado", &path.to_string_lossy());
    task.status = TaskState::Planning;
    task.constraints.maximum_duration_seconds = 180;
    repo.create(&task).unwrap();
    let mut owner = Owner::claim(path, &task.id).unwrap();
    owner.park();
    drop(owner);
    let lock = database
        .with_file_name("runs")
        .join(format!("{}.lock", task.id));
    assert!(lock.is_file());
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER refuse_result BEFORE INSERT ON artifacts
             WHEN NEW.kind = 'task_result'
             BEGIN SELECT RAISE(ABORT, 'publicação recusada para o teste'); END;",
        )
        .unwrap();

    let host = Server::start(replies());
    let output = command(path, &host.url)
        .args(["work", &task.id, "--project"])
        .arg(path)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("publicação recusada"));
    assert_eq!(repo.require(&task.id).unwrap().status, TaskState::Completed);
    let bodies = host.finish();
    assert!(
        bodies[0]["input"]
            .to_string()
            .contains("Grave o valor retomado")
    );
    let refused = repo
        .list_events(&task.id)
        .unwrap()
        .iter()
        .any(|e| e.kind == "start_refused");
    assert_eq!((refused, lock.exists()), (false, false));
}

#[test]
fn resumed_worker_keeps_an_active_task_recoverable_after_admission_error() {
    use orchestrator_runtime::{
        checkpoint::Owner, models::TaskRecord, repository::Repository, state::TaskState,
        workspace::database_path,
    };

    let dir = project();
    let path = dir.path();
    let database = database_path(path);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&database).unwrap();
    let mut task = TaskRecord::new("Grave o valor retomado", &path.to_string_lossy());
    task.status = TaskState::Planning;
    task.constraints.maximum_duration_seconds = 180;
    repo.create(&task).unwrap();
    let mut owner = Owner::claim(path, &task.id).unwrap();
    owner.park();
    drop(owner);
    let sql = rusqlite::Connection::open(&database).unwrap();
    sql.execute_batch(
        "CREATE TRIGGER refuse_completion BEFORE UPDATE OF status ON tasks
         WHEN NEW.status IN ('COMPLETED', 'FAILED')
         BEGIN SELECT RAISE(ABORT, 'conclusão recusada para o teste'); END;",
    )
    .unwrap();
    let host = Server::start(replies());
    let failed = command(path, &host.url)
        .args(["work", &task.id, "--project"])
        .arg(path)
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    assert!(String::from_utf8_lossy(&failed.stderr).contains("conclusão recusada"));
    assert!(repo.require(&task.id).unwrap().status.is_active());
    assert_eq!(query(path, "status", &task.id)["interrupted"], true);
    assert!(
        !repo
            .list_events(&task.id)
            .unwrap()
            .iter()
            .any(|e| e.kind == "start_refused")
    );
    assert!(
        host.finish()[0]["input"]
            .to_string()
            .contains("Grave o valor retomado")
    );

    sql.execute_batch("DROP TRIGGER refuse_completion").unwrap();
    let mut script = replies();
    script.remove(0); // A retomada reaproveita o plano salvo e começa no executor.
    let host = Server::start(script);
    let output = command(path, &host.url)
        .args(["resume", &task.id])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(repo.require(&task.id).unwrap().status, TaskState::Completed);
    assert!(
        !database
            .with_file_name("runs")
            .join(format!("{}.lock", task.id))
            .exists()
    );
}

#[test]
fn late_fresh_worker_does_not_resume_a_task_waiting_for_an_answer() {
    use orchestrator_runtime::{
        models::TaskRecord, repository::Repository, state::TaskState, workspace::database_path,
    };

    let dir = project();
    let path = dir.path();
    let host = Server::start(vec![]);
    let database = database_path(path);
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let mut repo = Repository::open(&database).unwrap();
    let mut task = TaskRecord::new("Aguardando resposta", &path.to_string_lossy());
    task.status = TaskState::WaitingForUser;
    repo.create(&task).unwrap();
    let before = repo.list_events(&task.id).unwrap().len();
    let output = command(path, &host.url)
        .args(["work", &task.id, "--fresh", "--project"])
        .arg(path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        repo.require(&task.id).unwrap().status,
        TaskState::WaitingForUser
    );
    assert_eq!(repo.list_events(&task.id).unwrap().len(), before);
    assert!(host.finish().is_empty());
}

#[test]
fn guards_clean_up_the_watch_and_detached_worker_on_unwind() {
    use orchestrator_runtime::workspace::database_path;

    let host = Server::holding(replies(), 0);
    let dir = project();
    let path = dir.path().to_owned();
    let mut client = Client::open(command(&path, &host.url));
    let task = client.ok("orchestrator_run", json!({"objective": "Grave o valor"}));
    let id = task["task_id"].as_str().unwrap();
    wait_for("planejador", || host.is_holding());
    let lock = fs::File::open(
        database_path(&path)
            .with_file_name("runs")
            .join(format!("{id}.lock")),
    )
    .unwrap();
    assert!(matches!(
        lock.try_lock_shared(),
        Err(fs::TryLockError::WouldBlock)
    ));
    drop(client);
    let mut child = watch(&path, &host.url, id, &[])
        .stdout(Stdio::piped())
        .spawn_guarded()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    assert_ne!(lines.read_line(&mut line).unwrap(), 0);
    let unwind = std::panic::catch_unwind(move || {
        let _dir = dir;
        let _child = child;
        panic!("falha simulada");
    });
    assert!(unwind.is_err());
    wait_for("trava liberada", || lock.try_lock_shared().is_ok());
    let (send, eof) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(std::io::copy(&mut lines, &mut std::io::sink()));
    });
    assert!(eof.recv_timeout(Duration::from_secs(30)).unwrap().is_ok());
}
