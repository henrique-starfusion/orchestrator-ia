//! HTTP/1.x de uma requisição por conexão, com limites antes de despachar a rota.

use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    net::{Shutdown, TcpStream},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const HEADER_LIMIT: usize = 16 * 1024;
const BODY_LIMIT: usize = 64 * 1024;
const TASK_BODY_LIMIT: usize = 2 * 1024 * 1024;
const READ_LIMIT: Duration = Duration::from_secs(10);
const WRITE_LIMIT: Duration = Duration::from_secs(30);

pub(super) struct Request {
    pub method: String,
    pub target: String,
    pub version: u8,
    headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
    pub rest: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    pub fn header_has(&self, name: &str, token: &str) -> bool {
        self.header(name).is_some_and(|value| {
            value
                .split(',')
                .any(|part| part.trim().eq_ignore_ascii_case(token))
        })
    }

    pub fn is_websocket_upgrade(&self) -> bool {
        self.method == "GET"
            && self.target.split('?').next() == Some("/v1/events")
            && (self.header_has("upgrade", "websocket")
                || self.header("sec-websocket-key").is_some()
                || self.header("sec-websocket-version").is_some())
    }
}

pub(super) struct Response(pub u16, pub Value);

impl Response {
    pub fn error(status: u16, code: &str) -> Self {
        Self(status, json!({"error": code}))
    }
}

fn invalid() -> Response {
    Response::error(400, "invalid_request")
}

fn read_chunk(
    stream: &mut TcpStream,
    bytes: &mut [u8],
    deadline: Instant,
    stopping: Option<&AtomicBool>,
) -> Result<usize, Response> {
    loop {
        if stopping.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(Response::error(503, "shutting_down"));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Response::error(408, "request_timeout"));
        }
        let timeout = if stopping.is_some() {
            left.min(Duration::from_millis(100))
        } else {
            left
        };
        stream
            .set_read_timeout(Some(timeout))
            .map_err(|_| invalid())?;
        match stream.read(bytes) {
            Ok(0) => return Err(invalid()),
            Ok(n) => return Ok(n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(_) => return Err(invalid()),
        }
    }
}

fn host_allowed(host: &str, port: u16) -> bool {
    let Some((name, number)) = host.rsplit_once(':') else {
        return false;
    };
    (name == "127.0.0.1" || name.eq_ignore_ascii_case("localhost")) && number == port.to_string()
}

fn origin_allowed(origin: &str) -> bool {
    if let Some(id) = origin.strip_prefix("vscode-webview://") {
        return !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    }
    let Some(authority) = origin.strip_prefix("http://") else {
        return false;
    };
    let name = match authority.split_once(':') {
        Some((name, port))
            if !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit())
                && port.parse::<u16>().is_ok() =>
        {
            name
        }
        Some(_) => return false,
        None => authority,
    };
    name == "127.0.0.1" || name.eq_ignore_ascii_case("localhost")
}

pub(super) fn read(
    stream: &mut TcpStream,
    port: u16,
    stopping: &AtomicBool,
) -> Result<Request, (Response, bool)> {
    let mut bytes = Vec::with_capacity(4096);
    read_request(stream, port, stopping, &mut bytes)
        .map_err(|response| (response, bytes.starts_with(b"HEAD ")))
}

fn read_request(
    stream: &mut TcpStream,
    port: u16,
    stopping: &AtomicBool,
    bytes: &mut Vec<u8>,
) -> Result<Request, Response> {
    let deadline = Instant::now() + READ_LIMIT;
    let mut chunk = [0; 4096];
    let end = loop {
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut parsed = httparse::Request::new(&mut headers);
        match parsed.parse(bytes) {
            Ok(httparse::Status::Complete(end)) if end <= HEADER_LIMIT => break end,
            Ok(httparse::Status::Complete(_)) | Err(httparse::Error::TooManyHeaders) => {
                return Err(Response::error(431, "headers_too_large"));
            }
            Ok(httparse::Status::Partial) => (),
            Err(_) => return Err(invalid()),
        }
        let available = (HEADER_LIMIT - bytes.len()).min(chunk.len());
        if available == 0 {
            return Err(Response::error(431, "headers_too_large"));
        }
        let n = read_chunk(stream, &mut chunk[..available], deadline, Some(stopping))?;
        bytes.extend_from_slice(&chunk[..n]);
    };
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut parsed = httparse::Request::new(&mut headers);
    parsed.parse(bytes).map_err(|_| invalid())?;
    let mut request = Request {
        method: parsed.method.ok_or_else(invalid)?.to_owned(),
        target: parsed.path.ok_or_else(invalid)?.to_owned(),
        version: parsed.version.ok_or_else(invalid)?,
        headers: BTreeMap::new(),
        body: Vec::new(),
        rest: Vec::new(),
    };
    if !request.target.starts_with('/')
        || request.target.starts_with("//")
        || request.target.contains('#')
    {
        return Err(invalid());
    }
    for header in parsed.headers {
        let name = header.name.to_ascii_lowercase();
        if name == "transfer-encoding" || name == "expect" {
            return Err(invalid());
        }
        if !matches!(
            name.as_str(),
            "host"
                | "origin"
                | "authorization"
                | "x-orchestrator-workspace"
                | "x-orchestrator-control-token"
                | "content-length"
                | "content-type"
                | "upgrade"
                | "connection"
                | "sec-websocket-key"
                | "sec-websocket-version"
        ) {
            continue;
        }
        let value = std::str::from_utf8(header.value.trim_ascii()).map_err(|_| invalid())?;
        if let Some(previous) = request.headers.get_mut(&name) {
            if !matches!(name.as_str(), "upgrade" | "connection") {
                return Err(invalid());
            }
            previous.push(',');
            previous.push_str(value);
        } else {
            request.headers.insert(name, value.to_owned());
        }
    }
    if !request
        .header("host")
        .is_some_and(|host| host_allowed(host, port))
    {
        return Err(Response::error(403, "host_not_allowed"));
    }
    if request
        .header("origin")
        .is_some_and(|origin| !origin_allowed(origin))
    {
        return Err(Response::error(403, "origin_not_allowed"));
    }
    let length = if let Some(length) = request.header("content-length") {
        if length.is_empty() || !length.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid());
        }
        length.parse::<usize>().unwrap_or(usize::MAX)
    } else {
        0
    };
    let body_limit =
        if request.method == "POST" && request.target.split('?').next() == Some("/v1/tasks") {
            TASK_BODY_LIMIT
        } else {
            BODY_LIMIT
        };
    if length > body_limit {
        return Err(Response::error(413, "body_too_large"));
    }
    // Shutdown does not interpret the body; its control credential is checked by the route.
    if request.method == "POST"
        && request.target.split('?').next() != Some("/v1/shutdown")
        && !request.header("content-type").is_some_and(|kind| {
            kind.split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case("application/json")
        })
    {
        return Err(Response::error(415, "unsupported_media_type"));
    }
    if request.is_websocket_upgrade() {
        if length != 0 {
            return Err(invalid());
        }
        request.rest.extend_from_slice(&bytes[end..]);
        return Ok(request);
    }
    if bytes.len() - end > length {
        return Err(invalid());
    }
    request.body.extend_from_slice(&bytes[end..]);
    while request.body.len() < length {
        let available = (length - request.body.len()).min(chunk.len());
        let n = read_chunk(stream, &mut chunk[..available], deadline, Some(stopping))?;
        request.body.extend_from_slice(&chunk[..n]);
    }
    Ok(request)
}

pub(super) fn send(
    stream: &mut TcpStream,
    response: Response,
    budget: Duration,
    head_only: bool,
) -> io::Result<()> {
    let reason = match response.0 {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Entity",
        426 => "Upgrade Required",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    };
    let body = serde_json::to_vec(&response.1)?;
    let connection = if response.0 == 426 {
        "Connection: close, Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n"
    } else {
        "Connection: close\r\n"
    };
    let head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{connection}\r\n",
        response.0,
        body.len(),
    );
    let deadline = Instant::now() + budget.min(WRITE_LIMIT);
    let payload = if head_only { &[][..] } else { body.as_slice() };
    for mut bytes in [head.as_bytes(), payload] {
        while !bytes.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            stream.set_write_timeout(Some(left))?;
            match stream.write(bytes) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => bytes = &bytes[n..],
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }
    stream.shutdown(Shutdown::Write)
}

/// Evita que bytes não lidos convertam uma rejeição entregue em reset da conexão.
pub(super) fn drain_rejected(stream: &mut TcpStream) {
    let deadline = Instant::now() + Duration::from_millis(100);
    let mut remaining = TASK_BODY_LIMIT;
    let mut bytes = [0; 4096];
    while remaining > 0 {
        let count = remaining.min(bytes.len());
        match read_chunk(stream, &mut bytes[..count], deadline, None) {
            Ok(n) => remaining -= n,
            Err(_) => break,
        }
    }
}
