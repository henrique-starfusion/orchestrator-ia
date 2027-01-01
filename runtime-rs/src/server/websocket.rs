//! Replay e transmissão ao vivo pelo mesmo cursor durável do workspace.

use super::host::Workspace;
use crate::{ai_host::AiHost, redact, repository::Repository, workspace::database_path};
use std::{
    io::{self, Read, Write},
    net::{Shutdown, TcpStream},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use tungstenite::{
    Error, Message, WebSocket,
    protocol::{CloseFrame, Role, WebSocketConfig, frame::coding::CloseCode},
};

const POLL: Duration = Duration::from_millis(100);
const WRITE: Duration = Duration::from_secs(10);
const CLOSE: Duration = Duration::from_millis(500);
const PING: Duration = Duration::from_secs(10);
const PONG: Duration = Duration::from_secs(20);
const INBOUND: usize = 64 * 1024;

struct Wire<'a> {
    socket: TcpStream,
    stopping: &'a AtomicBool,
    deadline: Instant,
    closing: bool,
    read_left: usize,
}

impl Read for Wire<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let max = bytes.len().min(self.read_left);
        if max == 0 && !bytes.is_empty() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let n = self.socket.read(&mut bytes[..max])?;
        self.read_left -= n;
        Ok(n)
    }
}

impl Write for Wire<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        loop {
            if Instant::now() >= self.deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if !self.closing && self.stopping.load(Ordering::Acquire) {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            match self.socket.write(&bytes[..bytes.len().min(INBOUND)]) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
                result => return result,
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

struct Session<'a> {
    ws: WebSocket<Wire<'a>>,
    next_ping: Instant,
    pending: Option<([u8; 16], Instant)>,
}

impl Session<'_> {
    fn send(&mut self, message: Message) -> Result<(), Error> {
        self.ws.get_mut().deadline = Instant::now() + WRITE;
        self.ws.send(message)
    }

    fn tick(&mut self) -> Result<bool, Error> {
        let wire = self.ws.get_mut();
        if wire.stopping.load(Ordering::Acquire) {
            return Ok(false);
        }
        wire.deadline = Instant::now() + WRITE;
        wire.read_left = INBOUND;
        for _ in 0..8 {
            match self.ws.read() {
                Ok(Message::Close(_)) => {
                    self.ws.get_mut().deadline = Instant::now() + CLOSE;
                    let _ = self.ws.flush();
                    return Ok(false);
                }
                Ok(Message::Ping(_)) => self.ws.flush()?,
                Ok(Message::Pong(payload)) => {
                    if self
                        .pending
                        .is_some_and(|(nonce, _)| payload.as_ref() == nonce)
                    {
                        self.pending = None;
                        self.next_ping = Instant::now() + PING;
                    }
                }
                Ok(_) => (),
                Err(Error::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        let now = Instant::now();
        if let Some((_, deadline)) = self.pending {
            if now >= deadline {
                return Err(Error::Io(io::ErrorKind::TimedOut.into()));
            }
        } else if now >= self.next_ping {
            let nonce = *uuid::Uuid::new_v4().as_bytes();
            self.send(Message::Ping(nonce.to_vec().into()))?;
            self.pending = Some((nonce, Instant::now() + PONG));
        }
        Ok(true)
    }

    fn run(&mut self, project: &Workspace, mut cursor: i64) -> Option<CloseCode> {
        let path = database_path(&project.root);
        let mut repo = None;
        loop {
            if !self.tick_or_close()? {
                return None;
            }
            if repo.is_none() {
                repo = match Repository::open_event_reader(&path) {
                    Ok(repo) => repo,
                    Err(error) if error.is_busy() => {
                        thread::sleep(POLL);
                        continue;
                    }
                    Err(_) => return Some(CloseCode::Error),
                };
            }
            let events = match repo
                .as_ref()
                .map(|repo| repo.workspace_events(&project.id, cursor))
            {
                Some(Ok(events)) => events,
                None => Vec::new(),
                Some(Err(error)) if error.is_busy() => {
                    thread::sleep(POLL);
                    continue;
                }
                Some(Err(_)) => return Some(CloseCode::Error),
            };
            let full = events.len() == 500;
            if !events.is_empty() {
                let host = AiHost::from_env().ok();
                for event in events {
                    if !self.tick_or_close()? {
                        return None;
                    }
                    let Ok(mut value) = serde_json::to_value(&event) else {
                        return Some(CloseCode::Error);
                    };
                    redact::value(&mut value, host.as_ref().map(AiHost::token));
                    if self.send(Message::Text(value.to_string().into())).is_err() {
                        return None;
                    }
                    cursor = event.sequence;
                }
            }
            if !full {
                thread::sleep(POLL);
            }
        }
    }

    fn tick_or_close(&mut self) -> Option<bool> {
        match self.tick() {
            Ok(keep) => Some(keep),
            Err(Error::Capacity(_)) => {
                self.close(CloseCode::Size);
                None
            }
            Err(_) => None,
        }
    }

    fn close(&mut self, code: CloseCode) {
        let wire = self.ws.get_mut();
        wire.closing = true;
        wire.deadline = Instant::now() + CLOSE;
        let _ = self.ws.close(Some(CloseFrame {
            code,
            reason: "".into(),
        }));
    }
}

pub(super) fn serve(
    socket: TcpStream,
    rest: Vec<u8>,
    project: &Workspace,
    since: i64,
    accept: &str,
    stopping: &AtomicBool,
) {
    if socket.set_nonblocking(true).is_err() {
        return;
    }
    let mut wire = Wire {
        socket,
        stopping,
        deadline: Instant::now() + WRITE,
        closing: false,
        read_left: INBOUND,
    };
    if write!(wire, "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\n\r\n").is_err() {
        return;
    }
    let config = WebSocketConfig::default()
        .read_buffer_size(8192)
        .write_buffer_size(0)
        .max_message_size(Some(INBOUND))
        .max_frame_size(Some(INBOUND));
    let mut session = Session {
        ws: WebSocket::from_partially_read(wire, rest, Role::Server, Some(config)),
        next_ping: Instant::now() + PING,
        pending: None,
    };
    let code = session.run(project, since);
    if stopping.load(Ordering::Acquire) {
        session.close(CloseCode::Away);
    } else if let Some(code) = code {
        session.close(code);
    }
    let socket = &mut session.ws.get_mut().socket;
    let _ = socket.shutdown(Shutdown::Write);
    let deadline = Instant::now() + POLL;
    let mut bytes = [0; 4096];
    while Instant::now() < deadline {
        match socket.read(&mut bytes) {
            Ok(0) => break,
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, TcpListener};

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        server.set_nonblocking(true).unwrap();
        (server, client)
    }

    #[test]
    fn write_times_out_when_peer_does_not_read() {
        let (socket, _client) = pair();
        let stopping = AtomicBool::new(false);
        let mut wire = Wire {
            socket,
            stopping: &stopping,
            deadline: Instant::now() + Duration::from_millis(250),
            closing: false,
            read_left: INBOUND,
        };
        let chunk = [0; INBOUND];
        loop {
            match wire.write_all(&chunk) {
                Ok(()) => (),
                Err(error) => {
                    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
                    break;
                }
            }
        }
    }

    #[test]
    fn shutdown_interrupts_normal_writes_but_allows_close() {
        let (socket, mut client) = pair();
        client
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let stopping = AtomicBool::new(true);
        let wire = Wire {
            socket,
            stopping: &stopping,
            deadline: Instant::now() + WRITE,
            closing: false,
            read_left: INBOUND,
        };
        let mut session = Session {
            ws: WebSocket::from_raw_socket(wire, Role::Server, None),
            next_ping: Instant::now() + PING,
            pending: None,
        };
        let error = session.ws.get_mut().write(b"event").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
        session.close(CloseCode::Away);
        let mut client = WebSocket::from_raw_socket(&mut client, Role::Client, None);
        assert!(
            matches!(client.read().unwrap(), Message::Close(Some(frame)) if frame.code == CloseCode::Away)
        );
    }
}
