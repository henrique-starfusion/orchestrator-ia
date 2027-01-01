//! Servidor HTTP local do runtime.

mod host;
mod http;
mod private_file;
mod routes;
mod scheduler;
mod tasks;
mod websocket;

pub(crate) use host::queue_owner;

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
        atomic::{AtomicBool, AtomicUsize, Ordering},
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
    global_limit: usize,
    scheduler: scheduler::Scheduler,
    activity_cache: Mutex<BTreeMap<String, (usize, usize, usize)>>,
    queue_publication: Mutex<Option<(bool, Vec<std::path::PathBuf>)>>,
    websockets: AtomicUsize,
    last_request: Mutex<Instant>,
}

enum Stop {
    Active,
    Stopping { queued: usize },
}

struct IdleClock {
    interval: Duration,
    next: Instant,
}

impl IdleClock {
    fn new(idle: Duration, now: Instant) -> Self {
        Self {
            interval: (idle / 10).clamp(Duration::from_millis(100), Duration::from_secs(5)),
            next: now,
        }
    }

    fn sample(&mut self, now: Instant) -> bool {
        if now < self.next {
            return false;
        }
        self.next = now + self.interval;
        true
    }

    fn expired(&self, now: Instant, last: Instant, idle: Duration) -> bool {
        now.saturating_duration_since(last) >= idle.saturating_add(self.interval)
    }
}

struct Work<'a>(&'a Mutex<usize>);

impl Drop for Work<'_> {
    fn drop(&mut self) {
        *self.0.lock().unwrap() -= 1;
    }
}

struct WebSocketSlot<'a>(&'a Engine);

impl Drop for WebSocketSlot<'_> {
    fn drop(&mut self) {
        let mut last = self.0.last_request.lock().unwrap();
        *last = Instant::now();
        self.0.websockets.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Engine {
    fn publish_queue(&self, manages_queue: bool) -> bool {
        let mut publication = self.queue_publication.lock().unwrap();
        let manages_queue = manages_queue && !self.stopping.load(Ordering::Acquire);
        let projects: Vec<_> = self
            .workspaces
            .lock()
            .unwrap()
            .values()
            .map(|workspace| workspace.root.clone())
            .collect();
        if publication
            .as_ref()
            .is_some_and(|(enabled, roots)| *enabled == manages_queue && *roots == projects)
        {
            return true;
        }
        let owner = host::QueueOwner {
            manages_queue,
            projects,
            global_limit: Some(self.global_limit),
        };
        for root in &owner.projects {
            if host::publish_queue(root, &owner).is_err() {
                for root in &owner.projects {
                    host::remove_queue(root);
                }
                *publication = None;
                return false;
            }
        }
        *publication = Some((manages_queue, owner.projects));
        true
    }

    fn websocket_slot(&self) -> std::result::Result<WebSocketSlot<'_>, http::Response> {
        let _last = self.last_request.lock().unwrap();
        if self.stopping.load(Ordering::Acquire) {
            return Err(http::Response::error(503, "shutting_down"));
        }
        // Admission and release both hold last_request, so this check and increment are serialized.
        if self.websockets.load(Ordering::Acquire) >= 16 {
            return Err(http::Response::error(503, "too_many_websockets"));
        }
        self.websockets.fetch_add(1, Ordering::AcqRel);
        Ok(WebSocketSlot(self))
    }

    fn begin_work(&self) -> Option<Work<'_>> {
        let mut work = self.work.lock().unwrap();
        if self.stopping.load(Ordering::Acquire) {
            return None;
        }
        *work += 1;
        Some(Work(&self.work))
    }

    fn try_stop(&self, idle: Option<Duration>) -> Stop {
        self.scheduler.try_stop(self, idle)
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
    let policies = Policies::load(&roots[0])
        .map_err(|_| Error::Usage("políticas do workspace inicial inválidas".into()))?;
    let idle = policies.engine_server_idle_timeout_seconds;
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
        global_limit: policies.engine_server_global_max_parallel_tasks,
        scheduler: scheduler::Scheduler::default(),
        activity_cache: Mutex::new(BTreeMap::new()),
        queue_publication: Mutex::new(None),
        websockets: AtomicUsize::new(0),
        last_request: Mutex::new(Instant::now()),
    });
    {
        let mut out = io::stdout().lock();
        writeln!(out, "{}", endpoint(address))?;
        out.flush()?;
    }
    if !engine.publish_queue(crate::ai_host::AiHost::from_env().is_ok()) {
        return Err(Error::Workspace(
            "não foi possível publicar a posse da fila".into(),
        ));
    }
    let dispatcher = {
        let engine = Arc::clone(&engine);
        thread::spawn(move || engine.scheduler.run(&engine))
    };
    let monitor = idle.map(|idle| {
        let engine = Arc::clone(&engine);
        thread::spawn(move || {
            let mut clock = IdleClock::new(idle, Instant::now());
            while !engine.stopping.load(Ordering::Acquire) {
                let now = Instant::now();
                let work = *engine.work.lock().unwrap() > 0;
                let sample = clock.sample(now);
                let active = work
                    || engine.websockets.load(Ordering::Acquire) != 0
                    || (sample && engine.activity().has_work());
                let mut last = engine.last_request.lock().unwrap();
                if active {
                    *last = Instant::now();
                }
                let due = sample && clock.expired(now, *last, idle);
                drop(last);
                if due {
                    engine.try_stop(Some(idle.saturating_add(clock.interval)));
                }
                thread::sleep(Duration::from_millis(100));
            }
        })
    });
    let result = accept(&listener, &engine);
    engine.stopping.store(true, Ordering::Release);
    engine.scheduler.wake();
    let _ = dispatcher.join();
    engine.publish_queue(false);
    drop(listener);
    if let Some(monitor) = monitor {
        let _ = monitor.join();
    }
    engine.scheduler.handoff_on_exit(&engine);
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

#[cfg(test)]
#[test]
fn accept_tolerates_transient_unknown_errors_but_stops_on_persistent_errors() {
    use std::cell::Cell;

    #[derive(Clone, Copy)]
    enum Attempt {
        Unknown,
        Interrupted,
        Idle,
        Connected,
    }
    use Attempt::*;

    let exercise = |attempts: &[Attempt], stop_after: Option<usize>| {
        let origin = Instant::now();
        let steps = Cell::new(0);
        let mut warnings = Vec::new();
        let result = accept_loop(
            || stop_after == Some(steps.get()),
            || {
                let index = steps.get();
                steps.set(index + 1);
                match attempts[index] {
                    Unknown => Err(io::Error::other("erro de accept simulado")),
                    Interrupted => Err(io::ErrorKind::Interrupted.into()),
                    Idle => Err(io::ErrorKind::WouldBlock.into()),
                    Connected => Ok(()),
                }
            },
            || origin + Duration::from_secs(steps.get() as u64),
            || {},
            |error| warnings.push(error.to_string()),
        );
        (result, warnings)
    };

    let (result, warnings) = exercise(&[Unknown, Idle, Unknown, Connected, Unknown, Idle], Some(6));
    assert!(result.is_ok());
    assert_eq!(warnings.len(), 3);

    let tolerated = [
        Unknown,
        Interrupted,
        Interrupted,
        Interrupted,
        Interrupted,
        Interrupted,
        Interrupted,
        Interrupted,
    ];
    let (result, warnings) = exercise(&tolerated, Some(tolerated.len()));
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(warnings.len(), 1);

    let mut recurring = tolerated.to_vec();
    recurring.push(Unknown);
    let (result, warnings) = exercise(&recurring, None);
    assert_eq!(result.unwrap_err().to_string(), "erro de accept simulado");
    assert_eq!(warnings.len(), 1);

    let (result, warnings) = exercise(
        &[Unknown, Interrupted, Unknown, Unknown, Unknown, Unknown],
        None,
    );
    assert_eq!(result.unwrap_err().to_string(), "erro de accept simulado");
    assert_eq!(warnings.len(), 1);

    let (result, warnings) = exercise(&[Unknown, Unknown], Some(2));
    assert!(result.is_ok());
    assert_eq!(warnings.len(), 1);
}

fn accept_loop(
    stopping: impl Fn() -> bool,
    mut attempt: impl FnMut() -> io::Result<()>,
    now: impl Fn() -> Instant,
    pause: impl Fn(),
    mut warn: impl FnMut(&io::Error),
) -> io::Result<()> {
    let mut failing_since = None;
    while !stopping() {
        match attempt() {
            Ok(()) => failing_since = None,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                failing_since = None;
                pause();
            }
            Err(error) => {
                if stopping() {
                    return Ok(());
                }
                if retry_accept(&error) {
                    if error.kind() != io::ErrorKind::Interrupted || failing_since.is_some() {
                        pause();
                    }
                    continue;
                }
                let time = now();
                if let Some(start) = failing_since {
                    if time - start >= Duration::from_secs(5) {
                        return Err(error);
                    }
                } else {
                    failing_since = Some(time);
                    warn(&error);
                }
                pause();
            }
        }
    }
    Ok(())
}

fn accept_warning(error: &io::Error) -> String {
    format!(
        "accept: erro inesperado (código do sistema {:?}); tentando novamente: {error}",
        error.raw_os_error()
    )
}

#[test]
fn accept_warning_uses_accented_portuguese() {
    assert!(accept_warning(&io::Error::other("simulado")).contains("código do sistema"));
}

fn accept(listener: &TcpListener, engine: &Arc<Engine>) -> io::Result<()> {
    const MAX_CONNECTIONS: usize = 64;
    let mut workers: Vec<thread::JoinHandle<()>> = Vec::new();
    let mut rejected: Vec<(TcpStream, Instant)> = Vec::new();
    let result = accept_loop(
        || engine.stopping.load(Ordering::Acquire),
        || {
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
            match listener.accept()? {
                (mut stream, _)
                    if workers
                        .len()
                        .saturating_sub(engine.websockets.load(Ordering::Acquire))
                        >= MAX_CONNECTIONS =>
                {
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
                (stream, _) => {
                    #[cfg(windows)]
                    {
                        use std::os::windows::io::AsRawSocket;
                        use windows_sys::Win32::Foundation::{
                            HANDLE_FLAG_INHERIT, SetHandleInformation,
                        };

                        // SAFETY: o socket pertence a esta thread e permanece aberto durante a chamada.
                        let ok = unsafe {
                            SetHandleInformation(
                                stream.as_raw_socket() as _,
                                HANDLE_FLAG_INHERIT,
                                0,
                            )
                        };
                        if ok == 0 {
                            return Ok(());
                        }
                    }
                    let engine = Arc::clone(engine);
                    if let Ok(worker) = thread::Builder::new().spawn(move || {
                        serve_connection(stream, &engine);
                    }) {
                        workers.push(worker);
                    }
                }
            }
            Ok(())
        },
        Instant::now,
        || thread::sleep(Duration::from_millis(10)),
        |error| {
            let _ = writeln!(io::stderr().lock(), "{}", accept_warning(error));
        },
    );
    engine.stopping.store(true, Ordering::Release);
    for worker in workers {
        let _ = worker.join();
    }
    result
}

fn serve_connection(mut stream: TcpStream, engine: &Engine) {
    let reject = |stream: &mut TcpStream, response, head_only| {
        let _ = http::send(stream, response, Duration::from_secs(1), head_only);
        http::drain_rejected(stream);
    };
    let _ = stream.set_nonblocking(false);
    let request = match http::read(&mut stream, engine.address.port(), &engine.stopping) {
        Ok(request) => request,
        Err((response, head_only)) => return reject(&mut stream, response, head_only),
    };
    {
        let mut last = engine.last_request.lock().unwrap();
        if engine.stopping.load(Ordering::Acquire) {
            return reject(
                &mut stream,
                http::Response::error(503, "shutting_down"),
                request.method == "HEAD",
            );
        }
        *last = Instant::now();
    }
    if request.is_websocket_upgrade() {
        let (project, since, accept) = match engine.websocket_request(&request) {
            Ok(upgrade) => upgrade,
            Err(response) => return reject(&mut stream, response, false),
        };
        let _slot = match engine.websocket_slot() {
            Ok(slot) => slot,
            Err(response) => return reject(&mut stream, response, false),
        };
        websocket::serve(
            stream,
            request.rest,
            &project,
            since,
            &accept,
            &engine.stopping,
        );
    } else {
        let _ = http::send(
            &mut stream,
            engine.route(&request),
            Duration::from_secs(30),
            request.method == "HEAD",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_clock_samples_sparingly_and_keeps_margin_after_activity() {
        let start = Instant::now();
        let idle = Duration::from_secs(1800);
        let mut clock = IdleClock::new(idle, start);
        let samples = (0..=18_000)
            .filter(|step| clock.sample(start + Duration::from_millis(step * 100)))
            .count();
        assert_eq!(samples, 361);
        let last = start + Duration::from_secs(5);
        assert!(!clock.expired(last + idle, last, idle));
        assert!(clock.expired(last + idle + Duration::from_secs(5), last, idle));
    }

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
