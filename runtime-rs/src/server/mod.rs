//! Servidor HTTP local do runtime.

mod host;
mod http;
mod private_file;
mod routes;
mod tasks;

use crate::{
    Error, Result, handshake::binary_fingerprint, policies::Policies, repository::workspace_id,
    workspace::resolve_project,
};
use host::{RegistrationError, ReservedWorkspace, Workspace, endpoint};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

struct Engine {
    address: SocketAddr,
    fingerprint: String,
    primary: String,
    workspaces: Mutex<BTreeMap<String, Arc<Workspace>>>,
    registration: Mutex<()>,
    stopping: Arc<AtomicBool>,
    work: Mutex<usize>,
    last_request: Mutex<Instant>,
}

struct Work<'a>(&'a Mutex<usize>);

impl Drop for Work<'_> {
    fn drop(&mut self) {
        *self.0.lock().unwrap() -= 1;
    }
}

impl Engine {
    fn begin_work(&self) -> Option<Work<'_>> {
        let mut work = self.work.lock().unwrap();
        if self.stopping.load(Ordering::Acquire) {
            return None;
        }
        *work += 1;
        Some(Work(&self.work))
    }

    fn try_stop(&self, idle: Option<Duration>) -> bool {
        let mut operations = self.work.lock().unwrap();
        if *operations != 0 {
            return false;
        }
        let (running, pending, ready) = self.activity();
        let last = self.last_request.lock().unwrap();
        if pending > 0
            || running.values().any(|&n| n > 0)
            || idle.is_some_and(|timeout| last.elapsed() < timeout)
        {
            return false;
        }
        if !ready.is_empty() && crate::ai_host::AiHost::from_env().is_ok() {
            *operations += 1;
            let work = Work(&self.work);
            drop(last);
            drop(operations);
            for workspace in ready {
                crate::background::advance(&workspace.root, "");
            }
            drop(work);
            return false;
        }
        self.stopping.store(true, Ordering::Release);
        true
    }
}

fn startup_error(error: RegistrationError) -> Error {
    match error {
        RegistrationError::InUse(Some(addr)) => {
            Error::Usage(format!("workspace já atendido por {}", endpoint(addr)))
        }
        RegistrationError::InUse(None) => {
            Error::Usage("workspace já atendido por outro Engine Server".into())
        }
        RegistrationError::Storage(error) => Error::Io(error),
    }
}

/// Atende consultas até shutdown, ociosidade ou Ctrl+C.
pub fn serve(paths: &[String], port: u16) -> Result<()> {
    let project = |path| {
        resolve_project(path)
            .map_err(|_| Error::Usage("workspace inválido ou sem .orchestrator/".into()))
    };
    let roots = if paths.is_empty() {
        vec![project(None)?]
    } else {
        paths
            .iter()
            .map(|path| project(Some(path.as_str())))
            .collect::<Result<Vec<_>>>()?
    };
    let primary = workspace_id(&roots[0].to_string_lossy());
    let idle = Policies::load(&roots[0])
        .map_err(|_| Error::Usage("políticas do workspace inicial inválidas".into()))?
        .engine_server_idle_timeout_seconds;
    let idle = u64::try_from(idle).ok().map(Duration::from_secs);
    let stopping = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&stopping);
    ctrlc::set_handler(move || signal.store(true, Ordering::Release))
        .map_err(|_| Error::Usage("não foi possível tratar Ctrl+C".into()))?;
    let mut reservations = BTreeMap::new();
    for root in roots {
        let id = workspace_id(&root.to_string_lossy());
        if let std::collections::btree_map::Entry::Vacant(entry) = reservations.entry(id) {
            entry.insert(ReservedWorkspace::acquire(root).map_err(startup_error)?);
        }
    }
    let fingerprint = binary_fingerprint(File::open(std::env::current_exe()?)?)?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    listener.set_nonblocking(true)?;
    let address = listener.local_addr()?;
    let mut workspaces = BTreeMap::new();
    for (id, reservation) in reservations {
        let workspace = reservation.publish(address, id == primary)?;
        workspaces.insert(id, Arc::new(workspace));
    }
    let engine = Arc::new(Engine {
        address,
        fingerprint,
        primary,
        workspaces: Mutex::new(workspaces),
        registration: Mutex::new(()),
        stopping,
        work: Mutex::new(0),
        last_request: Mutex::new(Instant::now()),
    });
    {
        let mut out = io::stdout().lock();
        writeln!(out, "{}", endpoint(address))?;
        out.flush()?;
    }
    let monitor = idle.map(|idle| {
        let engine = Arc::clone(&engine);
        thread::spawn(move || {
            while !engine.stopping.load(Ordering::Acquire) {
                let (running, pending, _) = engine.activity();
                let active = pending > 0
                    || running.values().any(|&n| n > 0)
                    || *engine.work.lock().unwrap() > 0;
                let mut last = engine.last_request.lock().unwrap();
                if active {
                    *last = Instant::now();
                }
                let due = last.elapsed() >= idle;
                drop(last);
                if due {
                    engine.try_stop(Some(idle));
                }
                thread::sleep(Duration::from_millis(100));
            }
        })
    });
    let result = accept(&listener, &engine);
    engine.stopping.store(true, Ordering::Release);
    drop(listener);
    if let Some(monitor) = monitor {
        let _ = monitor.join();
    }
    result.map_err(Into::into)
}

fn retry_accept(error: &io::Error) -> bool {
    if matches!(
        error.kind(),
        io::ErrorKind::WouldBlock
            | io::ErrorKind::Interrupted
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
    ) {
        return true;
    }
    #[cfg(unix)]
    if matches!(
        error.raw_os_error(),
        Some(nix::libc::EMFILE | nix::libc::ENFILE | nix::libc::ENOBUFS | nix::libc::ENOMEM)
    ) {
        return true;
    }
    #[cfg(windows)]
    if matches!(error.raw_os_error(), Some(10024 | 10054 | 10055)) {
        // WSAEMFILE, WSAECONNRESET ou WSAENOBUFS.
        return true;
    }
    false
}

fn accept(listener: &TcpListener, engine: &Arc<Engine>) -> io::Result<()> {
    const MAX_CONNECTIONS: usize = 64;
    let mut workers: Vec<thread::JoinHandle<()>> = Vec::new();
    let mut rejected: Vec<(TcpStream, Instant)> = Vec::new();
    let result = loop {
        workers.retain(|worker| !worker.is_finished());
        rejected.retain_mut(|(stream, deadline)| {
            if Instant::now() >= *deadline {
                return false;
            }
            match stream.read(&mut [0; 4096]) {
                Ok(n) => n != 0,
                Err(error) => matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ),
            }
        });
        if engine.stopping.load(Ordering::Acquire) {
            break Ok(());
        }
        match listener.accept() {
            Ok((mut stream, _)) if workers.len() >= MAX_CONNECTIONS => {
                if stream.set_nonblocking(true).is_ok() {
                    let mut prefix = [0; 5];
                    let head_only =
                        matches!(stream.peek(&mut prefix), Ok(5)) && &prefix == b"HEAD ";
                    let result = http::send(
                        &mut stream,
                        http::Response::error(503, "too_many_connections"),
                        Duration::from_millis(20),
                        head_only,
                    );
                    if result.is_ok() {
                        if rejected.len() == MAX_CONNECTIONS {
                            rejected.remove(0);
                        }
                        rejected.push((stream, Instant::now() + Duration::from_millis(500)));
                    }
                }
            }
            Ok((mut stream, _)) => {
                #[cfg(windows)]
                {
                    use std::os::windows::io::AsRawSocket;
                    use windows_sys::Win32::Foundation::{
                        HANDLE_FLAG_INHERIT, SetHandleInformation,
                    };

                    // SAFETY: o socket pertence a esta thread e permanece aberto durante a chamada.
                    let ok = unsafe {
                        SetHandleInformation(stream.as_raw_socket() as _, HANDLE_FLAG_INHERIT, 0)
                    };
                    if ok == 0 {
                        continue;
                    }
                }
                let engine = Arc::clone(engine);
                if let Ok(worker) = thread::Builder::new().spawn(move || {
                    let _ = stream.set_nonblocking(false);
                    let request = http::read(&mut stream, engine.address.port(), &engine.stopping);
                    if let Ok(request) = request {
                        {
                            let mut last = engine.last_request.lock().unwrap();
                            if engine.stopping.load(Ordering::Acquire) {
                                return;
                            }
                            *last = Instant::now();
                        }
                        let response = engine.route(&request);
                        let _ = http::send(
                            &mut stream,
                            response,
                            Duration::from_secs(30),
                            request.method == "HEAD",
                        );
                    } else if let Err((response, head_only)) = request {
                        let _ =
                            http::send(&mut stream, response, Duration::from_secs(1), head_only);
                        http::drain_rejected(&mut stream);
                    }
                }) {
                    workers.push(worker);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
            Err(error) if retry_accept(&error) => thread::sleep(Duration::from_millis(10)),
            Err(error) => break Err(error),
        }
    };
    engine.stopping.store(true, Ordering::Release);
    for worker in workers {
        let _ = worker.join();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_retries_transient_errors_only() {
        for kind in [
            io::ErrorKind::WouldBlock,
            io::ErrorKind::Interrupted,
            io::ErrorKind::ConnectionAborted,
            io::ErrorKind::ConnectionReset,
        ] {
            assert!(retry_accept(&kind.into()), "{kind:?}");
        }
        #[cfg(unix)]
        let exhausted = [
            nix::libc::EMFILE,
            nix::libc::ENFILE,
            nix::libc::ENOBUFS,
            nix::libc::ENOMEM,
        ];
        #[cfg(windows)]
        let exhausted = [10024, 10055]; // WSAEMFILE e WSAENOBUFS
        for code in exhausted {
            assert!(retry_accept(&io::Error::from_raw_os_error(code)), "{code}");
        }
        assert!(!retry_accept(&io::ErrorKind::InvalidInput.into()));
        assert!(!retry_accept(&io::ErrorKind::PermissionDenied.into()));
    }
}
