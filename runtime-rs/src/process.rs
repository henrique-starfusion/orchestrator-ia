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
    pub(crate) stdout_cut: Option<Cut>,
    pub(crate) stderr_cut: Option<Cut>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cut {
    pub at: usize,
    pub omitted: u64,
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
    watch: Option<&mut Watch<'_>>,
) -> io::Result<Output> {
    run_with_capture(command, limit, Capture::Tail(keep_last), stop, watch, false)
}

/// Consultas Git de leitura também são necessárias depois de encerrar os filhos no Ctrl+C.
pub(crate) fn run_git_query(command: &mut Command, limit: Duration) -> io::Result<Output> {
    run_with_capture(
        command,
        limit,
        Capture::Tail(None),
        &AtomicBool::new(false),
        None,
        true,
    )
}

pub(crate) fn run_bounded(
    command: &mut Command,
    limit: Duration,
    cap: u64,
    stop: &AtomicBool,
    watch: &mut Watch<'_>,
) -> io::Result<Output> {
    run_with_capture(command, limit, Capture::Ends(cap), stop, Some(watch), false)
}

#[derive(Clone, Copy)]
enum Capture {
    Tail(Option<u64>),
    Ends(u64),
}

fn run_with_capture(
    command: &mut Command,
    limit: Duration,
    capture: Capture,
    stop: &AtomicBool,
    mut watch: Option<&mut Watch<'_>>,
    read_only: bool,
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
    let (mut child, _running) = Running::spawn(command, read_only)?;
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
    let read = |file: &mut File| match capture {
        Capture::Ends(cap) => read_ends(file, cap),
        Capture::Tail(keep_last) => read_back(file, keep_last).map(|bytes| (bytes, None)),
    };
    let (stdout, stdout_cut) = read(&mut out)?;
    let (stderr, stderr_cut) = read(&mut err)?;
    Ok(Output {
        code,
        timed_out,
        stdout,
        stderr,
        stdout_cut,
        stderr_cut,
    })
}

fn read_ends(file: &mut File, limit: u64) -> io::Result<(Vec<u8>, Option<Cut>)> {
    let size = file.metadata()?.len();
    if size <= limit {
        return read_range(file, 0, size).map(|bytes| (bytes, None));
    }
    let head_size = limit / 2;
    let tail_size = limit - head_size;
    let mut head = read_range(file, 0, head_size)?;
    let tail = read_range(file, size - tail_size, tail_size)?;
    // Não mostrar linhas parciais nas bordas do corte: elas podem conter segredos.
    head.truncate(head.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1));
    let cut = head.len();
    if let Some(first_end) = tail.iter().position(|&b| b == b'\n') {
        head.extend_from_slice(&tail[first_end + 1..]);
    }
    let cut = Cut {
        at: cut,
        omitted: size - head.len() as u64,
    };
    Ok((head, Some(cut)))
}

#[test]
fn bounded_output_keeps_both_ends_without_partial_lines() {
    use std::io::Write;

    let mut file = tempfile::tempfile().unwrap();
    let head = b"FAIL: primeira ponta\n";
    let tail = b"FAIL: segunda ponta\n";
    file.write_all(head).unwrap();
    file.write_all(&vec![b'x'; 8192]).unwrap();
    file.write_all(b"\n").unwrap();
    file.write_all(tail).unwrap();

    let (bytes, cut) = read_ends(&mut file, 2048).unwrap();
    assert!(
        bytes.len() <= 2048,
        "a leitura devolveu {} bytes",
        bytes.len()
    );
    assert_eq!(
        cut,
        Some(Cut {
            at: head.len(),
            omitted: 8193
        })
    );
    let (first, last) = bytes.split_at(cut.unwrap().at);
    assert_eq!(first, head);
    assert_eq!(last, tail);

    let (bytes, cut) = read_ends(&mut file, 16384).unwrap();
    assert_eq!(cut, None);
    assert_eq!(bytes.len(), head.len() + 8193 + tail.len());
}

#[test]
fn bounded_output_counts_omitted_bytes_when_an_end_has_no_complete_line() {
    use std::io::Write;

    let partial = "á".repeat(4096);
    for (head, tail) in [("", "fim\n"), ("início\n", ""), ("", "")] {
        let separator = if tail.is_empty() { "" } else { "\n" };
        let input = format!("{head}{partial}{separator}{tail}");
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(input.as_bytes()).unwrap();
        let (bytes, cut) = read_ends(&mut file, 2048).unwrap();
        assert_eq!(bytes, format!("{head}{tail}").as_bytes());
        assert_eq!(
            cut,
            Some(Cut {
                at: head.len(),
                omitted: (partial.len() + separator.len()) as u64
            })
        );
    }
}

fn read_back(file: &mut File, keep_last: Option<u64>) -> io::Result<Vec<u8>> {
    let size = file.metadata()?.len();
    let start = keep_last.map_or(0, |keep| size.saturating_sub(keep));
    read_range(file, start, size - start)
}

fn read_range(file: &mut File, start: u64, len: u64) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    // `take`: um neto ainda vivo pode continuar escrevendo no arquivo.
    file.take(len).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Filhos em execução, para que um Ctrl+C não deixe nenhum para trás.
static RUNNING: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

struct Running(u32);

impl Running {
    /// Cria e registra sob a mesma trava: `kill_running` vê o filho ou o impede de nascer.
    fn spawn(command: &mut Command, read_only: bool) -> io::Result<(Child, Option<Self>)> {
        let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        if SHUTTING_DOWN.load(Ordering::Relaxed) {
            return if read_only {
                command.spawn().map(|child| (child, None))
            } else {
                Err(io::Error::other("processo em encerramento"))
            };
        }
        let child = command.spawn()?;
        running.insert(child.id());
        let guard = Self(child.id());
        Ok((child, Some(guard)))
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
    SHUTTING_DOWN.store(true, Ordering::Relaxed);
    for pid in running.iter() {
        kill_group(*pid);
    }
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
