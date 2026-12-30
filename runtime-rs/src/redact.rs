//! Oculta tokens, senhas e chaves no que o acompanhamento grava ou mostra.
//!
//! A ordem importa: tirar cores e controles, ocultar e só então cortar. Cortar antes deixaria
//! passar metade de um token.

use regex::Regex;
use std::sync::LazyLock;

const NAME: &str = r"[\w.-]*(?:token|password|passwd|secret|key)[\w.-]*";
/// Entre aspas, com espaços, ou até o próximo separador.
const VALUE: &str = r#"(?:"(?:\x5c.|[^"\x5c])*"?|'[^']*'?|[^\s"'&;|]+)"#;

static ANSI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\x5c)|\x1b[@-_]").unwrap()
});

/// O segredo vai do fim do primeiro grupo ao fim do trecho, menos o sufixo indicado.
static RULES: LazyLock<Vec<(Regex, &str, bool)>> = LazyLock::new(|| {
    let assigned = ["(?i)(", NAME, r#"[\x5c"']*\s*[:=]+>?\s*\x5c?)"#, VALUE].concat();
    let option = [r#"(?i)((?:^|[\s"'])--?"#, NAME, r#"["']?,?\s+)"#, VALUE].concat();
    // Em `TOKEN: Bearer abc` o valor tem duas palavras: cada regra oculta uma.
    [
        (r#"(?i)([a-z][a-z0-9+.-]*://)[^\s/"'<>]+@"#.to_owned(), "@"),
        (
            r#"(?i)(authorization[\x5c"']*[^\S\r\n]*[:=]\s*[\x5c"']*)(?:(?:basic|bearer)[^\S\r\n]*\r?\n[^\S\r\n]*)?[^"'\r\n]+"#.to_owned(),
            "",
        ),
        (r#"(?i)\b(bearer\s+)[^\s"']+"#.to_owned(), ""),
        (assigned, ""),
        (option, ""),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (pattern, suffix))| (Regex::new(&pattern).unwrap(), suffix, index == 4))
    .collect()
});

/// Uma linha só, sem cores nem controles. Ainda pode ter segredos.
pub(crate) fn plain(text: &str) -> String {
    ANSI.replace_all(text, "")
        .chars()
        .filter_map(|c| match c {
            c if c.is_whitespace() => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

/// `plain`, sem segredos. `token` é o do ai-host.
pub fn hide(text: &str, token: Option<&str>) -> String {
    hide_plain(&plain(text), token).trim().to_owned()
}

fn hide_plain(text: &str, token: Option<&str>) -> String {
    // Tudo é procurado no texto original: trocar o token antes estragaria os nomes que as
    // regras reconhecem, e trocá-lo depois deixaria passar um token cortado por elas.
    let mut secrets = Vec::new();
    if let Some(token) = token.map(str::trim).filter(|t| !t.is_empty()) {
        secrets.extend(
            text.match_indices(token)
                .map(|(at, _)| (at, at + token.len())),
        );
    }
    for (rule, suffix, overlap) in RULES.iter() {
        if *overlap {
            let mut at = 0;
            while let Some(found) = rule.captures_at(text, at) {
                let start = found[1].len() + found.get(1).unwrap().start();
                secrets.push((start, found.get(0).unwrap().end()));
                // O espaço anterior ao valor também pode iniciar outra opção sensível.
                at = start - 1;
            }
        } else {
            secrets.extend(rule.captures_iter(text).filter_map(|found| {
                let end = found.get(0)?.end() - suffix.len();
                Some((found.get(1)?.end(), end))
            }));
        }
    }
    secrets.sort_unstable();
    let mut shown = String::new();
    let mut done = None;
    for (start, end) in secrets {
        // Trechos sobrepostos ou vizinhos viram um só.
        if done.is_none_or(|done| start > done) {
            shown.push_str(&text[done.unwrap_or(0)..start]);
            shown.push_str("***");
        }
        done = done.max(Some(end));
    }
    shown.push_str(&text[done.unwrap_or(0)..]);
    shown
}

/// Oculta os valores antes de cortar o texto, mantendo as quebras fora do segredo.
pub(crate) fn multiline(text: &str, token: Option<&str>) -> String {
    let text = ANSI.replace_all(text, "");
    let mut clean = String::with_capacity(text.len());
    for segment in text.split_inclusive('\n') {
        let (line, ending) = if let Some(line) = segment.strip_suffix("\r\n") {
            (line, "\r\n")
        } else if let Some(line) = segment.strip_suffix('\n') {
            (line, "\n")
        } else {
            (segment, "")
        };
        clean.push_str(&plain(line));
        clean.push_str(ending);
    }
    hide_plain(&clean, token)
}

/// `hide` em todos os textos de um JSON.
pub fn value(data: &mut serde_json::Value, token: Option<&str>) {
    use serde_json::Value;
    match data {
        Value::String(text) => *text = hide(text, token),
        Value::Array(items) => items.iter_mut().for_each(|item| value(item, token)),
        Value::Object(fields) => fields.values_mut().for_each(|item| value(item, token)),
        _ => {}
    }
}

/// Oculta segredos em valores JSON sem juntar as linhas do texto.
pub(crate) fn multiline_value(data: &mut serde_json::Value, token: Option<&str>) {
    use serde_json::Value;
    match data {
        Value::String(text) => *text = multiline(text, token),
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| multiline_value(item, token)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|item| multiline_value(item, token)),
        _ => {}
    }
}

/// `hide`, com no máximo `max` caracteres.
pub fn line(text: &str, token: Option<&str>, max: usize) -> String {
    let text = hide(text, token);
    if text.chars().count() <= max {
        return text;
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAKE: &str = "inventado123";

    #[track_caller]
    fn hidden(text: &str) {
        let shown = hide(text, None);
        assert!(!shown.contains("inventado"), "{text} -> {shown}");
        assert!(shown.contains("***"), "{text} -> {shown}");
    }

    #[test]
    fn authorization_header() {
        hidden(r#"curl -H "Authorization: Basic inventado123" https://exemplo.test"#);
        hidden("authorization: inventado123");
        hidden(r#"{"Authorization": "Bearer inventado123"}"#);
        hidden(r#"@{ Authorization = 'Bearer inventado123' }"#);
    }

    #[test]
    fn bearer() {
        hidden("enviado Bearer inventado123 ao servidor");
        hidden("MEU_TOKEN: bearer inventado123");
    }

    #[test]
    fn variables() {
        hidden("API_TOKEN=inventado123 npm test");
        hidden("db_password: inventado123");
        hidden(r#"$env:CLIENT_SECRET = "inventado 123 inventado""#);
        hidden(r#"{"apiKey":"inventado123"}"#);
        hidden(r#"{\"apiKey\":\"inventado 123\"}"#);
        hidden("secret == 'inventado 123'");
    }

    #[test]
    fn options() {
        hidden("app --token inventado123 --verbose");
        hidden("app --api-key=inventado123");
        hidden(r#"app --password "inventado 123 inventado""#);
        hidden("app --no-key --secret inventado123");
        hidden("Entrar -Password inventado123");
        hidden(r#"["--token", "inventado123"]"#);
    }

    #[test]
    fn option_values_can_start_with_a_hyphen() {
        for input in [
            "app --password -inventado123",
            "app --password --inventado123",
            "Entrar -Password -inventado123",
            "app --no-key --secret inventado123",
            "app --no-key --secret -inventado123",
        ] {
            hidden(input);
        }
    }

    #[test]
    fn url_credentials() {
        hidden("git clone https://maria:inventado123@exemplo.test/a.git");
        hidden("git clone https://inventado123@exemplo.test/a.git");
        hidden("GET https://exemplo.test/a?x=1&access_token=inventado123&y=2");
    }

    #[test]
    fn host_token_in_any_position() {
        for text in [
            "inventado123",
            "xinventado123y",
            "a/inventado123/b",
            "inven\u{1b}[31mtado123",
        ] {
            let shown = hide(text, Some(FAKE));
            assert!(shown.contains("***") && !shown.contains("tado"), "{shown}");
        }
    }

    #[test]
    fn hides_before_cutting() {
        let text = format!("{} {FAKE}", "a".repeat(110));
        let shown = line(&text, Some(FAKE), 118);
        assert!(!shown.contains("inv"), "{shown}");
        assert_eq!(line(&"é".repeat(50), None, 10).chars().count(), 10);
    }

    #[test]
    fn keeps_what_is_not_secret() {
        for text in [
            "cargo test --all-targets",
            "src/flow.rs",
            "test result: ok. 12 passed; 0 failed",
            "GET https://exemplo.test/a?x=1",
        ] {
            assert_eq!(hide(text, Some(FAKE)), text);
        }
    }

    #[test]
    fn redacting_a_multiline_secret_preserves_surrounding_lines() {
        let report = format!("Plano\r\n  secret: 'primeira parte\r\n  {FAKE}'\r\nFim");
        assert_eq!(multiline(&report, None), "Plano\r\n  secret: ***\r\nFim");
    }

    #[test]
    fn multiline_hides_secrets_on_and_across_lines() {
        let inline = format!("- Plano\n  - password: {FAKE}\n    cargo test");
        assert_eq!(
            multiline(&inline, None),
            "- Plano\n  - password: ***\n    cargo test"
        );

        let split = format!("Plano\r\n  secret: 'primeira parte\r\n  {FAKE}'\r\nFim");
        let shown = multiline(&split, None);
        assert!(shown.contains("***"));
        assert!(!shown.contains("primeira parte"));
        assert!(!shown.contains(FAKE));
        assert!(shown.ends_with("Fim"));
    }

    #[test]
    fn short_host_token() {
        for (text, token, expected) in [
            ("linha com x7 no meio", "x7", "linha com *** no meio"),
            ("axb", "x", "a***b"),
            ("nada", " ", "nada"),
        ] {
            assert_eq!(hide(text, Some(token)), expected);
        }
    }

    /// Trocar primeiro o token curto estragaria o nome que identifica o outro segredo.
    #[test]
    fn a_short_host_token_does_not_uncover_other_secrets() {
        for token in ["t", "k", "="] {
            let shown = hide(
                "app --token inventado123 --api-key=inventado123",
                Some(token),
            );
            assert!(!shown.contains("inven"), "{token}: {shown}");
        }
    }
}
