//! Leitura do pedido por regras, sem modelo: tipo, risco, escopo e critérios de
//! aceite (`planning/analyzer.py` e `execution/scopes.py`).

use crate::{
    loops::{self, Loop, criterion, regex},
    models::{AcceptanceCriterion, CriterionKind},
};
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeSet, HashSet},
    sync::LazyLock,
};

#[derive(Clone, Debug, Serialize)]
pub struct Analysis {
    pub task_type: String,
    pub languages: Vec<String>,
    pub risk: String,
    pub complexity: String,
    pub requirements: Vec<String>,
    pub acceptance_criteria: Vec<AcceptanceCriterion>,
    pub summary: String,
    #[serde(rename = "loop")]
    pub loop_id: Option<String>,
    pub scope: Vec<String>,
}

macro_rules! patterns {
    ($($name:ident = $pattern:expr;)+) => {
        $(static $name: LazyLock<Regex> = LazyLock::new(|| regex($pattern));)+
    };
}

patterns! {
    SECURITY = r"(?i)\b(security|seguran[çc]a|vulnerabilidad\w*|vulnerabilit\w*|cve-\d)";
    SECURITY_WORK = concat!(
        r"(?i)(?:\b(?:revis\w*|audit\w*|auditor\w*|analis\w*|avali\w*|verific\w*|review\w*|assess\w*|",
        r"scan\w*|threat\s*model\w*)\s+(?:a\s+|as\s+|o\s+|os\s+|de\s+|da\s+|do\s+|the\s+)*",
        r"(?:security|seguran[çc]a|vulnerabilidad\w*|vulnerabilit\w*)",
        r"|(?:security|seguran[çc]a)\s+(?:review|audit\w*|assessment|scan\w*)",
        r"|\b(?:pentest\w*|owasp|hardening|threat\s*model\w*)\b)",
    );
    ARCHITECTURE = concat!(
        r"(?i)\b(?:arquitet\w*|architecture|architectural|",
        r"(?:design|desenho)\s+(?:de\s+|da\s+|do\s+|the\s+)?",
        r"(?:sistema|system|solu[çc][ãa]o|solution|arquitetura))",
    );
    DOCS = r"\bdoc|\breadme\b|\bchangelog\b";
    FIX = r"\bfix(es|ed|ing)?\b";
    MENTIONS_TESTS = r"\b(test|pytest|teste|testes)\b";
    MENTIONS_DOCS = r"\b(docs?|document\w*|readme)\b";
    // "não criar módulo soma", "ignorar template de função soma"
    NEGATED = concat!(
        r"(?i)\b(n[aã]o|not|never|nunca|sem|ignorar|ignore|ignores|ignored|",
        r"evitar|evite|avoid|avoids|avoiding|skip|skipping)\b[^.!?;:\n—–-]{0,120}",
    );
    SUM_MODULE = concat!(
        r"(?i)(?:\b(?:fun[cç][aã]o|function|m[oó]dulo|module|def)\s+soma\b|\bsoma\s*\(\s*[a-z_]",
        r"|\b(?:function|module|def)\s+sum\b|\bsum\s*\(\s*[a-z_])",
    );
    // "AC-001: descrição", com marcador de lista e qualificador opcionais.
    DECLARED = concat!(
        r"(?m)^[ \t]*[-*•]?[ \t]*AC[-_ ]?(\d{1,3})[ \t]*(?:\([^)\n]{0,80}\))?[ \t]*[:–-]",
        r"[ \t]*(\S.*?)[ \t]*$",
    );
    CRITERIA_HEADER =
        r"(?i)\b(?:crit[eé]rios?(?:\s+de\s+aceita[çc][aã]o)?|acceptance\s+criteria)\s*:[ \t]*";
    BULLET = r"^\s*(?:[-*•]|\d+[.)]|\(\d+\))\s*(\S.*?)\s*$";
    SENTENCE_END = r"\.(?:\s|$)";
    PATH = r"[A-Za-z0-9_.\-]+(?:[/\\][A-Za-z0-9_.\-]+)+";
}

const LANGUAGES: &[(&str, &[&str])] = &[
    ("python", &["python", "pytest", "pyproject", ".py"]),
    ("typescript", &["typescript", "tsx", "npm", "package.json"]),
    ("javascript", &["javascript", "node"]),
    ("go", &["golang", " go ", "go.mod"]),
    ("rust", &["rust", "cargo"]),
    ("csharp", &["c#", "dotnet", ".csproj"]),
];

const IMPLEMENTATION: &[&str] = &[
    "implement",
    "criar",
    "crie",
    "corrig",
    "conserte",
    "mudar",
    "mude",
    "mudanç",
    "mudanc",
    "alterar",
    "altere",
    "adicionar",
    "adicione",
    "remover",
    "remova",
    "refator",
    "refactor",
    "aplicar",
    "aplique",
    "ajustar",
    "ajuste",
    "escrever",
    "escreva",
];

const VAGUE: &[&str] = &[
    "código bom",
    "codigo bom",
    "solução adequada",
    "solucao adequada",
    "funciona corretamente",
];

const MAX_CRITERIA: usize = 10;

fn is_audit(task_type: &str) -> bool {
    matches!(
        task_type,
        "complex_analysis" | "security_review" | "architecture"
    )
}

fn is_code(task_type: &str) -> bool {
    !is_audit(task_type) && !matches!(task_type, "docs" | "review")
}

fn contains_any(text: &str, words: &[&str]) -> bool {
    words.iter().any(|w| text.contains(w))
}

/// `root_entries` são os nomes na raiz do projeto.
pub fn analyze(prompt: &str, root_entries: &[String]) -> Analysis {
    let lowered = prompt.to_lowercase();
    let length = prompt.chars().count();
    let positive = NEGATED.replace_all(&lowered, " ");
    let implements = contains_any(&positive, IMPLEMENTATION) || FIX.is_match(&positive);
    // Pedido de implementação que cita "analisar" ou "segurança" continua sendo implementação.
    let mut task_type = if implements {
        "implementation"
    } else if SECURITY_WORK.is_match(&lowered) {
        "security_review"
    } else if ARCHITECTURE.is_match(&lowered) {
        "architecture"
    } else if contains_any(
        &lowered,
        &["analis", "diagnos", "investig", "auditor", "audit", "gap"],
    ) {
        "complex_analysis"
    } else if DOCS.is_match(&lowered) {
        "docs"
    } else {
        "implementation"
    };
    let complexity = if length > 400 || matches!(task_type, "architecture" | "complex_analysis") {
        "high"
    } else if length < 80 && task_type == "docs" {
        "low"
    } else {
        "medium"
    };
    let risk = if task_type == "security_review" || SECURITY.is_match(&lowered) {
        "high"
    } else {
        "medium"
    };
    let script = loops::detect(prompt);
    if let Some(script) = script.filter(|_| !implements && task_type == "implementation") {
        task_type = &script.task_type;
    }
    Analysis {
        languages: languages(&lowered, root_entries),
        risk: risk.into(),
        complexity: complexity.into(),
        requirements: requirements(prompt),
        acceptance_criteria: criteria(prompt, task_type, script),
        summary: prompt.trim().chars().take(240).collect(),
        loop_id: script.map(|l| l.id.clone()),
        scope: infer_scope(prompt, root_entries),
        task_type: task_type.into(),
    }
}

/// O roteiro só guia o executor quando combina com o tipo da tarefa.
pub fn compatible_loop(analysis: &Analysis) -> Option<&'static Loop> {
    loops::get(analysis.loop_id.as_deref()?).filter(|l| fits(l, &analysis.task_type))
}

fn fits(script: &Loop, task_type: &str) -> bool {
    is_code(task_type) || script.task_type != "implementation"
}

fn languages(lowered: &str, root_entries: &[String]) -> Vec<String> {
    let text = format!("{lowered} {}", root_entries.join(" ").to_lowercase());
    let mut found: Vec<String> = LANGUAGES
        .iter()
        .filter(|(_, keys)| contains_any(&text, keys))
        .map(|(name, _)| (*name).to_owned())
        .collect();
    if found.is_empty() {
        found.push("python".into());
    }
    found
}

/// Uma frase por requisito, sem partir versões como "0.4.1".
fn requirements(prompt: &str) -> Vec<String> {
    let chars: Vec<char> = prompt.chars().collect();
    let mut parts = vec![String::new()];
    for (i, &c) in chars.iter().enumerate() {
        let cut = match c {
            '\n' | ';' => true,
            '.' => chars.get(i + 1).is_none_or(|next| next.is_whitespace()),
            _ => false,
        };
        if cut {
            parts.push(String::new());
        } else if let Some(last) = parts.last_mut() {
            last.push(c);
        }
    }
    let found: Vec<String> = parts
        .iter()
        .map(|p| p.trim().to_owned())
        .filter(|p| p.chars().count() > 12)
        .take(8)
        .collect();
    if found.is_empty() {
        vec![prompt.trim().to_owned()]
    } else {
        found
    }
}

/// O que o usuário escreveu vence o roteiro, que vence a heurística (bug-046).
fn criteria(prompt: &str, task_type: &str, script: Option<&Loop>) -> Vec<AcceptanceCriterion> {
    for written in [declared(prompt), section(prompt)] {
        if !written.is_empty() {
            return written;
        }
    }
    if let Some(script) = script {
        return loop_criteria(script, task_type);
    }
    let lowered = prompt.to_lowercase();
    let mut list: Vec<AcceptanceCriterion> = vec![];
    let mut add = |description: &str, kind, params: Value| {
        let params = params.as_object().cloned().unwrap_or_default();
        list.push(criterion(list.len() + 1, description, kind, params));
    };
    let readme = json!({"path": "README.md"});
    if SUM_MODULE.is_match(&NEGATED.replace_all(prompt, " ")) {
        add(
            "Existe função soma(a, b) retornando a soma numérica",
            CriterionKind::SomaModule,
            json!({"path": "soma/core.py", "symbol": "soma"}),
        );
        add(
            "Há teste automatizado cobrindo soma(2,3)==5",
            CriterionKind::TestsPass,
            json!({"mention": "soma"}),
        );
        if MENTIONS_DOCS.is_match(&lowered) {
            add(
                "README ou docs descrevem uso com exemplo executável",
                CriterionKind::DocsExample,
                json!({"path": "README.md", "must_contain": ["soma"]}),
            );
        }
        return list;
    }
    if is_audit(task_type) {
        add(
            "Entregável da análise presente no workspace (relatório/docs)",
            CriterionKind::WorkspaceChanges,
            json!({}),
        );
        add(
            "Achados com evidência verificável no workspace",
            CriterionKind::Evidence,
            json!({}),
        );
        add(
            "Recomendações priorizadas documentadas",
            CriterionKind::Evidence,
            json!({}),
        );
        return list;
    }
    add(
        "Alterações solicitadas no prompt estão presentes no workspace",
        CriterionKind::WorkspaceChanges,
        json!({}),
    );
    let (tests, docs) = (
        MENTIONS_TESTS.is_match(&loops::without_known_failures(&lowered)),
        MENTIONS_DOCS.is_match(&lowered),
    );
    if tests {
        add(
            "Suite de testes determinística passa com exit code 0",
            CriterionKind::TestsPass,
            json!({}),
        );
    }
    if docs {
        add(
            "README ou docs descrevem uso com exemplo executável",
            CriterionKind::DocsExample,
            readme.clone(),
        );
    }
    if !tests && !docs {
        add(
            "Testes determinísticos relevantes passam ou estão justificados",
            CriterionKind::TestsPass,
            json!({}),
        );
        add(
            "Documentação afetada foi revisada e atualizada se necessário",
            CriterionKind::DocsExample,
            readme,
        );
    }
    list
}

/// Tarefa que não é de código não herda do roteiro exigência de teste ou de alteração.
fn loop_criteria(script: &Loop, task_type: &str) -> Vec<AcceptanceCriterion> {
    let mut list = script.criteria();
    if is_code(task_type) {
        return list;
    }
    if !fits(script, task_type) {
        return vec![criterion(
            1,
            "Entregável solicitado apresentado com evidência verificável",
            CriterionKind::Evidence,
            Map::new(),
        )];
    }
    list.retain(|c| c.kind != CriterionKind::TestsPass);
    for c in &mut list {
        if c.kind == CriterionKind::WorkspaceChanges {
            c.kind = CriterionKind::Evidence;
            c.check.kind = CriterionKind::Evidence;
        }
    }
    list
}

/// "A suíte passa" é o único tipo seguro de inferir; o resto o validador julga.
fn written_kind(text: &str) -> CriterionKind {
    let text = text.to_lowercase();
    if contains_any(&text, &["suite", "exit code"]) && text.contains("test") {
        CriterionKind::TestsPass
    } else {
        CriterionKind::Evidence
    }
}

fn acceptable(text: &str) -> bool {
    text.chars().count() >= 8 && !VAGUE.contains(&text.to_lowercase().as_str())
}

fn declared(prompt: &str) -> Vec<AcceptanceCriterion> {
    let mut seen = HashSet::new();
    DECLARED
        .captures_iter(prompt)
        .filter_map(|c| {
            Some((
                c[1].parse::<usize>().ok()?,
                c[2].trim().trim_end_matches('.').to_owned(),
            ))
        })
        .filter(|(number, text)| acceptable(text) && seen.insert(*number))
        .take(MAX_CRITERIA)
        .map(|(number, text)| criterion(number, &text, written_kind(&text), Map::new()))
        .collect()
}

/// Seção "Critérios:", separada por `;` na mesma linha ou em lista nas seguintes.
fn section(prompt: &str) -> Vec<AcceptanceCriterion> {
    let Some(header) = CRITERIA_HEADER.find(prompt) else {
        return vec![];
    };
    let mut lines = prompt[header.end()..].split('\n');
    let inline = lines.next().unwrap_or_default().trim();
    let items: Vec<String> = if inline.is_empty() {
        lines
            .map_while(|line| BULLET.captures(line))
            .map(|c| c[1].trim_matches([' ', '.']).to_owned())
            .collect()
    } else {
        let end = SENTENCE_END
            .find(inline)
            .map_or(inline.len(), |m| m.start());
        inline[..end]
            .split(';')
            .map(|part| part.trim_matches([' ', '.', '\t']).to_owned())
            .collect()
    };
    items
        .iter()
        .filter(|text| acceptable(text))
        .take(MAX_CRITERIA)
        .enumerate()
        .map(|(i, text)| criterion(i + 1, text, written_kind(text), Map::new()))
        .collect()
}

/// Só caminhos escritos no pedido e cuja primeira pasta existe. Vazio significa
/// desconhecido: adivinhar aqui liberaria duas tarefas no mesmo arquivo.
fn infer_scope(prompt: &str, root_entries: &[String]) -> Vec<String> {
    let found: BTreeSet<String> = PATH
        .find_iter(prompt)
        .filter_map(|m| project_path(m.as_str().trim_end_matches(['.', ',', ';', ':', ')'])))
        .filter(|path| {
            let first = path.split('/').next();
            root_entries
                .iter()
                .any(|entry| Some(entry.as_str()) == first)
        })
        .collect();
    found.into_iter().collect()
}

fn project_path(raw: &str) -> Option<String> {
    let text = raw.replace('\\', "/");
    let mut text = text.as_str();
    while let Some(rest) = text.strip_prefix("./") {
        text = rest;
    }
    let parts: Vec<&str> = text
        .trim_matches('/')
        .split('/')
        .filter(|p| *p != ".")
        .collect();
    let path = parts.join("/");
    (!path.is_empty() && !parts.contains(&"..")).then_some(path)
}

#[cfg(test)]
mod requirement_tests {
    use super::{criteria, requirements};

    #[test]
    fn known_failure_context_does_not_require_a_green_suite() {
        let requires_green_suite = |prompt| {
            criteria(prompt, "code", None)
                .iter()
                .any(|criterion| criterion.description.contains("exit code 0"))
        };
        for prompt in [
            "Os testes já falhavam. Crie cores.txt",
            "Os testes já estavam falhando. Crie cores.txt",
            "Os testes já estão quebrados. Crie cores.txt",
            "Os testes já tinham falhas. Crie cores.txt",
            "Os testes já têm falhas. Crie cores.txt",
            "Os testes do Angular já falhavam. Crie cores.txt",
            "Os testes de e-mail já falhavam. Crie cores.txt",
            "Os testes do .NET já falhavam. Crie cores.txt",
            "Os testes Angular já falhavam. Crie cores.txt",
            "A suíte de testes do backend já falha hoje. Crie cores.txt",
            "Há testes falhando antes desta tarefa. Crie cores.txt",
            "Crie cores.txt, mesmo que os testes apontem erros",
        ] {
            assert!(!requires_green_suite(prompt), "{prompt}");
        }
        assert!(requires_green_suite("Os testes já falham e rode os testes"));
        assert!(requires_green_suite("Crie cores.txt e rode os testes"));
        assert!(requires_green_suite(
            "Os testes do Angular já falhavam. Crie cores.txt e rode os testes"
        ));
    }

    #[test]
    fn filenames_and_versions_stay_inside_requirements() {
        let filename = "Crie o arquivo mcp-teste.txt com a palavra pera";
        assert_eq!(requirements(filename), [filename]);
        assert_eq!(
            requirements("Atualize src/app.module.ts na versão 0.4.1. Depois atualize o guia."),
            [
                "Atualize src/app.module.ts na versão 0.4.1",
                "Depois atualize o guia"
            ]
        );
    }
}
