//! Um ai-host de mentira, que segue o contrato de `/v1/responses`.

use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{JoinHandle, sleep},
    time::Duration,
};

pub type Reply = (u16, Value);

#[derive(Default)]
struct Signals {
    received: AtomicUsize,
    stop: AtomicBool,
    /// Um pedido está parado, à espera de `release`.
    holding: AtomicBool,
    released: AtomicBool,
}

pub struct Server {
    pub url: String,
    signals: Arc<Signals>,
    thread: Option<JoinHandle<(Vec<Value>, usize)>>,
}

impl Server {
    /// Responde na ordem.
    pub fn start(replies: Vec<Reply>) -> Self {
        Self::launch(replies, 0..0)
    }

    /// Segura a resposta de índice `held` até `release`: o teste age com a tarefa parada em um
    /// ponto certo, qualquer que seja a velocidade da máquina.
    #[allow(dead_code)] // nem todo arquivo de teste usa
    pub fn holding(replies: Vec<Reply>, held: usize) -> Self {
        Self::launch(replies, held..held + 1)
    }

    #[allow(dead_code)]
    pub fn holding_first(replies: Vec<Reply>, count: usize) -> Self {
        Self::launch(replies, 0..count)
    }

    fn launch(replies: Vec<Reply>, held: std::ops::Range<usize>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let signals = Arc::new(Signals::default());
        let seen = signals.clone();
        let thread = std::thread::spawn(move || {
            let mut replies = replies.into_iter();
            let mut bodies = vec![];
            let mut pending = Vec::new();
            loop {
                if seen.released.load(Ordering::SeqCst) {
                    for (stream, reply) in pending.drain(..) {
                        let _ = send(stream, reply);
                    }
                }
                match listener.accept() {
                    Ok((stream, _)) => {
                        let unexpected = json!({"error": {"code": "sem_roteiro", "message": ""}});
                        let reply = replies.next().unwrap_or((401, unexpected));
                        let (body, stream) = receive(stream);
                        let hold = held.contains(&bodies.len());
                        bodies.push(body);
                        seen.received.store(bodies.len(), Ordering::SeqCst);
                        if hold {
                            pending.push((stream, reply));
                            if bodies.len() == held.end {
                                seen.holding.store(true, Ordering::SeqCst);
                            }
                        } else {
                            let sent = send(stream, reply);
                            assert!(sent.is_ok(), "{sent:?}");
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        if seen.stop.load(Ordering::SeqCst) {
                            return (bodies, replies.count());
                        }
                        sleep(Duration::from_millis(2));
                    }
                    Err(e) => panic!("{e}"),
                }
            }
        });
        Self {
            url,
            signals,
            thread: Some(thread),
        }
    }

    #[allow(dead_code)]
    pub fn is_holding(&self) -> bool {
        self.signals.holding.load(Ordering::SeqCst)
    }

    #[allow(dead_code)]
    pub fn received(&self) -> usize {
        self.signals.received.load(Ordering::SeqCst)
    }

    #[allow(dead_code)]
    pub fn release(&self) {
        self.signals.released.store(true, Ordering::SeqCst);
    }

    /// Os corpos recebidos. Falha se sobrou resposta que ninguém pediu.
    pub fn finish(mut self) -> Vec<Value> {
        self.signals.stop.store(true, Ordering::SeqCst);
        let (bodies, left) = self.thread.take().unwrap().join().unwrap();
        assert_eq!(left, 0, "respostas não usadas");
        bodies
    }
}

/// Mesmo com o teste falhando, ninguém fica à espera de uma resposta retida.
impl Drop for Server {
    fn drop(&mut self) {
        self.signals.released.store(true, Ordering::SeqCst);
        self.signals.stop.store(true, Ordering::SeqCst);
    }
}

fn receive(stream: TcpStream) -> (Value, TcpStream) {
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
    let body = serde_json::from_slice(&body).unwrap_or_default();
    (body, reader.into_inner())
}

fn send(mut stream: TcpStream, (status, reply): Reply) -> std::io::Result<()> {
    let reply = reply.to_string();
    write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    )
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
