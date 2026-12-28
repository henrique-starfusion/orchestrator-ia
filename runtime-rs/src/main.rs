use clap::{Parser, Subcommand};
use orchestrator_runtime::{
    Result, agent, ai_host::AiHost, repository::Repository, text, workspace,
};
use serde::Serialize;
use std::{
    io::{self, Write},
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
    /// Consulta tarefas, sem alterar nada.
    #[command(subcommand)]
    Task(TaskCommand),
    /// Agente que usa o ai-host e executa as ferramentas nesta máquina.
    #[command(subcommand)]
    Agent(AgentCommand),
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
        Ok(()) => ExitCode::SUCCESS,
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

fn run(cli: Cli) -> Result<()> {
    let missing = |id: &str| orchestrator_runtime::Error::TaskNotFound(id.to_owned());
    match cli.command {
        Command::Task(TaskCommand::List {
            project,
            json,
            limit,
        }) => {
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
        Command::Task(TaskCommand::Logs { task_id, project }) => {
            let repo = open(project.as_deref())?.ok_or_else(|| missing(&task_id))?;
            repo.require(&task_id)?;
            print_json(&repo.list_events(&task_id)?)
        }
        Command::Task(TaskCommand::Artifacts { task_id, project }) => {
            let repo = open(project.as_deref())?.ok_or_else(|| missing(&task_id))?;
            repo.require(&task_id)?;
            print_json(&repo.list_artifacts(&task_id)?)
        }
        Command::Agent(AgentCommand::Run {
            role,
            model,
            prompt,
            project,
            timeout,
            max_rounds,
            json,
        }) => {
            let project = workspace::resolve_project(project.as_deref())?;
            let host = AiHost::from_env()?;
            let job = agent::Job {
                role,
                model: &model,
                prompt: &text::repair_mojibake(&prompt),
                project: &project,
                timeout: timeout.map_or_else(|| role.default_timeout(), Duration::from_secs),
                max_rounds,
            };
            let outcome = agent::run(&host, &job, &mut |call, ok| {
                eprintln!("[{}] {}", if ok { "ok" } else { "erro" }, call.name);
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
    }
}
