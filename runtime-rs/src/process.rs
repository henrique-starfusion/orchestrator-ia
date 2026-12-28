//! Processo filho com prazo que nunca pendura.
//!
//! A saída vai para arquivo, não para pipe: um neto que herda o pipe manteria a
//! leitura aberta depois de o pai morrer (bug-059). No prazo, a árvore inteira morre.

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    process::{Child, Command, Stdio},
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
    let mut out = tempfile::tempfile()?;
    let mut err = tempfile::tempfile()?;
    command
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(err.try_clone()?);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    let mut child = command.spawn()?;
    let deadline = Instant::now() + limit;
    let mut pause = Duration::from_millis(2);
    let (code, timed_out) = loop {
        if let Some(status) = child.try_wait()? {
            break (status.code(), false);
        }
        if Instant::now() >= deadline {
            kill_tree(&mut child);
            break (None, true);
        }
        sleep(pause.min(deadline.saturating_duration_since(Instant::now())));
        pause = (pause * 2).min(Duration::from_millis(100));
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

fn kill_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        use nix::{
            sys::signal::{Signal, killpg},
            unistd::Pid,
        };
        let _ = killpg(Pid::from_raw(child.id() as i32), Signal::SIGKILL);
    }
    #[cfg(windows)]
    let _ = Command::new("taskkill")
        .args(["/T", "/F", "/PID", &child.id().to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
    let _ = child.wait();
}
