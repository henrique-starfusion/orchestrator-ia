//! O executável como o Claude o usa: pelo MCP e em segundo plano, contra um ai-host de mentira.

mod common;

use common::{Reply, Server, calls, text};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdout, Command, Output, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};
use tempfile::TempDir;

fn project() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join(".orchestrator")).unwrap();
    dir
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
    server: Child,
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
        let mut server = command.spawn().unwrap();
        let output = BufReader::new(server.stdout.take().unwrap());
        Self { server, output }
    }

    fn send(&mut self, line: &str) -> Value {
        writeln!(self.server.stdin.as_mut().unwrap(), "{line}").unwrap();
        let mut reply = String::new();
        self.output.read_line(&mut reply).unwrap();
        serde_json::from_str(&reply).unwrap()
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

fn wait_for(what: &str, ready: impl Fn() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(started.elapsed() < Duration::from_secs(30), "{what}");
        sleep(Duration::from_millis(20));
    }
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
    let (text, failed) = client.call("orchestrator_run", json!({"objective": "Outra coisa"}));
    assert!(failed && text.contains(id), "{text}");
    client.kill_tree();
    host.release();
    assert_delivered(dir.path(), id);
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
fn a_task_can_be_cancelled_over_mcp() {
    let dir = project();
    let host = Server::holding(replies(), 0);
    let mut client = Client::open(command(dir.path(), &host.url));
    let task = client.ok("orchestrator_run", json!({"objective": "Grave o valor"}));
    let id = task["task_id"].as_str().unwrap();
    client.ok(
        "orchestrator_cancel",
        json!({"task_id": id, "reason": "mudei de ideia"}),
    );
    let status = wait_for_the_end(dir.path(), id);
    assert_eq!(status["status"], "CANCELLED");
    assert_eq!(status["error"], "mudei de ideia");
}

#[test]
fn speaks_the_protocol() {
    let dir = project();
    let catalog = json!({"data": [{"id": "claude/default"}, {"id": "codex/default"}]});
    let host = Server::start(vec![(200, catalog)]);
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
    let unknown = client.ask("tools/call", json!({"name": "nada"}));
    assert_eq!(unknown["error"]["code"], -32602);

    let health = client.ok("orchestrator_health", json!({}));
    assert_eq!(health["status"], "healthy", "{health}");
    assert_eq!(
        health["ai_host"]["models"],
        json!(["claude/default", "codex/default"])
    );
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
    kill_worker(dir.path(), id);
    host.release();
    wait_for("interrompida", || {
        query(dir.path(), "status", id)["interrupted"] == true
    });

    let database = orchestrator_runtime::workspace::database_path(dir.path());
    let runs = database.with_file_name("runs");
    let refuse = |client: &mut Client| {
        let (text, failed) = client.call("orchestrator_run", json!({"objective": "Outra tarefa"}));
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
    assert_eq!(fs::read_dir(runs).unwrap().count(), 0);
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
        .spawn()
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

    client.ok("orchestrator_resume", asked);
    assert_delivered(dir.path(), &id);
    let status = query(dir.path(), "status", &id);
    assert!(status["error"].is_null(), "{status}");
    assert!(status.get("paused").is_none(), "{status}");
    host.finish();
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
