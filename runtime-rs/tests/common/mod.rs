//! Um ai-host de mentira, que segue o contrato de `/v1/responses`.

use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{JoinHandle, sleep},
    time::Duration,
};

pub type Reply = (u16, Value);

pub struct Server {
    pub url: String,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<(Vec<Value>, usize)>,
}

impl Server {
    /// Responde na ordem.
    pub fn start(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            let mut replies = replies.into_iter();
            let mut bodies = vec![];
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let unexpected = json!({"error": {"code": "sem_roteiro", "message": ""}});
                        let reply = replies.next().unwrap_or((401, unexpected));
                        bodies.push(answer(stream, reply));
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        if stopped.load(Ordering::SeqCst) {
                            return (bodies, replies.count());
                        }
                        sleep(Duration::from_millis(2));
                    }
                    Err(e) => panic!("{e}"),
                }
            }
        });
        Self { url, stop, thread }
    }

    /// Os corpos recebidos. Falha se sobrou resposta que ninguém pediu.
    pub fn finish(self) -> Vec<Value> {
        self.stop.store(true, Ordering::SeqCst);
        let (bodies, left) = self.thread.join().unwrap();
        assert_eq!(left, 0, "respostas não usadas");
        bodies
    }
}

fn answer(stream: TcpStream, (status, reply): Reply) -> Value {
    stream.set_nonblocking(false).unwrap();
    let mut reader = BufReader::new(stream);
    let (mut length, mut authorized) = (0, false);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let known = ["POST /v1/responses HTTP/1.1", "GET /v1/models HTTP/1.1"];
    assert!(known.contains(&line.trim()), "{line}");
    loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        let lower = line.trim().to_lowercase();
        if lower.is_empty() {
            break;
        }
        if let Some(v) = lower.strip_prefix("content-length:") {
            length = v.trim().parse().unwrap();
        }
        authorized |= lower == "authorization: bearer segredo";
    }
    assert!(authorized);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let reply = reply.to_string();
    write!(
        reader.get_mut(),
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    )
    .unwrap();
    serde_json::from_slice(&body).unwrap_or_default()
}

pub fn calls(list: &[(&str, Value)]) -> Reply {
    let output: Vec<Value> = list
        .iter()
        .enumerate()
        .map(|(i, (name, args))| {
            json!({"type": "function_call", "status": "completed", "id": format!("fc_{name}_{i}"),
                "call_id": format!("call_{name}_{i}"), "name": name, "arguments": args.to_string()})
        })
        .collect();
    (200, json!({"status": "completed", "output": output}))
}

pub fn text(content: &str) -> Reply {
    (
        200,
        json!({"status": "completed", "output": [{"type": "message", "role": "assistant",
            "content": [{"type": "output_text", "text": content}]}]}),
    )
}
