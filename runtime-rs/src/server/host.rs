//! Registro de projetos, posse dos arquivos e autenticação do Engine Server.

use super::private_file;
use crate::repository::workspace_id;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

const WORKSPACE_FILE: &str = "engine-server.json";
const CONTROL_FILE: &str = "engine-server-control.json";
const QUEUE_FILE: &str = "engine-server-queue.json";
const LOCK_FILE: &str = "engine-server.lock";

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct QueueOwner {
    pub manages_queue: bool,
    pub projects: Vec<PathBuf>,
    pub global_limit: Option<usize>,
}

pub(super) fn publish_queue(root: &Path, owner: &QueueOwner) -> io::Result<()> {
    private_file::publish(
        &root.join(".orchestrator/runtime").join(QUEUE_FILE),
        &serde_json::to_vec(owner)?,
    )
}

pub(super) fn remove_queue(root: &Path) {
    let _ = fs::remove_file(root.join(".orchestrator/runtime").join(QUEUE_FILE));
}

pub(crate) fn queue_owner(root: &Path) -> Option<QueueOwner> {
    let directory = root.join(".orchestrator/runtime");
    let mut owner: QueueOwner =
        serde_json::from_value(metadata(&directory.join(QUEUE_FILE)).ok()??).ok()?;
    owner.manages_queue &= File::open(directory.join(LOCK_FILE))
        .is_ok_and(|file| matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)));
    Some(owner)
}
const PROBE_LIMIT: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub(super) enum RegistrationError {
    InUse(Option<SocketAddr>),
    Storage(io::Error),
}

impl From<io::Error> for RegistrationError {
    fn from(error: io::Error) -> Self {
        Self::Storage(error)
    }
}

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

pub(super) fn endpoint(address: SocketAddr) -> String {
    format!("http://{address}")
}

fn address(value: &Value) -> Option<SocketAddr> {
    let addr: SocketAddr = value["endpoint"]
        .as_str()?
        .strip_prefix("http://")?
        .parse()
        .ok()?;
    (addr.ip() == Ipv4Addr::LOCALHOST && addr.port() != 0).then_some(addr)
}

fn metadata(path: &Path) -> io::Result<Option<Value>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(128 * 1024).read_to_end(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes).ok())
}

/// A trava é a autoridade entre instâncias Rust. A sonda reconhece um servidor Python,
/// que não usa a trava. Se a sonda for inconclusiva, só um PID comprovadamente
/// encerrado autoriza substituir a publicação.
fn probe(addr: SocketAddr, token: &str, id: &str) -> io::Result<bool> {
    let deadline = Instant::now() + PROBE_LIMIT;
    let mut stream = match TcpStream::connect_timeout(&addr, PROBE_LIMIT) {
        Ok(stream) => stream,
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => return Ok(false),
        Err(error) => return Err(error),
    };
    stream.set_write_timeout(Some(PROBE_LIMIT))?;
    write!(
        stream,
        "GET /v1/workspaces HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAuthorization: Bearer {token}\r\nX-Orchestrator-Workspace: {id}\r\n\r\n"
    )?;
    let mut response = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || response.len() >= 128 * 1024 {
            return Err(io::ErrorKind::TimedOut.into());
        }
        stream.set_read_timeout(Some(left))?;
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        response.extend_from_slice(&chunk[..n]);
    }
    let separator = response
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .ok_or(io::ErrorKind::InvalidData)?;
    let status = std::str::from_utf8(&response[..separator])
        .map_err(io::Error::other)?
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or(io::ErrorKind::InvalidData)?;
    if status != 200 {
        return Ok(false);
    }
    let body: Value = serde_json::from_slice(&response[separator + 4..])?;
    Ok(body["workspaces"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["id"].as_str() == Some(id))))
}

fn owner_gone(previous: &Value) -> bool {
    previous["pid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|&pid| pid != 0)
        .is_some_and(process_gone)
}

#[cfg(unix)]
fn process_gone(pid: u32) -> bool {
    use nix::{errno::Errno, sys::signal::kill, unistd::Pid};

    i32::try_from(pid).is_ok_and(|pid| kill(Pid::from_raw(pid), None) == Err(Errno::ESRCH))
}

#[cfg(windows)]
fn process_gone(pid: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, STILL_ACTIVE},
        System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };

    // SAFETY: PID is nonzero, the output pointer is valid for a DWORD, and a
    // successfully opened process handle is closed exactly once.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            // Access denied and other inconclusive failures preserve the file.
            return GetLastError() == ERROR_INVALID_PARAMETER;
        }
        let mut code = 0;
        let queried = GetExitCodeProcess(handle, &mut code) != 0;
        CloseHandle(handle);
        queried && code != STILL_ACTIVE as u32
    }
}

pub(super) struct ReservedWorkspace {
    pub id: String,
    root: PathBuf,
    directory: PathBuf,
    lock: File,
}

impl ReservedWorkspace {
    pub fn acquire(root: PathBuf) -> Result<Self, RegistrationError> {
        let id = workspace_id(&root.to_string_lossy());
        let directory = root.join(".orchestrator/runtime");
        fs::create_dir_all(&directory)?;
        let published = directory.join(WORKSPACE_FILE);
        let mut lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join(LOCK_FILE))?;
        let deadline = Instant::now() + PROBE_LIMIT;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::Error(error)) => return Err(error.into()),
                Err(TryLockError::WouldBlock) => {
                    let addr = metadata(&published)
                        .ok()
                        .flatten()
                        .as_ref()
                        .and_then(address);
                    if Instant::now() >= deadline {
                        return Err(RegistrationError::InUse(addr));
                    }
                    thread::sleep(Duration::from_millis(25));
                }
            }
        }
        // Uma publicação Rust identificada pela trava não precisa de sonda:
        // se conseguimos adquirir a trava, seu dono já não está atendendo.
        let mut previous_digest = [0; 32];
        let has_previous_digest = lock.read_exact(&mut previous_digest).is_ok();
        if let Some(previous) = metadata(&published)?
            && let Some(addr) = address(&previous)
            && let Some(token) = previous["token"].as_str().filter(|token| {
                !token.is_empty()
                    && token.len() <= 256
                    && token
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
            && previous["workspace_id"].as_str() == Some(&id)
            && !(has_previous_digest && bool::from(previous_digest.ct_eq(&digest(token))))
            && !id.chars().any(char::is_control)
            && match probe(addr, token, &id) {
                Ok(live) => live,
                Err(_) => !owner_gone(&previous),
            }
        {
            return Err(RegistrationError::InUse(Some(addr)));
        }
        for name in [WORKSPACE_FILE, CONTROL_FILE, QUEUE_FILE] {
            match fs::remove_file(directory.join(name)) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        }
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if [
                "engine-server.",
                "engine-server-control.",
                "engine-server-queue.",
            ]
            .iter()
            .any(|prefix| {
                name.strip_prefix(prefix)
                    .and_then(|rest| rest.strip_suffix(".tmp"))
                    .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
            }) {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(Self {
            id,
            root,
            directory,
            lock,
        })
    }

    pub fn publish(mut self, addr: SocketAddr, primary: bool) -> io::Result<Workspace> {
        let timestamp = crate::models::now_iso();
        let record = json!({
            "id": self.id,
            "path": self.root,
            "name": self.root.file_name().map(|name| name.to_string_lossy()),
            "created_at": timestamp,
            "updated_at": timestamp,
            "metadata": {},
        });
        use std::io::Seek;

        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        self.lock.rewind()?;
        self.lock.write_all(&digest(&token))?;
        self.lock.set_len(32)?;
        self.lock.sync_all()?;
        let control = if primary {
            Some(Credential::publish(
                self.directory.join(CONTROL_FILE),
                json!({
                    "scope": "daemon-control",
                    "pid": std::process::id(),
                    "endpoint": endpoint(addr),
                }),
            )?)
        } else {
            None
        };
        let credentials = Credential::publish_with_token(
            self.directory.join(WORKSPACE_FILE),
            json!({
                "scope": "workspace",
                "workspace_id": self.id,
                "workspace_path": self.root,
                "pid": std::process::id(),
                "endpoint": endpoint(addr),
            }),
            token,
        )?;
        Ok(Workspace {
            id: self.id,
            root: self.root,
            record,
            credentials,
            control,
            _lock: self.lock,
        })
    }
}

pub(super) struct Credential {
    pub path: PathBuf,
    digest: [u8; 32],
}

impl Credential {
    fn publish(path: PathBuf, record: Value) -> io::Result<Self> {
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        Self::publish_with_token(path, record, token)
    }

    fn publish_with_token(path: PathBuf, mut record: Value, token: String) -> io::Result<Self> {
        let digest = digest(&token);
        record["token"] = token.into();
        private_file::publish(&path, &serde_json::to_vec(&record)?)?;
        Ok(Self { path, digest })
    }

    pub fn matches(&self, candidate: &str) -> bool {
        bool::from(self.digest.ct_eq(&digest(candidate)))
    }
}

impl Drop for Credential {
    fn drop(&mut self) {
        if let Ok(Some(record)) = metadata(&self.path)
            && record["token"]
                .as_str()
                .is_some_and(|token| self.matches(token))
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(super) struct Workspace {
    pub id: String,
    pub root: PathBuf,
    pub record: Value,
    pub credentials: Credential,
    pub control: Option<Credential>,
    // Os arquivos de credenciais são removidos antes de liberar a trava.
    _lock: File,
}

impl Workspace {
    pub fn registration(&self) -> Value {
        json!({"workspace": self.record, "token_file": self.credentials.path})
    }
}
