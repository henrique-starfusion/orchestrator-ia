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
    run_watched(command, limit, keep_last, stop, None)
}

/// Recebe as linhas novas da saída, já completas.
pub type Watch<'a> = dyn FnMut(&str) + 'a;

const FIRST_WATCH: Duration = Duration::from_millis(200);
const WATCH_EVERY: Duration = Duration::from_secs(1);
const MAX_WATCHED: u64 = 4 * 1024 * 1024;
const MAX_PARTIAL: usize = 64 * 1024;

/// Lê a saída enquanto o filho a escreve. Abre o arquivo de novo, porque um handle clonado
/// divide a posição com o filho, e movê-la corromperia a saída.
struct Tail {
    file: File,
    /// Linha ainda sem fim: pode conter metade de um token, então não é mostrada.
    partial: Vec<u8>,
    /// No meio de uma linha grande demais, descartada até o fim dela.
    skipping: bool,
    _path: tempfile::TempPath,
}

impl Tail {
    fn read(&mut self) -> Option<String> {
        let mut chunk = Vec::new();
        Read::by_ref(&mut self.file)
            .take(MAX_WATCHED)
            .read_to_end(&mut chunk)
            .ok()?;
        let is_end = |b: &u8| matches!(*b, b'\n' | b'\r');
        let Some(end) = chunk.iter().rposition(is_end) else {
            if self.partial.len() + chunk.len() > MAX_PARTIAL {
                self.partial.clear();
                self.skipping = true;
            } else if !self.skipping {
                self.partial.extend(chunk);
            }
            return None;
        };
        let rest = chunk.split_off(end + 1);
        let mut lines = std::mem::replace(&mut self.partial, rest);
        if std::mem::take(&mut self.skipping) {
            let first = chunk.iter().position(is_end).unwrap_or(end);
            chunk.drain(..=first);
        }
        lines.extend(chunk);
        Some(String::from_utf8_lossy(&lines).into_owned())
    }
}

fn output_file(watched: bool) -> io::Result<(File, Option<Tail>)> {
    if !watched {
        return Ok((tempfile::tempfile()?, None));
    }
    let named = tempfile::NamedTempFile::new()?;
    let reader = named.reopen()?;
    let (file, path) = named.into_parts();
    let tail = Tail {
        file: reader,
        partial: Vec::new(),
        skipping: false,
        _path: path,
    };
    Ok((file, Some(tail)))
}

/// Como `run_until`, e mostra a saída a `watch` no máximo uma vez por segundo. O que volta em
/// `Output` é o mesmo com ou sem ele.
pub fn run_watched(
    command: &mut Command,
    limit: Duration,
    keep_last: Option<u64>,
    stop: &AtomicBool,
    mut watch: Option<&mut Watch<'_>>,
) -> io::Result<Output> {
    let (mut out, out_tail) = output_file(watch.is_some())?;
    let (mut err, err_tail) = output_file(watch.is_some())?;
    let mut tails = [out_tail, err_tail];
    let mut next_watch = FIRST_WATCH;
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
        if let Some(watch) = watch.as_mut()
            && elapsed >= next_watch
        {
            next_watch = elapsed + WATCH_EVERY;
            for tail in tails.iter_mut().flatten() {
                if let Some(lines) = tail.read() {
                    watch(&lines);
                }
            }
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
