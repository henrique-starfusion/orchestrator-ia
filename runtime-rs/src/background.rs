//! Tarefa em um processo próprio, que segue mesmo se quem a pediu for encerrado.
//!
//! Quem pede roda `launch`, que abre `work` e sai na hora. Sem o pai vivo, `work` não
//! aparece na árvore de processos de quem pediu, e encerrar essa árvore não o atinge.

use crate::{
    Error, Result,
    ai_host::AiHost,
    models::TaskRecord,
    policies::Policies,
    process, redact,
    repository::{QueuePlace, Registration, Repository, WhenBusy},
    request::{self, NewTask},
    workspace::database_path,
};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

pub(crate) struct Submission {
    pub task: TaskRecord,
    pub place: Option<QueuePlace>,
    pub warning: Option<&'static str>,
}

pub(crate) enum SubmitError {
    Host(Error),
    InvalidTask(Error),
    Policies(Error),
    Storage(Error),
    AfterRegistration { task_id: String, error: Error },
}

/// Caminho comum de admissão para MCP e HTTP. Uma falha após o registro preserva o ID.
pub(crate) fn submit(
    project: &Path,
    request: NewTask,
    when_busy: WhenBusy,
) -> std::result::Result<Submission, SubmitError> {
    submit_with_admission(project, request, when_busy, true)
}

pub(crate) fn submit_with_admission(
    project: &Path,
    request: NewTask,
    when_busy: WhenBusy,
    direct: bool,
) -> std::result::Result<Submission, SubmitError> {
    AiHost::from_env().map_err(SubmitError::Host)?;
    let policies = Policies::load(project).map_err(SubmitError::Policies)?;
    let task = request
        .into_task(project, &policies)
        .map_err(SubmitError::InvalidTask)?;
    let mut repo = request::open(project).map_err(SubmitError::Storage)?;
    let registered = repo.register(&task, when_busy);
    if direct {
        advance(project, "");
    }
    let after_registration = |error| SubmitError::AfterRegistration {
        task_id: task.id.clone(),
        error,
    };
    match registered.map_err(SubmitError::Storage)? {
        Registration::Ready => {
            let (task, warning) = start(&repo, project, &task).map_err(after_registration)?;
            Ok(Submission {
                task,
                place: None,
                warning,
            })
        }
        Registration::Queued(place) => Ok(Submission {
            task: repo.require(&task.id).map_err(after_registration)?,
            place: Some(place),
            warning: None,
        }),
    }
}

const START_LIMIT: Duration = Duration::from_secs(20);

/// O que `launch` escreve quando não conseguiu sair do job do Windows.
pub const TIED: &str = "tied";

pub fn safe_start_error(error: &Error, host: Option<&AiHost>) -> String {
    redact::hide(&error.to_string(), host.map(AiHost::token))
}

pub fn log_path(project: &Path, id: &str) -> PathBuf {
    let data = database_path(project).with_file_name("logs");
    data.join(format!("{id}.log"))
}

// On Linux an atomic replacement can leave current_exe() pointing to a
// pathname with a kernel-added " (deleted)" suffix. Keep launching workers
// from the installed path. Do not rewrite an existing literal filename.
fn worker_executable() -> io::Result<PathBuf> {
    let exe = env::current_exe()?;
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        const DELETED: &[u8] = b" (deleted)";
        if !exe.exists()
            && let Some(path) = exe.as_os_str().as_bytes().strip_suffix(DELETED)
        {
            return Ok(PathBuf::from(std::ffi::OsStr::from_bytes(path)));
        }
    }
    Ok(exe)
}

/// Inicia uma tarefa já gravada e espera o primeiro sinal dela. Devolve também um
/// aviso, se o processo ainda puder cair junto com quem pediu.
pub fn start(
    repo: &Repository,
    project: &Path,
    task: &TaskRecord,
) -> Result<(TaskRecord, Option<&'static str>)> {
    keep_stdio_private();
    let before = repo.last_sequence(&task.id)?;
    let mut launch = Command::new(worker_executable()?);
    launch.args(["launch", &task.id, "--project"]).arg(project);
    if matches!(
        task.status,
        crate::state::TaskState::Received | crate::state::TaskState::Queued
    ) {
        launch.arg("--fresh");
    }
    let output = process::run(&mut launch, START_LIMIT, None)?;
    if !output.success() {
        let reason = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Background(reason.trim().to_owned()));
    }
    let warning = launch_warning(&output.stdout);
    let started = Instant::now();
    loop {
        // Pelo evento, e não pelo estado: uma tarefa retomada volta logo ao que estava.
        if let Some(event) = repo.event_page(&task.id, before, 1)?.into_iter().next() {
            if event.kind == "start_refused" {
                return Err(Error::Background(
                    event.data["error"]
                        .as_str()
                        .unwrap_or("início recusado")
                        .to_owned(),
                ));
            }
            return Ok((repo.require(&task.id)?, warning));
        }
        if started.elapsed() > START_LIMIT {
            return Err(Error::Background(format!(
                "o processo não deu sinal em {} s. Registro em {}",
                START_LIMIT.as_secs(),
                log_path(project, &task.id).display()
            )));
        }
        sleep(Duration::from_millis(50));
    }
}

fn launch_warning(stdout: &[u8]) -> Option<&'static str> {
    (String::from_utf8_lossy(stdout).trim() == TIED).then_some(
        "O Windows não deixou separar a tarefa desta sessão: ela pode cair com a \
         sessão. Se cair, use `orchestrator_resume` no MCP ou `task resume` na CLI para continuar de onde ela parou.",
    )
}

/// Tenta avançar a fila sem esperar o primeiro evento do executor.
/// Erros de disparo não mudam o resultado da tarefa que liberou o projeto.
pub fn advance(project: &Path, ignore: &str) {
    if crate::server::queue_owner(project).is_some_and(|owner| owner.manages_queue) {
        return;
    }
    advance_unmanaged(project, ignore);
}

/// Keep the last executor available for failover until the server has taken a head.
pub fn hand_over(project: &Path) {
    let deadline = Instant::now() + Duration::from_secs(35);
    let mut last_projects = vec![project.to_owned()];
    loop {
        let manages_queue = if let Some(owner) = crate::server::queue_owner(project) {
            last_projects = owner.projects;
            owner.manages_queue
        } else {
            false
        };
        if !manages_queue {
            for root in last_projects {
                advance(&root, "");
            }
            return;
        }
        let mut queued = false;
        for root in &last_projects {
            let Ok(repo) = Repository::open_read_only_with_timeout(
                &database_path(root),
                Duration::from_millis(50),
            ) else {
                queued = true;
                continue;
            };
            if let Some(repo) = repo {
                match repo.activity(&root.to_string_lossy()) {
                    Ok((running, _, _, _)) if running > 0 => return,
                    Ok((_, _, free, count)) => queued |= free && count > 0,
                    Err(_) => queued = true,
                }
            }
        }
        if !queued || Instant::now() >= deadline {
            return;
        }
        sleep(Duration::from_millis(250));
    }
}

fn advance_unmanaged(project: &Path, ignore: &str) {
    let host = match AiHost::from_env() {
        Ok(host) => host,
        Err(error) => {
            if let Ok(Some(repo)) = Repository::open_read_only(&database_path(project))
                && let Ok(Some(id)) = repo.next_pending_if_idle(&project.to_string_lossy(), ignore)
            {
                let message = redact::hide(&error.to_string(), None);
                eprintln!(
                    "[AVISO] a tarefa {id} não foi iniciada: {message}. Corrija a configuração do ai-host e use um novo `run` ou `orchestrator_status` para avançar a fila."
                );
            }
            return;
        }
    };
    loop {
        match advance_queue(project, ignore) {
            Ok(true) => (),
            Ok(false) => break,
            Err(error) => {
                let message = redact::hide(&error.to_string(), Some(host.token()));
                eprintln!("[AVISO] não foi possível avançar a fila: {message}");
                break;
            }
        }
    }
}

pub(crate) fn advance_queue(project: &Path, ignore: &str) -> Result<bool> {
    launch_eligible(project, ignore, None)
}

pub(crate) fn advance_selected(project: &Path, id: &str) -> Result<bool> {
    launch_eligible(project, "", Some(id))
}

fn launch_eligible(project: &Path, ignore: &str, selected: Option<&str>) -> Result<bool> {
    let mut repo = Repository::open(&database_path(project))?;
    let Some(task) = repo.claim_eligible(&project.to_string_lossy(), ignore, selected)? else {
        return Ok(false);
    };
    keep_stdio_private();
    // Não usa process::run: no Ctrl+C os comandos do executor já foram bloqueados.
    let launched = (|| -> Result<()> {
        let mut command = Command::new(worker_executable()?);
        command.args(["launch", &task.id]);
        if !crate::repository::resume_pending(&task) {
            command.arg("--fresh");
        }
        let status = command
            .arg("--project")
            .arg(project)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(Error::Background(format!(
                "launch de {} saiu com {status}",
                task.id
            )));
        }
        Ok(())
    })();
    if launched.is_err() {
        let _ = repo.defer_start(&task.id);
    }
    launched.map(|()| true)
}

/// Abre `work` desligado deste processo. Falso quando ele continua no mesmo job do Windows.
pub fn launch(project: &Path, id: &str, fresh: bool) -> Result<bool> {
    let path = log_path(project, id);
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let log = fs::File::options().create(true).append(true).open(path)?;
    let mut work = Command::new(worker_executable()?);
    if fresh {
        work.arg("work").arg("--fresh");
    } else {
        work.arg("work");
    }
    work.args([id, "--project"])
        .arg(project)
        .current_dir(project)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    spawn_detached(&mut work)
}

#[cfg(unix)]
fn spawn_detached(work: &mut Command) -> Result<bool> {
    std::os::unix::process::CommandExt::process_group(work, 0);
    work.spawn()?;
    Ok(true)
}

#[cfg(windows)]
fn spawn_detached(work: &mut Command) -> Result<bool> {
    use std::os::windows::process::CommandExt;
    const NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    // Console oculto, e não ausente: sem nenhum, cada comando da tarefa abriria uma janela.
    const NO_WINDOW: u32 = 0x0800_0000;
    const ACCESS_DENIED: i32 = 5;
    let flags = NEW_PROCESS_GROUP | NO_WINDOW;
    match work.creation_flags(flags | BREAKAWAY_FROM_JOB).spawn() {
        Ok(_) => Ok(true),
        Err(e) if e.raw_os_error() == Some(ACCESS_DENIED) => {
            work.creation_flags(flags).spawn()?;
            Ok(false)
        }
        Err(e) => Err(e.into()),
    }
}

/// No Windows, um filho herda também os pipes deste processo, e quem lê a nossa saída
/// esperaria a tarefa inteira pelo fim dela.
fn keep_stdio_private() {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
        for handle in [
            std::io::stdin().as_raw_handle(),
            std::io::stdout().as_raw_handle(),
            std::io::stderr().as_raw_handle(),
        ] {
            // SAFETY: os handles são deste processo e seguem abertos; só muda a herança.
            unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Repository, TaskRecord, WhenBusy, advance_queue, database_path, launch_warning};

    #[test]
    fn advance_queue_reports_no_launch_when_head_is_already_claimed() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let project_path = root.to_string_lossy();
        let db = database_path(root);
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let mut repo = Repository::open(&db).unwrap();
        let task = TaskRecord::new("Tarefa já reservada para início", &project_path);
        repo.register(&task, WhenBusy::GlobalLimit(1)).unwrap();
        let claimed = repo.claim_next(&project_path, "").unwrap().unwrap();
        assert_eq!(claimed.id, task.id);
        assert!(
            !advance_queue(root, "").unwrap(),
            "uma cabeça já reservada não conta como novo lançamento"
        );
    }

    #[test]
    fn tied_launch_warns_how_to_resume() {
        let warning = launch_warning(b"tied\r\n").expect("processo vinculado à sessão exige aviso");
        assert!(warning.contains("pode cair com a sessão"));
        assert!(warning.contains("orchestrator_resume"));
        assert!(warning.contains("task resume"));
        assert_eq!(launch_warning(b""), None);
    }
}
