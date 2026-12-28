//! Processo filho com prazo que nunca pendura.
//!
//! A saída vai para arquivo, não para pipe: um neto que herda o pipe manteria a
//! leitura aberta depois de o pai morrer (bug-059). No prazo, a árvore inteira morre.

use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    process::{Child, Command, Stdio},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread::sleep,
    time::{Duration, Instant},
};

pub struct Output {
    /// `None` quando um sinal ou o prazo encerrou o processo.
    pub code: Option<i32>,
    pub timed_out: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Output {
    pub fn success(&self) -> bool {
        self.code == Some(0) && !self.timed_out
    }
}

/// `keep_last` limita quantos bytes finais de cada saída voltam para a memória.
pub fn run(command: &mut Command, limit: Duration, keep_last: Option<u64>) -> io::Result<Output> {
    run_until(command, limit, keep_last, &AtomicBool::new(false))
}

/// Como `run`, e também encerra a árvore quando `stop` fica verdadeiro.
pub fn run_until(
    command: &mut Command,
    limit: Duration,
    keep_last: Option<u64>,
    stop: &AtomicBool,
) -> io::Result<Output> {
    let mut out = tempfile::tempfile()?;
    let mut err = tempfile::tempfile()?;
    command
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(err.try_clone()?);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    let (mut child, _running) = Running::spawn(command)?;
    let started = Instant::now();
    let (code, timed_out) = loop {
        if let Some(status) = child.try_wait()? {
            break (status.code(), false);
        }
        let elapsed = started.elapsed();
        if elapsed >= limit || stop.load(Ordering::Relaxed) {
            kill_tree(&mut child);
            break (None, elapsed >= limit);
        }
        // Proporcional ao que já passou: a espera nunca custa mais que 5% do comando.
        let pause = (elapsed / 20).clamp(Duration::from_millis(1), Duration::from_millis(100));
        sleep(pause.min(limit - elapsed));
    };
    Ok(Output {
        code,
        timed_out,
        stdout: read_back(&mut out, keep_last)?,
        stderr: read_back(&mut err, keep_last)?,
    })
}

fn read_back(file: &mut File, keep_last: Option<u64>) -> io::Result<Vec<u8>> {
    let size = file.metadata()?.len();
    let start = keep_last.map_or(0, |keep| size.saturating_sub(keep));
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    // `take`: um neto ainda vivo pode continuar escrevendo no arquivo.
    file.take(size - start).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Filhos em execução, para que um Ctrl+C não deixe nenhum para trás.
static RUNNING: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());

struct Running(u32);

impl Running {
    /// Cria e registra sob a mesma trava: `kill_running` vê o filho ou o impede de nascer.
    fn spawn(command: &mut Command) -> io::Result<(Child, Self)> {
        let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        let child = command.spawn()?;
        running.insert(child.id());
        let guard = Self(child.id());
        Ok((child, guard))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// Encerra todos os filhos deste processo e impede novos. Só para quando ele vai sair.
pub fn kill_running() {
    let running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    for pid in running.iter() {
        kill_group(*pid);
    }
    // A trava não é devolvida: outra thread ainda poderia abrir o próximo comando.
    std::mem::forget(running);
}

fn kill_tree(child: &mut Child) {
    kill_group(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

fn kill_group(pid: u32) {
    #[cfg(unix)]
    {
        use nix::{
            sys::signal::{Signal, killpg},
            unistd::Pid,
        };
        let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGKILL);
    }
    #[cfg(windows)]
    let _ = Command::new("taskkill")
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}
