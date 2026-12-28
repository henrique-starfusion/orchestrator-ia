//! Cliente do ai-host: `POST /v1/responses`, no formato da OpenAI.
//!
//! O ai-host só devolve texto ou pedidos de função. Ele não vê o projeto; quem
//! executa cada função é `tools.rs`, nesta máquina.

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    env, fs,
    path::Path,
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};
use ureq::{
    Agent,
    tls::{Certificate, RootCerts, TlsConfig},
};

/// Fila de 30 s mais execução de 180 s no ai-host, com folga.
const DEFAULT_TIMEOUT_SECS: u64 = 240;
const MAX_BODY: u64 = 256 * 1024 * 1024;

/// Variáveis de ambiente, para que endereço e token nunca entrem no repositório.
pub const URL_VAR: &str = "ORCHESTRATOR_AI_HOST_URL";
pub const TOKEN_VAR: &str = "ORCHESTRATOR_AI_HOST_TOKEN";
pub const TOKEN_FILE_VAR: &str = "ORCHESTRATOR_AI_HOST_TOKEN_FILE";
pub const CA_FILE_VAR: &str = "ORCHESTRATOR_AI_HOST_CA_FILE";
pub const TIMEOUT_VAR: &str = "ORCHESTRATOR_AI_HOST_TIMEOUT_SECS";

#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error("ai-host respondeu {status} ({code}): {message}")]
    Status {
        status: u16,
        code: String,
        message: String,
    },
    #[error("Sem resposta do ai-host: {0}")]
    Transport(String),
    #[error("Resposta do ai-host fora do contrato: {0}")]
    Contract(String),
}

impl CallError {
    /// Token, modelo ou pedido recusado: tentar de novo dá o mesmo erro.
    pub fn is_permanent(&self) -> bool {
        match self {
            Self::Status { status, code, .. } => match status {
                401 | 403 | 404 => true,
                // Conversa longa demais: outro agente recomeça com uma curta.
                400 => code != "context_length_exceeded",
                _ => false,
            },
            _ => false,
        }
    }

    /// Repetir um turno só custa cota do modelo: nenhuma função foi executada ainda.
    fn attempts(&self) -> u32 {
        match self {
            Self::Status { status, .. } => match status {
                429 | 503 => 6,
                502 | 504 => 2,
                _ => 1,
            },
            Self::Transport(_) => 2,
            Self::Contract(_) => 1,
        }
    }
}

#[derive(Clone, Debug)]
pub struct FunctionCall {
    pub call_id: String,
    pub name: String,
    pub arguments: String,
}

/// Resposta e o modelo que de fato respondeu: o ai-host pode ter usado outra rota.
pub struct Answer {
    pub reply: Reply,
    pub model: String,
}

pub enum Reply {
    Text(String),
    Calls {
        /// Itens de `output`, para devolver ao histórico como vieram.
        items: Vec<Value>,
        calls: Vec<FunctionCall>,
    },
}

#[derive(Serialize)]
pub struct Turn<'a> {
    pub model: &'a str,
    pub instructions: &'a str,
    pub input: &'a [Value],
    pub tools: &'a [Value],
    /// `text.format`: o ai-host valida a resposta final contra o esquema.
    #[serde(rename = "text", skip_serializing_if = "Option::is_none")]
    pub format: Option<Format<'a>>,
}

#[derive(Serialize)]
pub struct Format<'a> {
    pub format: &'a Value,
}

/// Tira a credencial do ai-host de um processo cujo código veio do modelo.
pub fn hide_credentials(command: &mut Command) {
    command.env_remove(TOKEN_VAR).env_remove(TOKEN_FILE_VAR);
}

pub struct AiHost {
    agent: Agent,
    base: String,
    authorization: String,
    timeout: Duration,
}

impl AiHost {
    pub fn from_env() -> Result<Self> {
        let var = |name| {
            env::var(name)
                .ok()
                .filter(|v: &String| !v.trim().is_empty())
        };
        let config = |message: String| Error::AiHostConfig(message);
        let url = var(URL_VAR).ok_or_else(|| config(format!("defina {URL_VAR}")))?;
        let token = match (var(TOKEN_FILE_VAR), var(TOKEN_VAR)) {
            (Some(path), _) => {
                fs::read_to_string(&path).map_err(|e| config(format!("{TOKEN_FILE_VAR}: {e}")))?
            }
            (None, Some(token)) => token,
            (None, None) => {
                return Err(config(format!("defina {TOKEN_VAR} ou {TOKEN_FILE_VAR}")));
            }
        };
        let timeout = match var(TIMEOUT_VAR) {
            Some(v) => v
                .trim()
                .parse()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| config(format!("{TIMEOUT_VAR} inválido")))?,
            None => DEFAULT_TIMEOUT_SECS,
        };
        Self::new(
            &url,
            token.trim(),
            var(CA_FILE_VAR).as_deref().map(Path::new),
            Duration::from_secs(timeout),
        )
    }

    pub fn new(url: &str, token: &str, ca_file: Option<&Path>, timeout: Duration) -> Result<Self> {
        let base = url.trim().trim_end_matches('/').to_owned();
        // O token vai em todo pedido: em texto claro, só dentro da própria máquina.
        let authority = base
            .strip_prefix("http://")
            .map(|rest| rest.split('/').next().unwrap_or_default());
        let host = authority.map(|a| a.rsplit_once(':').map_or(a, |(host, _)| host));
        // `localhost:80@outro` tem cara de local e não é.
        let loopback = matches!(host, Some("localhost" | "127.0.0.1" | "[::1]"))
            && authority.is_some_and(|a| !a.contains('@'));
        if !base.starts_with("https://") && !loopback {
            return Err(Error::AiHostConfig(format!(
                "{URL_VAR} precisa ser https:// (http:// só em localhost)"
            )));
        }
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Error::AiHostConfig("token vazio ou com espaços".into()));
        }
        let mut tls = TlsConfig::builder();
        if let Some(path) = ca_file {
            let invalid = |e: String| Error::AiHostConfig(format!("{CA_FILE_VAR}: {e}"));
            let pem = fs::read(path).map_err(|e| invalid(e.to_string()))?;
            let certificate = Certificate::from_pem(&pem).map_err(|e| invalid(e.to_string()))?;
            tls = tls.root_certs(RootCerts::new_with_certs(&[certificate]));
        }
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .proxy(None) // serviço da rede interna
            .tls_config(tls.build())
            .build()
            .into();
        Ok(Self {
            agent,
            base,
            authorization: format!("Bearer {token}"),
            timeout,
        })
    }

    /// Um turno do modelo, repetido com espera quando o ai-host está ocupado.
    pub fn respond(
        &self,
        turn: &Turn<'_>,
        deadline: Instant,
    ) -> std::result::Result<Answer, CallError> {
        // Direto das referências: copiar a conversa a cada turno pesaria nas longas.
        let body = serde_json::to_vec(turn).map_err(|e| CallError::Contract(e.to_string()))?;
        let mut attempt = 1;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(CallError::Transport("prazo do agente esgotado".into()));
            }
            let error = match self.post(&body, self.timeout.min(left)) {
                Ok(value) => {
                    let model = value["model"].as_str().unwrap_or(turn.model).to_owned();
                    return Ok(Answer {
                        reply: parse(value)?,
                        model,
                    });
                }
                Err(error) => error,
            };
            let pause = Duration::from_secs(1 << attempt.min(5));
            if attempt >= error.attempts() || Instant::now() + pause >= deadline {
                return Err(error);
            }
            sleep(pause);
            attempt += 1;
        }
    }

    fn post(&self, body: &[u8], timeout: Duration) -> std::result::Result<Value, CallError> {
        let transport = |e: ureq::Error| CallError::Transport(e.to_string());
        let mut response = self
            .agent
            .post(format!("{}/responses", self.base))
            .config()
            .timeout_global(Some(timeout))
            .build()
            .header("Authorization", &self.authorization)
            .header("Content-Type", "application/json")
            .send(body)
            .map_err(transport)?;
        let status = response.status().as_u16();
        let text = response
            .body_mut()
            .with_config()
            .limit(MAX_BODY)
            .read_to_string()
            .map_err(transport)?;
        let value: Option<Value> = serde_json::from_str(&text).ok();
        if status == 200 {
            return value.ok_or_else(|| CallError::Contract("corpo não é JSON".into()));
        }
        let field = |name: &str| {
            value
                .as_ref()
                .and_then(|v| v["error"][name].as_str())
                .unwrap_or("sem detalhe")
                .to_owned()
        };
        Err(CallError::Status {
            status,
            code: field("code"),
            message: field("message"),
        })
    }
}

#[derive(Deserialize)]
struct RawCall {
    call_id: String,
    name: String,
    arguments: String,
}

fn parse(mut response: Value) -> std::result::Result<Reply, CallError> {
    let contract = |m: &str| CallError::Contract(m.to_owned());
    if response["status"]
        .as_str()
        .is_some_and(|s| s != "completed")
    {
        let message = response["error"]["message"]
            .as_str()
            .unwrap_or("sem detalhe");
        return Err(CallError::Contract(format!(
            "status {}: {message}",
            response["status"]
        )));
    }
    let Value::Array(items) = response["output"].take() else {
        return Err(contract("sem `output`"));
    };
    let mut calls = vec![];
    let mut text = String::new();
    for item in &items {
        match item["type"].as_str() {
            Some("function_call") => {
                let raw = RawCall::deserialize(item)
                    .map_err(|e| CallError::Contract(format!("function_call: {e}")))?;
                calls.push(FunctionCall {
                    call_id: raw.call_id,
                    name: raw.name,
                    arguments: raw.arguments,
                });
            }
            Some("message") => {
                for part in item["content"].as_array().into_iter().flatten() {
                    text.push_str(part["text"].as_str().unwrap_or_default());
                }
            }
            _ => {}
        }
    }
    if !calls.is_empty() {
        Ok(Reply::Calls { items, calls })
    } else if !text.trim().is_empty() {
        Ok(Reply::Text(text))
    } else {
        Err(contract("sem texto nem chamadas"))
    }
}
