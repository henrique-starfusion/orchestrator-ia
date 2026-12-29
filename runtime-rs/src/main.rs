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
    repository::{Repository, TransitionNote},
    request::{self, NewTask},
    state::TaskState,
    text, view, watch, workspace,
};
use serde::Serialize;
use std::{
    io::{self, Write},
    path::Path,
    process::ExitCode,
    time::Duration,
};

/// Runtime do Orquestrador em Rust (em migração; o runtime Python segue como principal).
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
        #[arg(long)]
        prompt: String,
        #[command(flatten)]
        options: RunOptions,
        /// Voltas do ciclo. O padrão vem de policies.json.
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        max_iterations: Option<i64>,
        /// Prazo total em segundos. O padrão vem de policies.json.
        #[arg(long, value_parser = clap::value_parser!(i64).range(60..))]
        timeout: Option<i64>,
    },
    /// Continua uma tarefa que espera uma resposta, que parou porque o ai-host não respondeu
    /// ou cujo processo foi encerrado no meio.
    Resume {
        task_id: String,
        /// A resposta, se a tarefa está em WAITING_FOR_USER.
        #[arg(long)]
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
    /// Consulta tarefas, sem alterar nada.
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
    /// Abre `work` em um processo solto e sai.
    #[command(hide = true)]
    Launch {
        task_id: String,
        #[arg(long)]
        project: String,
    },
    /// Executa uma tarefa já gravada no banco.
    #[command(hide = true)]
    Work {
        task_id: String,
        #[arg(long)]
        project: String,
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
    List {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    /// Estado, agente ativo e últimos passos, em JSON.
    Status {
        task_id: String,
        #[arg(long)]
        project: Option<String>,
    },
    /// O que a tarefa entregou, em JSON.
    Result {
        task_id: String,
        #[arg(long)]
        project: Option<String>,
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
        #[arg(long)]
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
fn run_flow(host: &AiHost, repo: Repository, project: &Path, task: TaskRecord) -> Result<Summary> {
    let database = workspace::database_path(project);
    let policies = Policies::load(project)?;
    let id = task.id.clone();
    let since = watch::position(&repo, &id);
    show(io::stderr(), &format!("tarefa {id}"), Some(host));
    // Quem mostra os passos é o leitor dos eventos, o mesmo de `task watch`.
    watch::mirror(&database, &id, since, host, || {
        Flow {
            repo,
            database: &database,
            host,
            project,
            policies,
            models: Models::of(&task.constraints),
            report: &mut |_: &str| {},
        }
        .run(task)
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
    prepare: impl FnOnce(&mut Repository, &Path, &RunOptions) -> Result<(TaskRecord, bool)>,
) -> Result<ExitCode> {
    let project = workspace::resolve_project(options.project.as_deref())?;
    // Antes de criar a tarefa: sem acesso ao ai-host ela só nasceria para falhar.
    let host = AiHost::from_env()?;
    let mut repo = request::open(&project)?;
    let (task, new) = prepare(&mut repo, &project, &options)?;
    if options.background {
        if new {
            repo.register(&task)?;
        }
        let (task, warning) = background::start(&repo, &project, &task)?;
        if let Some(warning) = warning {
            eprintln!("[AVISO] {warning}");
        }
        if options.json {
            print_json(&view::status(&repo, &project, &task.id)?)?;
        } else {
            writeln!(io::stdout(), "{} {}", task.id, task.status)?;
        }
        // Uma tarefa que já falhou não começou.
        return Ok(match task.status {
            TaskState::Failed => ExitCode::FAILURE,
            _ => ExitCode::SUCCESS,
        });
    }
    cancel_on_interrupt(&project, &task.id)?;
    let summary = run_flow(&host, repo, &project, task)?;
    if options.json {
        let mut out = serde_json::to_value(&summary)?;
        out["task"] = serde_json::to_value(&summary.task)?;
        print_json(&out)?;
    } else {
        print_summary(&summary)?;
    }
    Ok(exit_code(&summary))
}

/// O lado que roda em segundo plano. Quem pediu só enxerga o banco, então um erro antes
/// de o fluxo começar precisa chegar lá.
fn work(id: &str, project: &str) -> Result<ExitCode> {
    let project = workspace::resolve_project(Some(project))?;
    let repo = Repository::open(&workspace::database_path(&project))?;
    let task = repo.require(id)?;
    // Aqui ninguém digita Ctrl+C: quem encerra é o sistema ou o fim da sessão, e isso não é
    // desistir da tarefa. Ela fica interrompida, para `resume`.
    on_interrupt(process::kill_running)?;
    let done = AiHost::from_env().and_then(|host| {
        let summary = run_flow(&host, repo, &project, task)?;
        log_summary(&summary, &host);
        Ok(summary)
    });
    match done {
        Ok(summary) => Ok(exit_code(&summary)),
        Err(error) => {
            let host = AiHost::from_env().ok();
            show(io::stderr(), &format!("[ERRO] {error}"), host.as_ref());
            let mut repo = Repository::open(&workspace::database_path(&project))?;
            let mut task = repo.require(id)?;
            if task.status == TaskState::Received {
                let message = error.to_string();
                let note = TransitionNote {
                    error: Some(&message),
                    ..TransitionNote::new("não iniciou")
                };
                repo.transition(&mut task, TaskState::Failed, note)?;
            }
            Ok(ExitCode::FAILURE)
        }
    }
}

/// Ctrl+C não pode deixar a tarefa ocupando o projeto nem um comando rodando sozinho.
fn cancel_on_interrupt(project: &Path, id: &str) -> Result<()> {
    let (project, id) = (project.to_owned(), id.to_owned());
    let database = workspace::database_path(&project);
    on_interrupt(move || {
        eprintln!("\ncancelando...");
        process::kill_running();
        match Repository::open(&database)
            .and_then(|mut repo| repo.cancel(&id, "interrompida pelo usuário"))
        {
            Ok(_) | Err(Error::TaskNotFound(_)) => {
                let _owned = checkpoint::clean_owned_run_for_exit(&project, &id);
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

fn print_summary(summary: &Summary) -> Result<()> {
    let task = &summary.task;
    let mut out = io::stdout().lock();
    writeln!(out, "{} {}", task.id, task.status)?;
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
        let analysis = task.analysis.clone().unwrap_or_default();
        let question = analysis["user_question"].as_str().unwrap_or_default();
        writeln!(out, "\npergunta: {question}")?;
        for option in analysis["user_options"].as_array().into_iter().flatten() {
            writeln!(out, "- {}", option.as_str().unwrap_or_default())?;
        }
        writeln!(out, "responda com: resume {} --message \"...\"", task.id)?;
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
            options,
            max_iterations,
            timeout,
        } => execute(options, |_, project, options| {
            let request = NewTask {
                prompt,
                planner: options.planner.clone(),
                executor: options.executor.clone(),
                validator: options.validator.clone(),
                maximum_iterations: max_iterations,
                maximum_duration_seconds: timeout,
            };
            Ok((request.into_task(project, &Policies::load(project)?)?, true))
        }),
        Command::Resume {
            task_id,
            message,
            options,
        } => execute(options, |repo, project, options| {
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
            mcp::serve(project.as_deref(), io::stdin().lock(), io::stdout().lock())?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Launch { task_id, project } => {
            if !background::launch(&workspace::resolve_project(Some(&project))?, &task_id)? {
                writeln!(io::stdout(), "{}", background::TIED)?;
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Work { task_id, project } => work(&task_id, &project),
        Command::Cancel { task_id, project } => {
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
            Ok(ExitCode::SUCCESS)
        }
        Command::Task(command) => query(command),
        Command::Agent(command) => run_agent(command).map(|()| ExitCode::SUCCESS),
    }
}

fn query(command: TaskCommand) -> Result<ExitCode> {
    let missing = |id: &str| Error::TaskNotFound(id.to_owned());
    let shown = match command {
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
        TaskCommand::Status { task_id, project } => {
            let path = workspace::resolve_project(project.as_deref())?;
            let repo = open(project.as_deref())?.ok_or_else(|| missing(&task_id))?;
            print_json(&view::status(&repo, &path, &task_id)?)
        }
        TaskCommand::Result { task_id, project } => {
            let repo = open(project.as_deref())?.ok_or_else(|| missing(&task_id))?;
            print_json(&view::result(&repo, &task_id)?)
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
    let timeout = match timeout {
        Some(seconds) => Duration::from_secs(seconds),
        None => Policies::load(&project)?.timeout(role),
    };
    let job = agent::Job {
        role,
        model: &model,
        prompt: &text::repair_mojibake(&prompt),
        project: &project,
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
