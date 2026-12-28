//! Revisão documental antes de concluir (`documentation/detector.py`).
//!
//! Confere os links dos documentos que a tarefa alterou. O Python também confere
//! os que ela não tocou e escreve um README por conta própria; aqui um link quebrado em
//! outro documento não reprova a tarefa, e quem escreve é só o agente.

use crate::loops::regex;
use regex::Regex;
use serde::Serialize;
use std::{collections::BTreeSet, fs, path::Path, sync::LazyLock};

static LINK: LazyLock<Regex> = LazyLock::new(|| regex(r"\[[^\]]+\]\(((?:[^()]|\([^()]*\))+)\)"));

#[derive(Clone, Debug, Serialize)]
pub struct Review {
    pub required: bool,
    pub reason: String,
    pub files_updated: Vec<String>,
    pub files_reviewed: Vec<String>,
    pub validation: &'static str,
}

pub fn review(project: &Path, changed: &BTreeSet<String>) -> Review {
    let updated: Vec<String> = changed
        .iter()
        .filter(|f| f.to_lowercase().ends_with(".md") && project.join(f).is_file())
        .cloned()
        .collect();
    let broken: Vec<String> = updated
        .iter()
        .flat_map(|f| {
            broken_links(project, f)
                .into_iter()
                .map(move |l| format!("{f}: {l}"))
        })
        .collect();
    let mut reviewed: BTreeSet<String> = updated.iter().cloned().collect();
    reviewed.extend(
        ["README.md", "CHANGELOG.md", "docs"]
            .iter()
            .filter(|f| project.join(f).exists())
            .map(|f| (*f).to_owned()),
    );
    Review {
        required: true,
        reason: if !broken.is_empty() {
            format!("Links quebrados: {}", broken.join("; "))
        } else if updated.is_empty() {
            "Nenhum documento alterado pela tarefa.".into()
        } else {
            "Links dos documentos alterados conferidos.".into()
        },
        files_updated: updated,
        files_reviewed: reviewed.into_iter().collect(),
        validation: if broken.is_empty() {
            "passed"
        } else {
            "failed"
        },
    }
}

fn broken_links(project: &Path, file: &str) -> Vec<String> {
    let path = project.join(file);
    let Ok(bytes) = fs::read(&path) else {
        return vec![];
    };
    let folder = path.parent().unwrap_or(project);
    LINK.captures_iter(&without_code(&String::from_utf8_lossy(&bytes)))
        .map(|c| c[1].to_owned())
        .filter(|raw| local_target(raw).is_some_and(|target| !folder.join(target).exists()))
        .collect()
}

/// Em código, `lista[i](x)` não é link.
fn without_code(text: &str) -> String {
    static INLINE: LazyLock<Regex> = LazyLock::new(|| regex(r"``[^\n]+?``|`[^`\n]+`"));
    let mut out = String::with_capacity(text.len());
    let mut fence = None;
    for line in text.lines() {
        let start = line.trim_start();
        let marker = start
            .as_bytes()
            .first()
            .copied()
            .filter(|c| matches!(c, b'`' | b'~'));
        let count = marker.map_or(0, |marker| {
            start.bytes().take_while(|&byte| byte == marker).count()
        });
        match fence {
            Some((opening, width)) => {
                if marker == Some(opening) && count >= width && start[count..].trim().is_empty() {
                    fence = None;
                }
            }
            None if count >= 3 => fence = marker.map(|marker| (marker, count)),
            None => {
                // Sobra algo no lugar: em [`nome`](alvo) o código é o texto do link.
                out.push_str(&INLINE.replace_all(line, "x"));
                out.push('\n');
            }
        }
    }
    out
}

/// `None` quando o alvo não é um arquivo que dê para conferir (bug-066).
fn local_target(raw: &str) -> Option<String> {
    let scheme = raw
        .split_once(':')
        .is_some_and(|(s, _)| s.len() > 1 && s.bytes().all(|b| b.is_ascii_alphanumeric()));
    let target = raw.split(['#', '?']).next()?.trim();
    // `[texto](arquivo "título")`
    let target = target.split(" \"").next()?.trim();
    if scheme || target.is_empty() || target.starts_with(['/', '~']) || target.contains(['<', '>'])
    {
        return None;
    }
    Some(percent_decode(target))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| text.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(bytes[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}
