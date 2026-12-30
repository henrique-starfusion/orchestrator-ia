//! Cliente do ai-host: `POST /v1/responses`, no formato da OpenAI.
//!
//! O ai-host só devolve texto ou pedidos de função. Ele não vê o projeto; quem
//! executa cada função é `tools.rs`, nesta máquina.

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    env, fs,
    path::{Path, PathBuf},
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

/// Variáveis de ambiente ou `~/.orchestrator-ia/ai-host.env`, com os mesmos nomes, para que
/// endereço e token nunca entrem no repositório.
pub const URL_VAR: &str = "ORCHESTRATOR_AI_HOST_URL";
pub const TOKEN_VAR: &str = "ORCHESTRATOR_AI_HOST_TOKEN";
pub const TOKEN_FILE_VAR: &str = "ORCHESTRATOR_AI_HOST_TOKEN_FILE";
pub const CA_FILE_VAR: &str = "ORCHESTRATOR_AI_HOST_CA_FILE";
pub const TIMEOUT_VAR: &str = "ORCHESTRATOR_AI_HOST_TIMEOUT_SECS";
/// Outro lugar para o arquivo.
pub const CONFIG_VAR: &str = "ORCHESTRATOR_AI_HOST_CONFIG";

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
    #[error("Prazo do agente esgotado")]
    Deadline,
}

impl CallError {
    pub(crate) fn is_context_overflow(&self) -> bool {
        matches!(self, Self::Status { code, .. } if code == "context_length_exceeded")
    }

    /// Token, modelo ou pedido recusado: tentar de novo dá o mesmo erro.
    pub fn is_permanent(&self) -> bool {
        match self {
            Self::Status {
                status: 401 | 403 | 404,
                ..
            } => true,
            // O agente pode repetir o turno após reduzir a conversa.
            Self::Status { status: 400, .. } => !self.is_context_overflow(),
            _ => false,
        }
    }

    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Status {
                status: 429 | 502 | 503 | 504,
                ..
            } | Self::Transport(_)
        )
    }

    /// A causa, sem a mensagem do servidor: ela pode conter conteúdo do turno.
    pub(crate) fn reason(&self) -> String {
        match self {
            Self::Status { status, .. } => format!("HTTP {status}"),
            Self::Transport(_) => "erro de transporte".into(),
            Self::Contract(_) => "resposta fora do contrato".into(),
            Self::Deadline => "prazo esgotado".into(),
        }
    }

    /// Repetir um turno só custa cota do modelo: nenhuma função foi executada ainda.
    fn attempts(&self) -> u32 {
        match self {
            Self::Status { status, .. } => match status {
                429 | 503 => 6,
                // O modelo respondeu fora do formato: outra amostra costuma vir certa, e
                // desistir aqui perderia a conversa inteira do agente.
                502 => 4,
                504 => 2,
                _ => 1,
            },
            Self::Transport(_) => 2,
            Self::Contract(_) | Self::Deadline => 1,
        }
    }
}

#[derive(Clone, Debug)]
pub struct FunctionCall {
    pub call_id: String,
    pub name: String,
    pub arguments: String,
}

/// Uma repetição prestes a acontecer, para quem acompanha.
#[derive(Clone, Debug)]
pub struct Retry {
    pub reason: String,
    /// A tentativa que vem depois da espera.
    pub attempt: u32,
    pub limit: u32,
    pub wait: Duration,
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
    command
        .env_remove(TOKEN_VAR)
        .env_remove(TOKEN_FILE_VAR)
        .env_remove(CONFIG_VAR);
}

/// Linhas `NOME=valor`. Comentários começam com `#`; aspas em volta do valor são opcionais.
/// Caminho relativo parte da pasta do arquivo. Os erros citam a linha, nunca o conteúdo: ele pode ser o token.
fn read_config(path: &Path) -> Result<HashMap<String, String>> {
    let invalid = |e: String| Error::AiHostConfig(format!("{}: {e}", path.display()));
    let text = fs::read_to_string(path).map_err(|e| invalid(e.to_string()))?;
    let mut values = HashMap::new();
    for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, value) = line
            .split_once('=')
            .ok_or_else(|| invalid(format!("linha {} não é NOME=valor", i + 1)))?;
        let name = name.trim();
        if ![URL_VAR, TOKEN_VAR, TOKEN_FILE_VAR, CA_FILE_VAR, TIMEOUT_VAR].contains(&name) {
            return Err(invalid(format!("linha {}: nome desconhecido", i + 1)));
        }
        let value = value.trim();
        let quoted = ['"', '\'']
            .iter()
            .find_map(|q| value.strip_prefix(*q)?.strip_suffix(*q));
        let mut value = quoted.unwrap_or(value).to_owned();
        if [TOKEN_FILE_VAR, CA_FILE_VAR].contains(&name) && !value.is_empty() {
            let folder = path.parent().unwrap_or(Path::new(""));
            value = folder.join(&value).to_string_lossy().into_owned();
        }
        values.insert(name.to_owned(), value);
    }
    Ok(values)
}

/// Um comando do modelo pode ler o arquivo de configuração: o token não segue para o provedor.
/// Pega o token literal, não um que o comando tenha codificado. Token curto fica de fora, porque
/// poderia coincidir com um campo do pedido.
fn without_token(body: String, token: &str) -> String {
    let quoted = serde_json::Value::from(token).to_string();
    let escaped = &quoted[1..quoted.len() - 1];
    if token.len() < 16 || !body.contains(escaped) {
        return body;
    }
    body.replace(escaped, "[token do ai-host]")
}

pub struct AiHost {
    agent: Agent,
    base: String,
    authorization: String,
    token: String,
    timeout: Duration,
    retry_unit: Duration,
}

impl AiHost {
    /// Uma variável de ambiente vale mais que a mesma linha do arquivo.
    pub fn from_env() -> Result<Self> {
        let chosen = env::var_os(CONFIG_VAR).filter(|v| !v.is_empty());
        let file = match &chosen {
            Some(path) => Some(PathBuf::from(path)),
            None => env::home_dir()
                // Não `.orchestrator`: a pasta do usuário passaria por um projeto instalado.
                .map(|home| home.join(".orchestrator-ia").join("ai-host.env"))
                .filter(|path| path.is_file()),
        };
        let saved = file.as_deref().map(read_config).transpose()?;
        let saved = saved.unwrap_or_default();
        Self::from_values(|name| {
            env::var(name)
                .ok()
                .filter(|v| !v.trim().is_empty())
                .or_else(|| saved.get(name).filter(|v| !v.is_empty()).cloned())
        })
    }

    fn from_values(var: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let config = |message: String| Error::AiHostConfig(message);
        let url = var(URL_VAR).ok_or_else(|| {
            config(format!(
                "defina {URL_VAR}, no ambiente ou em ~/.orchestrator-ia/ai-host.env"
            ))
        })?;
        let token = match (var(TOKEN_FILE_VAR), var(TOKEN_VAR)) {
            (Some(path), _) => {
                fs::read_to_string(&path).map_err(|e| config(format!("{TOKEN_FILE_VAR}: {e}")))?
            }
            (None, Some(token)) => token,
            (None, None) => {
                return Err(config(format!("defina {TOKEN_VAR} ou {TOKEN_FILE_VAR}")));
            }
        };
        if token.contains("DE-EXEMPLO") || url.contains("de-exemplo") {
            return Err(config(
                "o arquivo ainda tem o endereço ou o token de exemplo; edite-o".into(),
            ));
        }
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
            token: token.to_owned(),
            timeout,
            retry_unit: Duration::from_secs(1),
        })
    }

    pub fn with_retry_unit(mut self, unit: Duration) -> Self {
        self.retry_unit = unit;
        self
    }

    /// Para ocultá-lo do acompanhamento.
    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    /// Um turno do modelo, repetido com espera quando o ai-host está ocupado. `on_retry` recebe
    /// os dados antes de cada espera e `None` nas sondagens de cancelamento durante a espera.
    pub fn respond(
        &self,
        turn: &Turn<'_>,
        deadline: Instant,
        on_retry: &mut dyn FnMut(Option<&Retry>) -> bool,
    ) -> std::result::Result<Answer, CallError> {
        // Direto das referências: copiar a conversa a cada turno pesaria nas longas.
        let body = serde_json::to_string(turn).map_err(|e| CallError::Contract(e.to_string()))?;
        let body = without_token(body, &self.token);
        let mut attempt = 1;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(CallError::Deadline);
            }
            let error = match self.post(body.as_bytes(), self.timeout.min(left)) {
                Ok(value) => {
                    let model = value["model"].as_str().unwrap_or(turn.model).to_owned();
                    return Ok(Answer {
                        reply: parse(value)?,
                        model,
                    });
                }
                Err(error) => error,
            };
            if attempt >= error.attempts() {
                return Err(error);
            }
            let pause = self.retry_unit.saturating_mul(1 << attempt.min(5));
            if pause >= deadline.saturating_duration_since(Instant::now()) {
                return Err(CallError::Deadline);
            }
            if !on_retry(Some(&Retry {
                reason: error.reason(),
                attempt: attempt + 1,
                limit: error.attempts(),
                wait: pause,
            })) {
                return Err(error);
            }
            let until = Instant::now() + pause;
            loop {
                if !on_retry(None) {
                    return Err(error);
                }
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                sleep(left.min(Duration::from_millis(50)));
            }
            attempt += 1;
        }
    }

    /// Os modelos do catálogo. Confere endereço, certificado e token sem usar um modelo.
    pub fn models(&self) -> std::result::Result<Vec<String>, CallError> {
        let response = self
            .agent
            .get(format!("{}/models", self.base))
            .config()
            .timeout_global(Some(Duration::from_secs(15)))
            .build()
            .header("Authorization", &self.authorization)
            .call()
            .map_err(transport)?;
        let list = read(response)?;
        let models = list["data"]
            .as_array()
            .ok_or_else(|| CallError::Contract("catálogo sem `data`".into()))?;
        let ids = models.iter().filter_map(|m| m["id"].as_str());
        Ok(ids.map(str::to_owned).collect())
    }

    fn post(&self, body: &[u8], timeout: Duration) -> std::result::Result<Value, CallError> {
        let response = self
            .agent
            .post(format!("{}/responses", self.base))
            .config()
            .timeout_global(Some(timeout))
            .build()
            .header("Authorization", &self.authorization)
            .header("Content-Type", "application/json")
            .send(body)
            .map_err(transport)?;
        read(response)
    }
}

fn transport(error: ureq::Error) -> CallError {
    CallError::Transport(error.to_string())
}

fn read(mut response: ureq::http::Response<ureq::Body>) -> std::result::Result<Value, CallError> {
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
    let Some(Value::Array(items)) = response.get_mut("output").map(Value::take) else {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn load(content: &str) -> Result<AiHost> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ai-host.env");
        fs::write(&path, content).unwrap();
        let values = read_config(&path)?;
        AiHost::from_values(|name| values.get(name).cloned())
    }

    fn error(content: &str) -> String {
        load(content).err().unwrap().to_string()
    }

    #[test]
    fn reads_the_file_as_notepad_saves_it() {
        let host = load(
            "\u{feff}# comentário\r\n\r\nORCHESTRATOR_AI_HOST_URL = https://x:1/v1/\r\n\
             ORCHESTRATOR_AI_HOST_TOKEN=\"a=b\"\r\n",
        )
        .unwrap();
        assert_eq!(host.base, "https://x:1/v1");
        assert_eq!(host.authorization, "Bearer a=b");
    }

    #[test]
    fn relative_paths_start_at_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ai-host.env");
        fs::write(&path, format!("{CA_FILE_VAR}=a.crt")).unwrap();
        let expected = dir.path().join("a.crt");
        assert_eq!(
            Path::new(&read_config(&path).unwrap()[CA_FILE_VAR]),
            expected
        );
    }

    #[test]
    fn the_token_never_reaches_the_provider() {
        let token = r#"abc"def\ghi-0123456789"#;
        let body = serde_json::json!({"output": format!("TOKEN={token}\n")}).to_string();
        assert_eq!(
            without_token(body, token),
            r#"{"output":"TOKEN=[token do ai-host]\n"}"#
        );
    }

    #[test]
    fn errors_never_show_the_token() {
        assert!(!error("segredo-solto").contains("segredo"));
        assert!(!error("TOKEN segredo=1").contains("segredo"));
        let example = "ORCHESTRATOR_AI_HOST_URL=https://x/v1\n\
                       ORCHESTRATOR_AI_HOST_TOKEN=TOKEN-DE-EXEMPLO-TROQUE-AQUI";
        assert!(error(example).contains("de exemplo"));
    }
}
