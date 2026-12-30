//! Servidor HTTP local de consulta do runtime.

mod host;
mod http;
mod private_file;
mod routes;

use crate::{
    Error, Result, handshake::binary_fingerprint, policies::Policies, repository::workspace_id,
    workspace::resolve_project,
};
use host::{RegistrationError, ReservedWorkspace, Workspace, endpoint};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener},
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
    last_request: Mutex<Instant>,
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
                let started = Instant::now();
                let active = engine.running().values().any(|&n| n > 0);
                let mut last = engine.last_request.lock().unwrap();
                if active {
                    *last = Instant::now();
                } else if started.saturating_duration_since(*last) >= idle {
                    engine.stopping.store(true, Ordering::Release);
                }
                drop(last);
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
        Some(nix::libc::EMFILE | nix::libc::ENFILE)
    ) {
        return true;
    }
    #[cfg(windows)]
    if matches!(error.raw_os_error(), Some(10024 | 10054)) {
        // WSAEMFILE or WSAECONNRESET.
        return true;
    }
    false
}

fn accept(listener: &TcpListener, engine: &Arc<Engine>) -> io::Result<()> {
    const MAX_CONNECTIONS: usize = 64;
    let mut workers: Vec<thread::JoinHandle<()>> = Vec::new();
    let result = loop {
        workers.retain(|worker| !worker.is_finished());
        if engine.stopping.load(Ordering::Acquire) {
            break Ok(());
        }
        match listener.accept() {
            Ok((stream, _)) if workers.len() >= MAX_CONNECTIONS => drop(stream),
            Ok((mut stream, _)) => {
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
                    } else if let Err(response) = request
                        && !engine.stopping.load(Ordering::Acquire)
                    {
                        let _ = http::send(&mut stream, response, Duration::from_secs(1), false);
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
        let exhausted = [nix::libc::EMFILE, nix::libc::ENFILE];
        #[cfg(windows)]
        let exhausted = [10024]; // WSAEMFILE
        for code in exhausted {
            assert!(retry_accept(&io::Error::from_raw_os_error(code)), "{code}");
        }
        assert!(!retry_accept(&io::ErrorKind::InvalidInput.into()));
        assert!(!retry_accept(&io::ErrorKind::PermissionDenied.into()));
    }
}
