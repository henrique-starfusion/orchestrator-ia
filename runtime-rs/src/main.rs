use clap::{Parser, Subcommand};
use orchestrator_runtime::{
    Error, Result, agent,
    ai_host::AiHost,
    flow::{Flow, Models, Summary},
    models::TaskRecord,
    policies::Policies,
    process,
    repository::Repository,
    state::TaskState,
    text, workspace,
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
    /// Responde à pergunta de uma tarefa em WAITING_FOR_USER e continua.
    Resume {
        task_id: String,
        #[arg(long)]
        message: String,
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
    /// Agente que usa o ai-host e executa as ferramentas nesta máquina.
    #[command(subcommand)]
    Agent(AgentCommand),
}

/// Modelos do catálogo do ai-host. O validador precisa ser de outro provedor.
#[derive(clap::Args)]
struct RunOptions {
    #[arg(long, default_value = "claude/default")]
    planner: String,
    #[arg(long, default_value = "codex/default")]
    executor: String,
    #[arg(long, default_value = "claude/default")]
    validator: String,
    #[arg(long)]
    project: Option<String>,
    #[arg(long)]
    json: bool,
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

/// Só COMPLETED sai com 0; 3 indica que a tarefa espera uma resposta.
fn exit_code(status: TaskState) -> ExitCode {
    match status {
        TaskState::Completed => ExitCode::SUCCESS,
        TaskState::WaitingForUser => ExitCode::from(3),
        _ => ExitCode::FAILURE,
    }
}

fn run_flow(
    options: &RunOptions,
    prepare: impl FnOnce(&Repository, &Path, &Policies) -> Result<TaskRecord>,
) -> Result<ExitCode> {
    let models = Models {
        planner: options.planner.clone(),
        executor: options.executor.clone(),
        validator: options.validator.clone(),
    };
    models.check()?;
    let project = workspace::resolve_project(options.project.as_deref())?;
    let policies = Policies::load(&project)?;
    let host = AiHost::from_env()?;
    let database = workspace::database_path(&project);
    if let Some(folder) = database.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let repo = Repository::open(&database)?;
    let task = prepare(&repo, &project, &policies)?;
    eprintln!("tarefa {}", task.id);
    cancel_on_interrupt(&database, &task.id)?;
    let summary = Flow {
        repo,
        database: &database,
        host: &host,
        project: &project,
        policies,
        models,
        report: &mut |line| eprintln!("{line}"),
    }
    .run(task)?;
    let code = exit_code(summary.task.status);
    if options.json {
        print_json(&summary)?;
    } else {
        print_summary(&summary)?;
    }
    Ok(code)
}

/// Ctrl+C não pode deixar a tarefa ocupando o projeto nem um comando rodando sozinho.
fn cancel_on_interrupt(database: &Path, id: &str) -> Result<()> {
    let (database, id) = (database.to_owned(), id.to_owned());
    ctrlc::set_handler(move || {
        eprintln!("\ncancelando...");
        process::kill_running();
        if let Err(error) = Repository::open(&database)
            .and_then(|mut repo| repo.cancel(&id, "interrompida pelo usuário"))
        {
            eprintln!("[ERRO] a tarefa {id} não foi marcada como cancelada: {error}");
        }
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
    Ok(())
}

fn run(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Command::Run {
            prompt,
            options,
            max_iterations,
            timeout,
        } => run_flow(&options, |_, project, policies| {
            let prompt = text::repair_mojibake(&prompt);
            if prompt.trim().is_empty() {
                return Err(Error::Usage("o pedido está vazio".into()));
            }
            let mut task = TaskRecord::new(&prompt, &project.to_string_lossy());
            let limits = &mut task.constraints;
            limits.maximum_iterations = max_iterations.unwrap_or(policies.maximum_iterations);
            limits.maximum_duration_seconds = timeout.unwrap_or(policies.maximum_duration_seconds);
            limits.planner = Some(options.planner.clone());
            limits.executor = Some(options.executor.clone());
            limits.validator = Some(options.validator.clone());
            Ok(task)
        }),
        Command::Resume {
            task_id,
            message,
            options,
        } => run_flow(&options, |repo, _, _| {
            let mut task = repo.require(&task_id)?;
            if task.status != TaskState::WaitingForUser {
                return Err(Error::Usage(format!(
                    "a tarefa {task_id} está em {}; `resume` responde a WAITING_FOR_USER",
                    task.status
                )));
            }
            let analysis = task.analysis.get_or_insert_default();
            analysis["user_message"] = text::repair_mojibake(&message).into();
            Ok(task)
        }),
        Command::Cancel { task_id, project } => {
            let project = workspace::resolve_project(project.as_deref())?;
            let database = workspace::database_path(&project);
            if !database.is_file() {
                return Err(Error::TaskNotFound(task_id));
            }
            let task = Repository::open(&database)?.cancel(&task_id, "cancelada pelo usuário")?;
            writeln!(io::stdout(), "{} {}", task.id, task.status)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Task(command) => query(command).map(|()| ExitCode::SUCCESS),
        Command::Agent(command) => run_agent(command).map(|()| ExitCode::SUCCESS),
    }
}

fn query(command: TaskCommand) -> Result<()> {
    let missing = |id: &str| Error::TaskNotFound(id.to_owned());
    match command {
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
                return print_json(&tasks);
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
    }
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
