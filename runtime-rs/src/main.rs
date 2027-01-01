use clap::{Parser, Subcommand};
use orchestrator_runtime::{
    Error, Result, agent,
    ai_host::AiHost,
    background, checkpoint,
    flow::{Flow, Models, Summary},
    mcp,
    models::TaskRecord,
    policies::Policies,
    process,
    repository::{Registration, Repository, TransitionNote, WhenBusy},
    request::{self, NewTask},
    state::TaskState,
    text, view, watch, workspace,
};
use serde::Serialize;
use std::{
    io::{self, Write},
    path::Path,
    process::ExitCode,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Runtime do Orquestrador em Rust.
#[derive(Parser)]
#[command(name = "orchestrator-runtime-rs", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Planeja, desenvolve, testa, valida e corrige até aprovar ou esgotar os limites.
    Run {
        #[arg(long, allow_hyphen_values = true)]
        prompt: String,
        /// Caminho relativo que a tarefa pode alterar; pode ser repetido.
        #[arg(long)]
        scope: Vec<String>,
        #[command(flatten)]
        options: RunOptions,
        /// Voltas do ciclo. O padrão vem de policies.json.
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        max_iterations: Option<i64>,
        /// Prazo total em segundos. O padrão vem de policies.json.
        #[arg(long, value_parser = clap::value_parser!(i64).range(60..))]
        timeout: Option<i64>,
        /// Recusa a tarefa em vez de colocá-la na fila de um projeto ocupado.
        #[arg(long)]
        no_queue: bool,
    },
    /// Continua uma tarefa que espera uma resposta, que parou porque o ai-host não respondeu
    /// ou cujo processo foi encerrado no meio.
    Resume {
        task_id: String,
        /// A resposta, se a tarefa está em WAITING_FOR_USER.
        #[arg(long, allow_hyphen_values = true)]
        message: Option<String>,
        #[command(flatten)]
        options: RunOptions,
    },
    /// Cancela uma tarefa. Se outro processo a executa, ele para no passo seguinte.
    Cancel {
        task_id: String,
        #[arg(long)]
        project: Option<String>,
    },
    /// Consulta, retoma ou cancela tarefas.
    #[command(subcommand)]
    Task(TaskCommand),
    /// Confere o projeto e o acesso ao ai-host, sem usar um modelo.
    Health {
        #[arg(long)]
        project: Option<String>,
    },
    /// Servidor MCP por stdio, para o Claude e outros clientes.
    Mcp {
        /// Projeto padrão e limite do servidor. Sem ele, vale o diretório atual.
        #[arg(long)]
        project: Option<String>,
    },
    /// Lista os modelos disponíveis e os padrões por papel.
    Agents,
    /// Informa a versão e o fingerprint usado no handshake MCP.
    Identity,
    /// Engine Server HTTP local: cria, consulta e cancela tarefas, e transmite eventos.
    Server {
        #[arg(long)]
        workspace: Vec<String>,
        #[arg(long, default_value_t = 8766)]
        port: u16,
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        pipe: Option<String>,
    },
    /// Abre `work` em um processo solto e sai.
    #[command(hide = true)]
    Launch {
        task_id: String,
        #[arg(long)]
        project: String,
        #[arg(long)]
        fresh: bool,
    },
    /// Executa uma tarefa já gravada no banco.
    #[command(hide = true)]
    Work {
        task_id: String,
        #[arg(long)]
        project: String,
        #[arg(long)]
        fresh: bool,
    },
    /// Agente que usa o ai-host e executa as ferramentas nesta máquina.
    #[command(subcommand)]
    Agent(AgentCommand),
}

#[derive(clap::Args)]
struct RunOptions {
    /// Modelo de quem planeja. O padrão é `claude`.
    #[arg(long)]
    planner: Option<String>,
    /// Modelo de quem desenvolve e corrige. O padrão é `codex`.
    #[arg(long)]
    executor: Option<String>,
    /// Modelo de quem valida, de um provedor diferente do executor. O padrão é `claude`.
    #[arg(long)]
    validator: Option<String>,
    #[arg(long)]
    project: Option<String>,
    #[arg(long)]
    json: bool,
    /// Roda em um processo próprio, que segue mesmo se este terminal fechar, e volta logo.
    #[arg(long)]
    background: bool,
}

#[derive(Subcommand)]
enum TaskCommand {
    /// Continua uma tarefa parada ou que espera uma resposta.
    Resume {
        task_id: String,
        #[arg(long, allow_hyphen_values = true)]
        message: Option<String>,
        #[command(flatten)]
        options: RunOptions,
    },
    /// Cancela uma tarefa.
    Cancel {
        task_id: String,
        #[arg(long)]
        project: Option<String>,
    },
    List {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    /// Estado, agente ativo, cadeia de subtarefas e últimos passos.
    Status {
        task_id: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long, conflicts_with = "text")]
        json: bool,
        #[arg(long)]
        text: bool,
    },
    /// O que a tarefa entregou (JSON por padrão).
    Result {
        task_id: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long, conflicts_with = "text")]
        json: bool,
        #[arg(long)]
        text: bool,
    },
    /// Acompanha ao vivo até a tarefa terminar ou parar. Ctrl+C encerra só o acompanhamento.
    Watch {
        task_id: String,
        #[arg(long)]
        project: Option<String>,
        /// Desde o início da tarefa. O padrão é desde o começo da etapa atual.
        #[arg(long)]
        all: bool,
        /// Inclui todos os sinais de vida.
        #[arg(long)]
        verbose: bool,
        /// Uma linha JSON por evento. Os avisos vão para a saída de erro.
        #[arg(long)]
        json: bool,
        /// Segundos entre as leituras.
        #[arg(long, default_value = "1", value_parser = seconds)]
        interval: Duration,
        /// Desiste de acompanhar depois destes segundos, sem cancelar a tarefa. 0 é sem limite.
        #[arg(long, value_parser = seconds)]
        timeout: Option<Duration>,
    },
    Logs {
        task_id: String,
        #[arg(long)]
        project: Option<String>,
    },
    Artifacts {
        task_id: String,
        #[arg(long)]
        project: Option<String>,
    },
}

#[derive(Subcommand)]
enum AgentCommand {
    /// Roda um papel até o modelo concluir. Executor e corretor editam arquivos e rodam comandos.
    Run {
        #[arg(long, value_enum, default_value = "executor")]
        role: agent::Role,
        /// Modelo do catálogo do ai-host, como `claude/default`.
        #[arg(long)]
        model: String,
        #[arg(long, allow_hyphen_values = true)]
        prompt: String,
        #[arg(long)]
        project: Option<String>,
        /// Prazo total em segundos. O padrão depende do papel.
        #[arg(long)]
        timeout: Option<u64>,
        #[arg(long, default_value_t = 80)]
        max_rounds: usize,
        #[arg(long)]
        json: bool,
    },
}

fn seconds(text: &str) -> std::result::Result<Duration, String> {
    let value: f64 = text.parse().map_err(|_| "não é um número".to_owned())?;
    Duration::try_from_secs_f64(value).map_err(|e| e.to_string())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        // `task list | head`: quem lia foi embora, não é erro.
        Err(orchestrator_runtime::Error::Io(e)) if e.kind() == io::ErrorKind::BrokenPipe => {
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("[ERRO] {error}");
            ExitCode::FAILURE
        }
    }
}

fn open(project: Option<&str>) -> Result<Option<Repository>> {
    let project = workspace::resolve_project(project)?;
    Repository::open_read_only(&workspace::database_path(&project))
}

fn print_json(value: &impl Serialize) -> Result<()> {
    writeln!(io::stdout(), "{}", serde_json::to_string_pretty(value)?)?;
    Ok(())
}

/// Só COMPLETED sai com 0; 3 indica que a tarefa espera uma resposta e 4, que ela parou
/// porque o ai-host não respondeu.
fn exit_code(summary: &Summary) -> ExitCode {
    match summary.task.status {
        TaskState::Completed => ExitCode::SUCCESS,
        TaskState::WaitingForUser => ExitCode::from(3),
        _ if summary.paused.is_some() => ExitCode::from(4),
        _ => ExitCode::FAILURE,
    }
}

/// Roda o fluxo de uma tarefa neste processo, até ela terminar ou fazer uma pergunta.
fn run_flow(
    host: &AiHost,
    repo: &mut Repository,
    project: &Path,
    task: TaskRecord,
    owner: &mut checkpoint::Owner,
) -> Result<Summary> {
    let database = workspace::database_path(project);
    let policies = Policies::load(project)?;
    let id = task.id.clone();
    let since = watch::position(repo, &id);
    show(io::stderr(), &format!("tarefa {id}"), Some(host));
    // Quem mostra os passos é o leitor dos eventos, o mesmo de `task watch`.
    watch::mirror(&database, &id, since, host, || {
        Flow {
            repo: Repository::open(&database)?,
            database: &database,
            host,
            project,
            policies,
            models: Models::of(&task.constraints),
            report: &mut |_: &str| {},
        }
        .run_owned(task, owner)
    })
}

/// Uma linha com horário e sem segredos. Se a saída fechou, a tarefa segue sem ela.
fn show(mut out: impl Write, text: &str, host: Option<&AiHost>) {
    let _ = writeln!(out, "{}", watch::stamp(text, host));
}

/// O fim da tarefa no log, sem o relato e as observações do modelo: eles ficam em `task result`.
fn log_summary(summary: &Summary, host: &AiHost) {
    let task = &summary.task;
    let line = |text: String| show(io::stdout(), &text, Some(host));
    line(format!("tarefa {} {}", task.id, task.status));
    if let Some(score) = task.last_score {
        line(format!("nota: {score:.2} em {} volta(s)", task.iteration));
    }
    for file in &summary.changed_files {
        line(format!("alterado: {file}"));
    }
    for test in &summary.tests {
        line(format!("teste: {} -> {}", test.command, test.status));
    }
    if let Some(message) = &summary.paused {
        line(message.clone());
    }
}

/// `prepare` devolve a tarefa e se ela é nova.
fn execute(
    options: RunOptions,
    when_busy: WhenBusy,
    prepare: impl FnOnce(&mut Repository, &Path, &RunOptions) -> Result<(TaskRecord, bool)>,
) -> Result<ExitCode> {
    let project = workspace::resolve_project(options.project.as_deref())?;
    // Antes de criar a tarefa: sem acesso ao ai-host ela só nasceria para falhar.
    let host = AiHost::from_env()?;
    let mut repo = request::open(&project)?;
    let (task, new) = prepare(&mut repo, &project, &options)?;
    if options.background {
        if new {
            let registered = repo.register(&task, when_busy);
            background::advance(&project, "");
            if let Registration::Queued(place) = registered? {
                if options.json {
                    print_json(&view::queued_status(&task, &place))?;
                } else {
                    writeln!(
                        io::stdout(),
                        "{} QUEUED — {}",
                        task.id,
                        view::queue_message(&place)
                    )?;
                }
                return Ok(ExitCode::SUCCESS);
            }
        }
        let (task, warning) = background::start(&repo, &project, &task)?;
        if let Some(warning) = warning {
            eprintln!("[AVISO] {warning}");
        }
        if options.json {
            print_json(&view::status(&repo, &project, &task.id)?)?;
        } else if let Some(place) = repo.queue_place(&task.id)? {
            writeln!(
                io::stdout(),
                "{} {} — {}",
                task.id,
                task.status,
                view::queue_message(&place)
            )?;
        } else {
            writeln!(io::stdout(), "{} {}", task.id, task.status)?;
        }
        // Uma tarefa que já falhou não começou.
        return Ok(match task.status {
            TaskState::Failed => ExitCode::FAILURE,
            _ => ExitCode::SUCCESS,
        });
    }
    let mut owner = checkpoint::Owner::claim(&project, &task.id)?;
    cancel_on_interrupt(&project, &task.id)?;
    let done = (|| {
        if new {
            let registered = repo.register(&task, when_busy);
            background::advance(&project, "");
            registered?;
        }
        let mut last_place = None;
        loop {
            let current = repo.require(&task.id)?;
            if current.status.is_terminal() {
                if options.json {
                    print_json(&view::status(&repo, &project, &task.id)?)?;
                } else {
                    writeln!(io::stdout(), "{} {}", current.id, current.status)?;
                }
                return Ok(None);
            }
            if current.status == TaskState::Queued
                || orchestrator_runtime::repository::resume_pending(&current)
            {
                let place = repo.queue_place(&task.id)?;
                if place != last_place {
                    if let Some(place) = &place {
                        show(
                            io::stderr(),
                            &format!("{}: {}", task.id, view::queue_message(place)),
                            Some(&host),
                        );
                    }
                    last_place = place;
                }
                if last_place.as_ref().is_some_and(|p| p.wait_reason.is_some()) {
                    background::advance(&project, "");
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                }
            }
            match run_flow(&host, &mut repo, &project, current.clone(), &mut owner) {
                Err(error)
                    if workspace_occupied(&error)
                        && (new
                            || current.status == TaskState::WaitingForUser
                                && current
                                    .analysis
                                    .as_ref()
                                    .is_some_and(|a| a["user_message"].is_string())) =>
                {
                    repo.defer_start(&task.id)?;
                    background::advance(&project, "");
                    std::thread::sleep(Duration::from_secs(1));
                }
                Err(Error::AlreadyTerminal { .. }) if new => continue,
                result => return result.map(Some),
            }
        }
    })();
    // O tratador ainda pode estar publicando o resultado e limpando o ponto.
    while INTERRUPTED.load(Ordering::SeqCst) {
        std::thread::park();
    }
    if done.is_err()
        && let Ok(Some(current)) = repo.get(&task.id)
    {
        owner.after_run_error(&project, &current);
    }
    drop(owner);
    let printed = (|| {
        let Some(summary) = done? else {
            return Ok(ExitCode::FAILURE);
        };
        if options.json {
            print_json(&view::run_result(&summary, &host)?)?;
        } else {
            print_summary(&summary)?;
        }
        Ok(exit_code(&summary))
    })();
    background::hand_over(&project);
    printed
}

fn workspace_occupied(error: &Error) -> bool {
    matches!(
        error,
        Error::WorkspaceBusy { .. }
            | Error::WorkspaceInterrupted { .. }
            | Error::WorkspaceStopped { .. }
            | Error::WorkspaceFinishing { .. }
    )
}

/// O lado que roda em segundo plano. Quem pediu só enxerga o banco, então um erro antes
/// de o fluxo começar precisa chegar lá.
fn work(id: &str, project: &str, fresh_only: bool) -> Result<ExitCode> {
    let project = workspace::resolve_project(Some(project))?;
    let mut repo = Repository::open(&workspace::database_path(&project))?;
    let mut owner = match checkpoint::Owner::claim(&project, id) {
        Ok(owner) => owner,
        Err(Error::TaskOwned(_)) => return Ok(ExitCode::SUCCESS),
        Err(error) => return Err(error),
    };
    // Aqui ninguém digita Ctrl+C: quem encerra é o sistema ou o fim da sessão, e isso não é
    // desistir da tarefa. Ela fica interrompida, para `resume`.
    on_interrupt(process::kill_running)?;
    let done = (|| {
        let task = repo.require(id)?;
        if task.status.is_terminal() {
            return Ok(ExitCode::SUCCESS);
        }
        let fresh = matches!(task.status, TaskState::Received | TaskState::Queued);
        let interrupted = task.status.is_active() && task.status != TaskState::WaitingForUser;
        if fresh_only && !fresh {
            if interrupted {
                owner.park();
            }
            return Ok(ExitCode::SUCCESS);
        }
        let answered = task.status == TaskState::WaitingForUser
            && task
                .analysis
                .as_ref()
                .is_some_and(|a| a["user_message"].is_string());
        let outcome = AiHost::from_env().and_then(|host| {
            let summary = run_flow(&host, &mut repo, &project, task, &mut owner)?;
            log_summary(&summary, &host);
            Ok(summary)
        });
        match outcome {
            Ok(summary) => Ok(exit_code(&summary)),
            Err(error) => {
                let mut task = repo.require(id)?;
                let refused = owner.after_run_error(&project, &task);
                if matches!(error, Error::AlreadyTerminal { .. }) {
                    return Ok(ExitCode::SUCCESS);
                }
                if (fresh || answered && refused) && workspace_occupied(&error) {
                    repo.defer_start(id)?;
                    return Ok(ExitCode::SUCCESS);
                }
                let host = AiHost::from_env().ok();
                let message = background::safe_start_error(&error, host.as_ref());
                show(io::stderr(), &format!("[ERRO] {message}"), host.as_ref());
                if !fresh && refused {
                    repo.add_event(
                        id,
                        &orchestrator_runtime::repository::Event::new(
                            "start_refused",
                            serde_json::json!({"error": message}),
                        ),
                    )?;
                }
                if fresh && matches!(task.status, TaskState::Received | TaskState::Queued) {
                    let note = TransitionNote {
                        error: Some(&message),
                        ..TransitionNote::new("não iniciou")
                    };
                    match repo.transition(&mut task, TaskState::Failed, note) {
                        Ok(()) | Err(Error::AlreadyTerminal { .. }) => (),
                        Err(error) => return Err(error),
                    }
                }
                Ok(ExitCode::FAILURE)
            }
        }
    })();
    drop(owner);
    background::hand_over(&project);
    done
}

/// Ctrl+C não pode deixar a tarefa ocupando o projeto nem um comando rodando sozinho.
fn cancel_on_interrupt(project: &Path, id: &str) -> Result<()> {
    let (project, id) = (project.to_owned(), id.to_owned());
    let database = workspace::database_path(&project);
    on_interrupt(move || {
        INTERRUPTED.store(true, Ordering::SeqCst);
        eprintln!("\ncancelando...");
        let cancelled = Repository::open(&database).and_then(|mut repo| {
            checkpoint::cancel_owned_run(
                &mut repo,
                &project,
                &id,
                "interrompida pelo usuário",
                process::kill_running,
            )
        });
        if !matches!(&cancelled, Ok(task) if task.status == TaskState::Cancelled) {
            process::kill_running();
        }
        match cancelled {
            Ok(_) | Err(Error::TaskNotFound(_)) => {
                let _owned = checkpoint::clean_owned_run_for_exit(&project, &id);
                background::hand_over(&project);
                std::process::exit(130);
            }
            Err(error) => {
                eprintln!("[ERRO] a tarefa {id} não foi marcada como cancelada: {error}");
            }
        }
    })
}

fn on_interrupt(act: impl Fn() + Send + 'static) -> Result<()> {
    ctrlc::set_handler(move || {
        act();
        std::process::exit(130);
    })
    .map_err(|e| Error::Usage(format!("não foi possível tratar Ctrl+C: {e}")))
}

fn print_scope(out: &mut impl Write, value: &serde_json::Value) -> io::Result<()> {
    let paths = value["scope"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let paths = if paths.is_empty() { "—" } else { &paths };
    let origin = value["scope_origin"].as_str().unwrap_or("unknown");
    writeln!(out, "escopo: {paths} ({origin})")
}

fn print_question(out: &mut impl Write, value: &serde_json::Value) -> io::Result<()> {
    if let Some(question) = value["question"].as_str() {
        writeln!(out, "pergunta: {question}")?;
        for option in value["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
        {
            writeln!(out, "- {option}")?;
        }
        for path in value["scope_paths"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
        {
            writeln!(out, "caminho solicitado: {path}")?;
        }
    }
    Ok(())
}

fn print_summary(summary: &Summary) -> Result<()> {
    let task = &summary.task;
    let mut out = io::stdout().lock();
    writeln!(out, "{} {}", task.id, task.status)?;
    let mut scope = serde_json::json!({});
    view::add_scope(&mut scope, task);
    print_scope(&mut out, &scope)?;
    if !summary.report.is_empty() {
        writeln!(out, "\n{}\n", summary.report)?;
    }
    if let Some(error) = &task.error {
        writeln!(out, "motivo: {error}")?;
    }
    if let Some(score) = task.last_score {
        writeln!(out, "nota: {score:.2} em {} volta(s)", task.iteration)?;
    }
    for file in &summary.changed_files {
        writeln!(out, "alterado: {file}")?;
    }
    for test in &summary.tests {
        writeln!(out, "teste: {} -> {}", test.command, test.status)?;
    }
    if let Some(verdict) = &summary.validation {
        for issue in verdict
            .blocking_issues
            .iter()
            .chain(&verdict.non_blocking_issues)
        {
            writeln!(out, "{}: {}", issue.id, issue.description)?;
        }
    }
    for warning in &summary.warnings {
        writeln!(out, "aviso: {warning}")?;
    }
    if task.status == TaskState::WaitingForUser {
        let mut question = serde_json::json!({});
        view::add_question(&mut question, task);
        print_question(&mut out, &question)?;
        writeln!(
            out,
            "responda com: task resume {} --message \"...\"",
            task.id
        )?;
    }
    if let Some(message) = &summary.paused {
        writeln!(out, "\n{message}")?;
    }
    Ok(())
}

fn run(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Command::Run {
            prompt,
            scope,
            options,
            max_iterations,
            timeout,
            no_queue,
        } => execute(
            options,
            if no_queue {
                WhenBusy::Refuse
            } else {
                WhenBusy::Queue
            },
            |_, project, options| {
                let request = NewTask {
                    prompt,
                    scope,
                    planner: options.planner.clone(),
                    executor: options.executor.clone(),
                    validator: options.validator.clone(),
                    maximum_iterations: max_iterations,
                    maximum_duration_seconds: timeout,
                };
                Ok((request.into_task(project, &Policies::load(project)?)?, true))
            },
        ),
        Command::Resume {
            task_id,
            message,
            options,
        }
        | Command::Task(TaskCommand::Resume {
            task_id,
            message,
            options,
        }) => execute(options, WhenBusy::Refuse, |repo, project, options| {
            let mut task = match message {
                Some(message) => request::answer(repo, &task_id, &message)?,
                None => checkpoint::interrupted(repo, project, &task_id)?,
            };
            // Continua com os modelos da tarefa, salvo troca explícita.
            let limits = &mut task.constraints;
            for (current, new) in [
                (&mut limits.planner, &options.planner),
                (&mut limits.executor, &options.executor),
                (&mut limits.validator, &options.validator),
            ] {
                if new.is_some() {
                    current.clone_from(new);
                }
            }
            Models::of(limits).check()?;
            repo.save(&mut task)?;
            Ok((task, false))
        }),
        Command::Agents => print_json(&mcp::agents()?).map(|()| ExitCode::SUCCESS),
        Command::Identity => {
            print_json(&orchestrator_runtime::runtime_identity()?).map(|()| ExitCode::SUCCESS)
        }
        Command::Health { project } => {
            let health = mcp::health(&workspace::resolve_project(project.as_deref())?);
            print_json(&health)?;
            Ok(if health["status"] == "healthy" {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Command::Mcp { project } => {
            mcp::serve(project.as_deref(), io::stdin().lock(), io::stdout())?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Server {
            workspace,
            port,
            pipe,
        } => {
            if pipe.is_some() {
                eprintln!("--pipe está reservado para transporte futuro; use --port");
                return Ok(ExitCode::from(2));
            }
            orchestrator_runtime::server::serve(&workspace, port)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Launch {
            task_id,
            project,
            fresh,
        } => {
            if !background::launch(
                &workspace::resolve_project(Some(&project))?,
                &task_id,
                fresh,
            )? {
                writeln!(io::stdout(), "{}", background::TIED)?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Work {
            task_id,
            project,
            fresh,
        } => work(&task_id, &project, fresh),
        Command::Cancel { task_id, project }
        | Command::Task(TaskCommand::Cancel { task_id, project }) => {
            let project = workspace::resolve_project(project.as_deref())?;
            let database = workspace::database_path(&project);
            if !database.is_file() {
                return Err(Error::TaskNotFound(task_id));
            }
            let task = {
                let mut repo = Repository::open(&database)?;
                checkpoint::cancel(&mut repo, &project, &task_id, "cancelada pelo usuário")?
            };
            writeln!(io::stdout(), "{} {}", task.id, task.status)?;
            background::hand_over(&project);
            Ok(ExitCode::SUCCESS)
        }
        Command::Task(command) => query(command),
        Command::Agent(command) => run_agent(command).map(|()| ExitCode::SUCCESS),
    }
}

fn query(command: TaskCommand) -> Result<ExitCode> {
    let missing = |id: &str| Error::TaskNotFound(id.to_owned());
    let shown = match command {
        TaskCommand::Resume { .. } | TaskCommand::Cancel { .. } => {
            unreachable!("operações de escrita são tratadas antes da consulta")
        }
        TaskCommand::Watch {
            task_id,
            project,
            all,
            verbose,
            json,
            interval,
            timeout,
        } => {
            let path = workspace::resolve_project(project.as_deref())?;
            let repo = open(project.as_deref())?.ok_or_else(|| missing(&task_id))?;
            on_interrupt(|| {})?;
            let options = watch::Options {
                all,
                verbose,
                json,
                interval: interval.max(Duration::from_millis(50)),
                timeout: timeout.filter(|limit| !limit.is_zero()),
            };
            let end = watch::follow(&repo, &path, &task_id, &options)?;
            return Ok(ExitCode::from(end.code()));
        }
        TaskCommand::List {
            project,
            json,
            limit,
        } => {
            let tasks = match open(project.as_deref())? {
                Some(repo) => repo.list_tasks(limit)?,
                None => vec![],
            };
            if json {
                return print_json(&tasks).map(|()| ExitCode::SUCCESS);
            }
            let mut out = io::stdout().lock();
            for t in tasks {
                writeln!(
                    out,
                    "{}\t{}\t{}",
                    t.id,
                    t.status,
                    text::task_preview(&t.prompt)
                )?;
            }
            Ok(())
        }
        TaskCommand::Status {
            task_id,
            project,
            json: _,
            text,
        } => {
            let path = workspace::resolve_project(project.as_deref())?;
            let repo = open(project.as_deref())?.ok_or_else(|| missing(&task_id))?;
            let status = view::status(&repo, &path, &task_id)?;
            if !text {
                return print_json(&status).map(|()| ExitCode::SUCCESS);
            }
            let mut out = io::stdout().lock();
            writeln!(
                out,
                "{} — {}",
                task_id,
                status["status"].as_str().unwrap_or_default()
            )?;
            print_scope(&mut out, &status)?;
            print_question(&mut out, &status)?;
            if status["wait_reason"].is_string()
                && let Some(message) = status["message"].as_str()
            {
                writeln!(out, "{message}")?;
            }
            for warning in status["warnings"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
            {
                writeln!(out, "aviso: {warning}")?;
            }
            let mut stages = Vec::<(&str, i64, Vec<&str>)>::new();
            for row in status["chain"].as_array().into_iter().flatten() {
                let stage = row["stage"].as_str().unwrap_or_default();
                let attempt = row["attempt"].as_i64().unwrap_or(1);
                let state = row["status"].as_str().unwrap_or_default();
                if let Some((_, latest, states)) =
                    stages.iter_mut().find(|(name, _, _)| *name == stage)
                {
                    if attempt > *latest {
                        *latest = attempt;
                        states.clear();
                    }
                    if attempt == *latest && !states.contains(&state) {
                        states.push(state);
                    }
                } else {
                    stages.push((stage, attempt, vec![state]));
                }
            }
            for (stage, attempt, states) in stages {
                writeln!(out, "{stage}: {} (tentativa {attempt})", states.join(" / "))?;
            }
            Ok(())
        }
        TaskCommand::Result {
            task_id,
            project,
            json: _,
            text,
        } => {
            let repo = open(project.as_deref())?.ok_or_else(|| missing(&task_id))?;
            let result = view::result(&repo, &task_id)?;
            if !text {
                return print_json(&result).map(|()| ExitCode::SUCCESS);
            }
            let mut out = io::stdout().lock();
            writeln!(
                out,
                "{} — {}",
                task_id,
                result["status"].as_str().unwrap_or_default()
            )?;
            print_scope(&mut out, &result)?;
            print_question(&mut out, &result)?;
            for field in ["report", "message", "error"] {
                if let Some(value) = result[field].as_str().filter(|s| !s.is_empty()) {
                    writeln!(out, "{value}")?;
                }
            }
            for warning in result["warnings"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
            {
                writeln!(out, "aviso: {warning}")?;
            }
            Ok(())
        }
        TaskCommand::Logs { task_id, project } => {
            let repo = open(project.as_deref())?.ok_or_else(|| missing(&task_id))?;
            repo.require(&task_id)?;
            print_json(&repo.list_events(&task_id)?)
        }
        TaskCommand::Artifacts { task_id, project } => {
            let repo = open(project.as_deref())?.ok_or_else(|| missing(&task_id))?;
            repo.require(&task_id)?;
            print_json(&repo.list_artifacts(&task_id)?)
        }
    };
    shown.map(|()| ExitCode::SUCCESS)
}

fn run_agent(command: AgentCommand) -> Result<()> {
    let AgentCommand::Run {
        role,
        model,
        prompt,
        project,
        timeout,
        max_rounds,
        json,
    } = command;
    let project = workspace::resolve_project(project.as_deref())?;
    let host = AiHost::from_env()?;
    let policies = Policies::load(&project)?;
    let timeout = timeout.map_or_else(|| policies.timeout(role), Duration::from_secs);
    let prompt = text::repair_mojibake(&prompt);
    let entries = std::fs::read_dir(&project)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let analysis = orchestrator_runtime::analysis::analyze(&prompt, &entries);
    let guidance = orchestrator_runtime::guidance::select(
        &project,
        &policies,
        role,
        &prompt,
        &analysis.languages,
        &Default::default(),
    );
    let job = agent::Job {
        role,
        model: &model,
        prompt: &prompt,
        guidance: Some(&guidance.text),
        project: &project,
        scope: &[],
        timeout,
        max_rounds,
        format: None,
    };
    let outcome = agent::run(&host, &job, &mut |call, ok| {
        eprintln!("[{}] {}", if ok { "ok" } else { "erro" }, call.name);
        Ok(())
    })?;
    if json {
        return print_json(&outcome);
    }
    let mut out = io::stdout().lock();
    writeln!(out, "{}", outcome.text)?;
    for file in &outcome.changed_files {
        writeln!(out, "alterado: {file}")?;
    }
    for warning in &outcome.warnings {
        eprintln!("[AVISO] {warning}");
    }
    Ok(())
}
