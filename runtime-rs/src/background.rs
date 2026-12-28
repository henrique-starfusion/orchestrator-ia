//! Tarefa em um processo próprio, que segue mesmo se quem a pediu for encerrado.
//!
//! Quem pede roda `launch`, que abre `work` e sai na hora. Sem o pai vivo, `work` não
//! aparece na árvore de processos de quem pediu, e encerrar essa árvore não o atinge.

use crate::{
    Error, Result, models::TaskRecord, process, repository::Repository, workspace::database_path,
};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

const START_LIMIT: Duration = Duration::from_secs(20);

/// O que `launch` escreve quando não conseguiu sair do job do Windows.
pub const TIED: &str = "tied";

pub fn log_path(project: &Path, id: &str) -> PathBuf {
    let data = database_path(project).with_file_name("logs");
    data.join(format!("{id}.log"))
}

/// Inicia uma tarefa já gravada e espera o primeiro sinal dela. Devolve também um
/// aviso, se o processo ainda puder cair junto com quem pediu.
pub fn start(
    repo: &Repository,
    project: &Path,
    task: &TaskRecord,
) -> Result<(TaskRecord, Option<&'static str>)> {
    keep_stdio_private();
    let last_event = |repo: &Repository| -> Result<Option<i64>> {
        Ok(repo.list_events(&task.id)?.last().map(|e| e.sequence))
    };
    let before = last_event(repo)?;
    let mut launch = Command::new(env::current_exe()?);
    launch.args(["launch", &task.id, "--project"]).arg(project);
    let output = process::run(&mut launch, START_LIMIT, None)?;
    if !output.success() {
        let reason = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Background(reason.trim().to_owned()));
    }
    let warning = (String::from_utf8_lossy(&output.stdout).trim() == TIED).then_some(
        "O Windows não deixou separar a tarefa desta sessão: ela pode cair com a \
         sessão. Se cair, `resume` ou orchestrator_resume continua de onde ela parou.",
    );
    let started = Instant::now();
    loop {
        // Pelo evento, e não pelo estado: uma tarefa retomada volta logo ao que estava.
        if last_event(repo)? != before {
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

/// Abre `work` desligado deste processo. Falso quando ele continua no mesmo job do Windows.
pub fn launch(project: &Path, id: &str) -> Result<bool> {
    let path = log_path(project, id);
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let log = fs::File::options().create(true).append(true).open(path)?;
    let mut work = Command::new(env::current_exe()?);
    work.args(["work", id, "--project"])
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
