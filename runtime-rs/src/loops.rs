//! Roteiros por tipo de pedido (`planning/loops.py`). Os textos ficam em `loops.json`.

use crate::models::{AcceptanceCriterion, CriterionCheck, CriterionKind};
use regex::Regex;
use serde::Deserialize;
use serde_json::Map;
use std::sync::LazyLock;

#[derive(Deserialize)]
struct LoopCriterion {
    description: String,
    kind: CriterionKind,
}

#[derive(Deserialize)]
pub struct Loop {
    pub id: String,
    pub title: String,
    pub goal: String,
    pub task_type: String,
    pub stages: Vec<String>,
    criteria: Vec<LoopCriterion>,
    pub done_when: String,
    keywords: Vec<String>,
}

impl Loop {
    pub fn criteria(&self) -> Vec<AcceptanceCriterion> {
        (1..)
            .zip(&self.criteria)
            .map(|(n, c)| criterion(n, &c.description, c.kind, Map::new()))
            .collect()
    }

    /// Bloco do prompt do executor.
    pub fn briefing(&self) -> String {
        let stages: String = (1..)
            .zip(&self.stages)
            .map(|(i, s)| format!("  {i}. {s}\n"))
            .collect();
        format!(
            "Roteiro: {} — {}\nObjetivo: {}\nCumpra as etapas na ordem, sem pular:\n{stages}\
             Concluído quando: {}\nCada etapa precisa de evidência: arquivo, saída de comando ou teste.",
            self.id, self.title, self.goal, self.done_when
        )
    }
}

pub(crate) fn criterion(
    number: usize,
    description: &str,
    kind: CriterionKind,
    params: Map<String, serde_json::Value>,
) -> AcceptanceCriterion {
    AcceptanceCriterion {
        id: format!("AC-{number:03}"),
        description: description.to_owned(),
        kind,
        check: CriterionCheck { kind, params },
        verifiable: true,
        required: true,
        satisfied: None,
    }
}

pub(crate) fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("expressão fixa válida")
}

static LOOPS: LazyLock<Vec<(Loop, Vec<Regex>)>> = LazyLock::new(|| {
    let loops: Vec<Loop> =
        serde_json::from_str(include_str!("loops.json")).expect("loops.json válido");
    loops
        .into_iter()
        .map(|l| {
            let keywords = l.keywords.iter().map(|k| keyword(k)).collect();
            (l, keywords)
        })
        .collect()
});

/// Palavra inteira; `*` no fim marca radical ("corrig*" casa com "corrigir").
fn keyword(word: &str) -> Regex {
    match word.strip_suffix('*') {
        Some(stem) => regex(&format!(r"\b{}\w*", regex::escape(stem))),
        None => regex(&format!(r"\b{}\b", regex::escape(word))),
    }
}

static IMPLEMENTS: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\b(implement\w*|refator\w*|codific\w*|programa\w*|cri(?:e|ar) (?:o )?(?:m[oó]dulo|script|endpoint|servi[çc]o))\b",
    )
});
static FIXES_DEFECT: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\b(?:corrig\w*|consert\w*|fix(?:e[ds]?|ing)?|repar\w*)\b[^.!?;\n]{0,100}\b(?:bugs?|erros?|falhas?|defeitos?)\b",
    )
});
static EXPLICIT: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)^\s*/(?:loop[-_])?([a-z0-9_-]{2,20})\b"));
static CONDITIONAL: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)(?:se|caso|if)\b[^.!?;\n]{0,160}"));
static NEGATED: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)(?:n[aã]o|not)\b[^.!?;:\n—–]{0,160}"));

/// Em texto maior que isto, uma palavra-chave solta não define o roteiro (bug-045).
const SHORT_PROMPT: usize = 240;

/// Troca por espaço cada cláusula que não começa no meio de palavra nem após hífen
/// ("trata-se"). O crate `regex` não tem lookbehind, então a borda é conferida aqui.
fn drop_clauses(clause: &Regex, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut copied, mut from) = (0, 0);
    while let Some(found) = clause.find_at(text, from) {
        let before = text[..found.start()].chars().next_back();
        if before.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-')) {
            let first = text[found.start()..]
                .chars()
                .next()
                .map_or(1, char::len_utf8);
            from = found.start() + first;
            continue;
        }
        out.push_str(&text[copied..found.start()]);
        out.push(' ');
        copied = found.end();
        from = found.end();
    }
    out.push_str(&text[copied..]);
    out
}

pub fn get(id: &str) -> Option<&'static Loop> {
    LOOPS.iter().map(|(l, _)| l).find(|l| l.id == id)
}

/// Roteiro mais provável para o pedido, ou `None` quando nada casa com folga.
pub fn detect(prompt: &str) -> Option<&'static Loop> {
    let text = prompt.to_lowercase();
    if let Some(found) = EXPLICIT.captures(&text).and_then(|c| get(&c[1])) {
        return Some(found);
    }
    let scan = drop_clauses(&NEGATED, &drop_clauses(&CONDITIONAL, &text));
    let mut scores: Vec<(&'static Loop, usize)> = LOOPS
        .iter()
        .map(|(l, keywords)| (l, keywords.iter().filter(|k| k.is_match(&scan)).count()))
        .filter(|(_, hits)| *hits > 0)
        .collect();
    let best = scores.iter().map(|(_, hits)| *hits).max()?;
    if best < 2 && text.chars().count() > SHORT_PROMPT {
        return None;
    }
    // Pedido de código não vira auditoria de página nem produção de conteúdo.
    if IMPLEMENTS.is_match(&text) {
        scores.retain(|(l, _)| !matches!(l.id.as_str(), "landing" | "conteudo"));
    }
    let has = |scores: &[(&Loop, usize)], id: &str| scores.iter().any(|(l, _)| l.id == id);
    if has(&scores, "bug") && has(&scores, "review") {
        if FIXES_DEFECT.is_match(&scan) {
            return get("bug");
        }
        // Uma revisão cita os defeitos que procura; isso não a torna correção.
        scores.retain(|(l, _)| l.id != "bug");
    }
    let best = scores.iter().map(|(_, hits)| *hits).max()?;
    scores.retain(|(_, hits)| *hits == best);
    if has(&scores, "bug") {
        return get("bug");
    }
    scores.into_iter().map(|(l, _)| l).min_by_key(|l| &l.id)
}
