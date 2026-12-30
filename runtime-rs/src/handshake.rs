//! Identidade do binário e handshake compartilhados pelo MCP e pelo Engine Server.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{self, Read};

pub(crate) fn binary_fingerprint(mut executable: impl Read) -> io::Result<String> {
    let mut hash = Sha256::new();
    let mut block = [0_u8; 16 * 1024];
    loop {
        let len = executable.read(&mut block)?;
        if len == 0 {
            break;
        }
        hash.update(&block[..len]);
    }
    Ok(hash.finalize()[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Identidade do executável atual, com o mesmo fingerprint do handshake MCP.
pub fn runtime_identity() -> io::Result<Value> {
    let executable = std::fs::File::open(std::env::current_exe()?)?;
    let code_fingerprint = binary_fingerprint(executable)?;
    Ok(json!({
        "runtime_version": env!("CARGO_PKG_VERSION"),
        "code_fingerprint": code_fingerprint,
    }))
}

pub(crate) fn handshake(code_fingerprint: &str, capabilities: &[&str]) -> Value {
    json!({
        "protocol_version": "1.0.0",
        "runtime_version": env!("CARGO_PKG_VERSION"),
        "code_fingerprint": code_fingerprint,
        "capabilities": capabilities,
    })
}
