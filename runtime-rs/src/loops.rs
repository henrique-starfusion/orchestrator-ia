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

// Conjunções entre orações são limites, mas locuções de concessão ou causa não.
static CLAUSE_BOUNDARY: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\b(?P<keep>(?:mesmo|ainda)[ \t]+que|because[ \t]+of)\b|[,;:!?\r\n—–]|\.(?:[ \t]|$)|\b(?:e|mas|por[eé]m|porque|que|and|but|because)\b",
    )
});
static FAILURE_SUBJECT: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)\b(?:su[ií]tes?|testes?|projeto|build|compila[çc][aã]o|suite|tests?|project)\b")
});
// Qualificadores nominais: um nome simples ou uma cadeia curta ligada por
// preposições. Pontos pertencem ao nome somente se forem seguidos de texto.
static QUALIFIER_WORD: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)^\.?[\w-]+(?:\.[\w-]+)*"));
static QUALIFIER_LINK: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)^(?:d[oa]s?|de|of|for)$"));
static QUALIFIER_STOP: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)^(?:j[aá]|already|n[aã]o|not|o|a|os|as|the|mostr\w*|apont\w*|indic\w*|revel\w*|relat\w*|diz\w*|detect\w*|reports?|shows?)$",
    )
});

static FAILURE_STATE: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)^(?:(?P<already>j[aá]|already)[ \t]+)?(?:falh\w*|fails?|failed|failing|n[aã]o[ \t]+(?:compil|pass)\w*|(?:est[aá]|est[aã]o|estavam?)[ \t]+(?:quebrad\w*|falhando)|(?:t[eê]m|tinham?)[ \t]+(?:erros?|falhas?))\b",
    )
});
static FAILURE_HISTORY: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)^[ \t]+(?:desde[ \t]+(?:ontem|anteontem|a semana passada|o m[eê]s passado|segunda(?:-feira)?|ter[çc]a(?:-feira)?|quarta(?:-feira)?|quinta(?:-feira)?|sexta(?:-feira)?|s[aá]bado|domingo|\d{1,4}(?:[-/]\d{1,4}){1,2})\b|antes[ \t]+dest[ae][ \t]+(?:tarefa|mudan[çc]a|pedido)\b)",
    )
});
static FAILURE_CONCESSION: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)\b(?:mesmo[ \t]+que|ainda[ \t]+que|embora)(?:[ \t]+(?:o|a|os|as))?[ \t]+$")
});
static CONCESSIVE_STATE: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)^(?:apont[ea]m?|mostr[ea]m?|tenha[m]?)[ \t]+(?:erros?|falhas?)\b")
});
static FAILURE_TODAY: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)^[ \t]+(?:hoje|today)\b"));
static FAILURE_CAUSE: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)^[ \t]+(?:por|devido[ \t]+[aà]|com|due[ \t]+to|because[ \t]+of)\b")
});
static FIX_KNOWN_FAILURE: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\b(?:corrig\w*|corrij\w*|consert\w*|resolv\w*|repar\w*|fix)(?:-[ao]s?|\s+(?:(?:a|o|as|os|the)\s+)?(?:su[ií]tes?|testes?|falhas?|erros?|bugs?|defeitos?|isso|suite|tests?))\b",
    )
});

fn qualified_failure_state(
    clause: &str,
    mut offset: usize,
    concessive: bool,
) -> Option<(usize, bool)> {
    let mut needs_name = false;
    for words in 0..=4 {
        let rest = &clause[offset..];
        let state = rest.trim_start_matches([' ', '\t']);
        if state.len() == rest.len() {
            return None;
        }
        offset += rest.len() - state.len();
        if !needs_name {
            if let Some(found) = FAILURE_STATE.captures(state) {
                return Some((
                    offset + found.get(0).unwrap().end(),
                    found.name("already").is_some(),
                ));
            }
            if concessive && let Some(found) = CONCESSIVE_STATE.find(state) {
                return Some((offset + found.end(), false));
            }
        }
        if words == 4 {
            break;
        }
        let word = QUALIFIER_WORD.find(state)?;
        if QUALIFIER_STOP.is_match(word.as_str()) {
            return None;
        }
        let link = QUALIFIER_LINK.is_match(word.as_str());
        if (needs_name && link) || (words > 0 && !needs_name && !link) {
            return None;
        }
        needs_name = link;
        offset += word.end();
    }
    None
}

fn drop_known_failure(clause: &str, out: &mut String) {
    let mut copied = 0;
    for subject in FAILURE_SUBJECT.find_iter(clause) {
        if subject.start() < copied {
            continue;
        }
        let concession = FAILURE_CONCESSION.find(&clause[copied..subject.start()]);
        let Some((mut end, already)) =
            qualified_failure_state(clause, subject.end(), concession.is_some())
        else {
            continue;
        };
        if let Some(history) = FAILURE_HISTORY.find(&clause[end..]) {
            end += history.end();
        } else if !already && concession.is_none() {
            continue;
        }
        if let Some(today) = FAILURE_TODAY.find(&clause[end..]) {
            end += today.end();
        }
        if FAILURE_CAUSE.is_match(&clause[end..]) {
            end = clause.len();
        }
        let start = concession.map_or(subject.start(), |found| copied + found.start());
        out.push_str(&clause[copied..start]);
        out.push(' ');
        copied = end;
    }
    out.push_str(&clause[copied..]);
}

pub(crate) fn without_known_failures(text: &str) -> String {
    if FIX_KNOWN_FAILURE.is_match(&drop_clauses(&NEGATED, text)) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut start = 0;
    for boundary in CLAUSE_BOUNDARY.captures_iter(text) {
        if boundary.name("keep").is_some() {
            continue;
        }
        let boundary = boundary.get(0).unwrap();
        if boundary.as_str().eq_ignore_ascii_case("e") && text[boundary.end()..].starts_with('-') {
            continue;
        }
        drop_known_failure(&text[start..boundary.start()], &mut out);
        out.push_str(boundary.as_str());
        start = boundary.end();
    }
    drop_known_failure(&text[start..], &mut out);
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
    let scan = without_known_failures(&drop_clauses(&CONDITIONAL, &text));
    // Um sintoma afirmativo não é uma instrução negada.
    let scan = scan
        .replace("não funciona", "defeito")
        .replace("nao funciona", "defeito");
    let scan = drop_clauses(&NEGATED, &scan);
    let fix = FIX_KNOWN_FAILURE.is_match(&scan);
    let mut scores: Vec<(&'static Loop, usize)> = LOOPS
        .iter()
        .map(|(l, keywords)| {
            let hits = keywords.iter().filter(|k| k.is_match(&scan)).count();
            (l, hits + usize::from(l.id == "bug" && fix))
        })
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
        if fix || FIXES_DEFECT.is_match(&scan) {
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

#[cfg(test)]
mod known_failure_tests {
    use super::detect;

    #[test]
    fn descriptions_of_known_failures_do_not_request_a_bug_fix() {
        for prompt in [
            "A suíte já falha hoje. Crie cores.txt",
            "Os testes já falhavam. Crie cores.txt",
            "Os testes já estavam falhando. Crie cores.txt",
            "Os testes já estão quebrados. Crie cores.txt",
            "Os testes já tinham falhas. Crie cores.txt",
            "Os testes já têm falhas. Crie cores.txt",
            "O projeto já não compila. Crie cores.txt",
            "Os testes do Angular já falhavam. Crie cores.txt",
            "Os testes de e-mail já falhavam. Crie cores.txt",
            "Os testes do .NET já falhavam. Crie cores.txt",
            "A suíte do .NET já falha hoje. Crie cores.txt",
            "Os testes Angular já falhavam. Crie cores.txt",
            "A suíte de testes do backend já falha hoje. Crie cores.txt",
            "A suíte .NET já falha hoje. Crie cores.txt",
            "A suíte do backend já falha hoje. Crie cores.txt",
            "A suíte já falha hoje por um erro de compilação. Crie cores.txt",
            "A compilação está quebrada desde ontem. Crie cores.txt",
            "Há testes falhando antes desta tarefa. Crie cores.txt",
            "Renomeie Taxa para Aliquota, mesmo que a compilação aponte erros",
        ] {
            assert_ne!(
                detect(prompt).map(|script| script.id.as_str()),
                Some("bug"),
                "{prompt}"
            );
        }
    }

    #[test]
    fn known_failure_context_preserves_repair_requests_and_other_symptoms() {
        for prompt in [
            "Corrija a falha da suíte",
            "Os testes do login falham ao salvar",
            "Os testes do Angular já falhavam. Corrija-os",
            "A suíte .NET já falha hoje e o botão não funciona",
            "Os testes mostram que o login já falha",
            "A suíte já falha hoje porque o botão não funciona",
            "A suíte falha ao salvar",
            "O botão não funciona",
            "Corrija os testes que já falham",
            "A suíte já falha hoje. Corrija os testes",
            "Os testes já falham e conserte o bug do login",
            "A suíte já falha hoje e o botão não funciona",
            "Os testes já falham, mas o botão não funciona",
            "A suíte já falha hoje. Corrija-a",
            "O projeto já não compila. Corrija-o",
            "A suíte já falha hoje e corrija o defeito do login",
        ] {
            assert_eq!(
                detect(prompt).map(|script| script.id.as_str()),
                Some("bug"),
                "{prompt}"
            );
        }
    }
}
