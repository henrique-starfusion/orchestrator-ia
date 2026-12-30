//! Descoberta e seleção determinística de convenções do projeto.

use crate::{agent::Role, policies::Policies};
use ignore::gitignore::GitignoreBuilder;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

const RULES: &[&str] = &[
    ".cursor/rules",
    ".orchestrator/rules",
    ".codex/rules",
    ".claude/rules",
    ".kimi-code/rules",
];
const SKILLS: &[&str] = &[
    ".orchestrator/skills",
    ".claude/skills",
    ".codex/skills",
    ".kimi-code/skills",
    ".gemini/skills",
    ".agents/skills",
];
const AGENTS: &[&str] = &[
    ".claude/agents",
    ".codex/agents",
    ".kimi-code/agents",
    ".opencode/agent",
];

pub(crate) fn local_path(root: &Path, path: &Path) -> Option<PathBuf> {
    let target = dunce::canonicalize(path).ok()?;
    target.starts_with(root).then_some(target)
}

fn ignored(path: &Path) -> bool {
    path.components().any(|part| {
        matches!(
            part.as_os_str().to_str(),
            Some("legacy-import" | "quarantined")
        )
    })
}

// Resolve antes de abrir cada diretório; a pilha também impede ciclos de links internos.
fn visit(
    root: &Path,
    path: &Path,
    recurse: bool,
    stack: &mut Vec<PathBuf>,
    files: &mut Vec<PathBuf>,
) {
    let Some(target) = local_path(root, path) else {
        return;
    };
    if ignored(path.strip_prefix(root).unwrap_or(path))
        || ignored(target.strip_prefix(root).unwrap_or(&target))
    {
        return;
    }
    if target.is_file() {
        files.push(path.to_owned());
    } else if (recurse || stack.is_empty())
        && !stack.contains(&target)
        && let Ok(entries) = fs::read_dir(&target)
    {
        stack.push(target);
        let mut names: Vec<_> = entries
            .filter_map(Result::ok)
            .map(|e| e.file_name())
            .collect();
        names.sort();
        for name in names {
            visit(root, &path.join(name), recurse, stack, files);
        }
        stack.pop();
    }
}

#[derive(Default)]
struct Meta {
    description: String,
    name: String,
    always: bool,
    globs: Vec<String>,
    ignored: Vec<String>,
}

fn scalar(text: &str) -> Option<&str> {
    let text = text.trim();
    if text.starts_with(['\'', '"']) {
        text.get(1..)?.strip_suffix(text.chars().next()?)
    } else {
        Some(text)
    }
}

fn globs(text: &str) -> Option<Vec<String>> {
    let text = text.trim();
    let text = if let Some(inner) = text.strip_prefix('[') {
        inner.strip_suffix(']')?
    } else if let Some(quote @ ('\'' | '"')) = text.chars().next()
        && let Some(inner) = scalar(text)
        && !inner.contains(quote)
    {
        // Um escalar entre aspas pode conter vários globs separados por vírgulas.
        inner
    } else {
        text
    };
    let mut result = Vec::new();
    let (mut start, mut braces, mut quote) = (0, 0_usize, None);
    for (i, ch) in text.char_indices() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '{' => braces += 1,
            '}' => braces = braces.saturating_sub(1),
            ',' if braces == 0 => {
                result.push(scalar(&text[start..i])?.to_owned());
                start = i + 1;
            }
            _ => (),
        }
    }
    if quote.is_some() {
        return None;
    }
    result.push(scalar(&text[start..])?.to_owned());
    result.retain(|s| !s.is_empty());
    Some(result)
}

fn without_comment<'a>(text: &'a str, quote: &mut Option<char>) -> &'a str {
    let mut chars = text.char_indices().peekable();
    let mut item_start = quote.is_none();
    let mut preceded_by_space = true;
    while let Some((index, ch)) = chars.next() {
        if let Some(open) = *quote {
            if open == '"' && ch == '\\' {
                chars.next();
            } else if ch == open {
                if open == '\'' && chars.peek().is_some_and(|&(_, next)| next == open) {
                    chars.next();
                } else {
                    *quote = None;
                }
            }
            item_start = false;
        } else {
            match ch {
                '#' if preceded_by_space => return &text[..index],
                '\'' | '"' if item_start => {
                    *quote = Some(ch);
                    item_start = false;
                }
                '[' | ',' => item_start = true,
                ch if ch.is_whitespace() => (),
                _ => item_start = false,
            }
        }
        preceded_by_space = ch.is_whitespace();
    }
    text
}

fn frontmatter(lines: &[&str]) -> Meta {
    let mut meta = Meta::default();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let number = i + 2;
        i += 1;
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            meta.ignored.push(format!("linha {number}"));
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let mut quote = None;
        let value = without_comment(value, &mut quote).trim();
        let start = i;
        while i < lines.len() {
            let next = lines[i].trim();
            if next.is_empty()
                || (next.starts_with('#') && quote.is_none())
                || lines[i].starts_with(char::is_whitespace)
                || (key == "globs" && (next == "]" || next.starts_with("- ")))
                || (value.is_empty() && (next == "-" || next.starts_with("- ")))
                || (value.starts_with('[') && next == "]")
            {
                i += 1;
            } else {
                break;
            }
        }
        let extra = &lines[start..i];
        let mut ignored = false;
        match key.as_str() {
            "name" => match scalar(value).filter(|_| quote.is_none()) {
                Some(name) => meta.name = name.into(),
                None => ignored = true,
            },
            "description" if value.starts_with(['>', '|']) => {
                meta.description = extra
                    .iter()
                    .map(|s| s.trim())
                    .collect::<Vec<_>>()
                    .join(" ")
                    .trim()
                    .into();
            }
            "description" => {
                let mut joined = value.to_owned();
                for line in extra.iter().take_while(|_| value.starts_with(['\'', '"'])) {
                    if quote.is_none() {
                        break;
                    }
                    let part = without_comment(line.trim(), &mut quote).trim();
                    if !part.is_empty() {
                        joined.push(' ');
                        joined.push_str(part);
                    }
                }
                match scalar(&joined).filter(|_| quote.is_none()) {
                    Some(description) => meta.description = description.into(),
                    None => ignored = true,
                }
            }
            "alwaysapply" => match scalar(value).filter(|_| quote.is_none()) {
                Some(value) if value.eq_ignore_ascii_case("true") => meta.always = true,
                Some(value) if value.eq_ignore_ascii_case("false") => meta.always = false,
                Some("")
                    if !extra.iter().any(|line| {
                        let line = line.trim();
                        line == "-" || line.starts_with("- ")
                    }) => {}
                _ => ignored = true,
            },
            "globs" => {
                if value.is_empty() && extra.iter().any(|line| line.trim_start().starts_with("- "))
                {
                    for (offset, line) in extra.iter().enumerate() {
                        let line = line.trim();
                        if line.is_empty() || line.starts_with('#') {
                            continue;
                        }
                        let mut quote = None;
                        match line
                            .strip_prefix("- ")
                            .and_then(|item| scalar(without_comment(item, &mut quote)))
                            .filter(|_| quote.is_none())
                        {
                            Some("") => (),
                            Some(item) => meta.globs.push(item.into()),
                            None => meta
                                .ignored
                                .push(format!("globs (linha {})", number + offset + 1)),
                        }
                    }
                } else {
                    let mut joined = value.to_owned();
                    for line in extra {
                        let part = without_comment(line.trim(), &mut quote).trim();
                        if !part.is_empty() {
                            joined.push(' ');
                            joined.push_str(part);
                        }
                    }
                    match globs(&joined).filter(|_| quote.is_none()) {
                        Some(items) => meta.globs.extend(items),
                        None => ignored = true,
                    }
                }
            }
            _ => (),
        }
        if ignored {
            meta.ignored.push(format!("{key} (linha {number})"));
        }
    }
    meta
}

fn metadata(text: &str, toml: bool) -> Meta {
    let text = text.trim_start_matches('\u{feff}');
    if toml {
        let description = text.lines().find_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key.trim() == "description")
                .then(|| scalar(value))
                .flatten()
        });
        return Meta {
            description: description.unwrap_or_default().into(),
            ..Meta::default()
        };
    }
    let lines: Vec<_> = text.lines().collect();
    let mut content = lines.as_slice();
    let mut meta = Meta::default();
    if lines.first().is_some_and(|s| s.trim() == "---")
        && let Some(end) = lines
            .iter()
            .skip(1)
            .position(|s| s.trim() == "---")
            .map(|i| i + 1)
    {
        meta = frontmatter(&lines[1..end]);
        content = &lines[end + 1..];
    }
    if meta.description.is_empty() {
        meta.description = content
            .iter()
            .map(|s| s.trim())
            .find(|s| !s.is_empty() && !s.starts_with('#') && *s != "---")
            .unwrap_or_default()
            .into();
    }
    meta
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Rule,
    Skill,
    Agent,
}

struct Entry {
    path: String,
    folder: &'static str,
    meta: Meta,
}

fn discover(root: &Path, folders: &[&'static str], kind: Kind) -> Vec<Entry> {
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    for &folder in folders {
        let base = root.join(folder);
        let mut files = Vec::new();
        visit(root, &base, kind != Kind::Agent, &mut vec![], &mut files);
        files.sort();
        for path in files {
            let ext = path
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            let accepted = match kind {
                Kind::Rule => matches!(ext.as_str(), "md" | "mdc"),
                Kind::Skill => path.file_name().is_some_and(|name| name == "SKILL.md"),
                Kind::Agent if folder == ".codex/agents" => ext == "toml",
                Kind::Agent => ext == "md",
            };
            if !accepted {
                continue;
            }
            let Some(target) = local_path(root, &path) else {
                continue;
            };
            let mut bytes = Vec::new();
            if !target.is_file()
                || File::open(target)
                    .and_then(|f| f.take(16 * 1024).read_to_end(&mut bytes))
                    .is_err()
            {
                continue;
            }
            let mut meta = metadata(&String::from_utf8_lossy(&bytes), ext == "toml");
            let Ok(relative) = path.strip_prefix(root) else {
                continue;
            };
            let Some(shown) = relative.to_str() else {
                continue;
            };
            if shown.chars().any(char::is_control) {
                continue;
            }
            let shown = shown.replace('\\', "/");
            let key = match kind {
                Kind::Rule => path
                    .strip_prefix(&base)
                    .unwrap_or(&path)
                    .with_extension("")
                    .to_string_lossy()
                    .into_owned(),
                Kind::Skill if !meta.name.is_empty() => meta.name.clone(),
                Kind::Skill => path
                    .parent()
                    .and_then(|parent| parent.strip_prefix(&base).ok())
                    .map_or_else(|| shown.clone(), |p| p.to_string_lossy().replace('\\', "/")),
                Kind::Agent => shown.clone(),
            };
            if seen.insert(key.to_lowercase()) {
                if meta.name.is_empty() {
                    meta.name = if kind == Kind::Skill {
                        path.parent()
                            .and_then(Path::file_name)
                            .map_or(key, |name| name.to_string_lossy().into_owned())
                    } else {
                        key
                    };
                }
                result.push(Entry {
                    path: shown,
                    folder,
                    meta,
                });
            }
        }
    }
    result
}

pub(crate) fn generic_request_verb(word: &str) -> bool {
    matches!(
        word,
        "criar"
            | "crie"
            | "atualizar"
            | "atualize"
            | "corrigir"
            | "corrija"
            | "alterar"
            | "altere"
            | "adicionar"
            | "adicione"
            | "escrever"
            | "escreva"
            | "implementar"
            | "implemente"
    )
}

pub(crate) fn words(text: &str) -> BTreeSet<String> {
    const STOP: &str = "tem ser foi seu sua entre cada com que uma dos das por sem não nao são sao nas nos pelo pela aos the and for are was not para como sobre todos todas quando porque projeto arquivo arquivos usar deve esse essa isso mais pode fazer regra regras padrao padrão padroes padrões with that this from your have will";
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() >= 3)
        .map(str::to_lowercase)
        .filter(|word| !STOP.split_whitespace().any(|s| s == word))
        .collect()
}

fn extensions(language: &str) -> &[&str] {
    match language {
        "python" => &["py", "pyi"],
        "typescript" => &["ts", "tsx", "mts", "cts"],
        "javascript" => &["js", "jsx", "mjs", "cjs"],
        "go" => &["go"],
        "rust" => &["rs"],
        "csharp" => &["cs", "csproj"],
        _ => &[],
    }
}

fn brace_paths(glob: &str) -> Vec<String> {
    const LIMIT: usize = 64;
    let mut paths = vec![glob.to_owned()];
    for _ in 0..LIMIT {
        let Some((index, open)) = paths
            .iter()
            .enumerate()
            .find_map(|(index, path)| path.find('{').map(|open| (index, open)))
        else {
            return paths;
        };
        let path = paths.swap_remove(index);
        let mut depth = 0;
        let mut parts = Vec::new();
        let mut start = open + 1;
        let mut end = None;
        for (offset, ch) in path[start..].char_indices() {
            let at = open + 1 + offset;
            match ch {
                '{' => depth += 1,
                '}' if depth == 0 => {
                    parts.push(&path[start..at]);
                    end = Some(at);
                    break;
                }
                '}' => depth -= 1,
                ',' if depth == 0 => {
                    parts.push(&path[start..at]);
                    start = at + 1;
                }
                _ => (),
            }
            if parts.len() + paths.len() >= LIMIT {
                return Vec::new();
            }
        }
        let Some(end) = end else { return Vec::new() };
        for part in parts {
            paths.push(format!("{}{part}{}", &path[..open], &path[end + 1..]));
        }
    }
    Vec::new()
}

const PATH_MATCH: usize = 10_000;

pub(crate) fn path_tokens(text: &str) -> impl Iterator<Item = &str> {
    fn digits(text: &str) -> bool {
        !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
    }

    fn clean(mut token: &str) -> &str {
        token = token.trim_end_matches(['.', ':', '?', '!']);
        for _ in 0..2 {
            let Some((path, location)) = token.rsplit_once(':') else {
                break;
            };
            if !digits(location)
                && !location
                    .split_once('-')
                    .is_some_and(|(first, last)| digits(first) && digits(last))
            {
                break;
            }
            token = path;
        }
        token
    }

    const DELIMITERS: &str = "\"'`()[]<>,;“”‘’";

    fn unpaired_words(line: &str) -> Vec<&str> {
        let mut words: Vec<_> = line.split_whitespace().collect();
        let mut opening: Option<(usize, &str)> = None;
        for index in 0..words.len() {
            // Ignore surrounding punctuation when matching, but preserve unpaired tokens.
            let word = words[index].trim_start_matches(|ch| DELIMITERS.contains(ch));
            if let Some((start, marker)) = opening {
                let end =
                    word.trim_end_matches(|ch| DELIMITERS.contains(ch) || ".:?!".contains(ch));
                if let Some(inner) = end.strip_suffix(marker)
                    && !inner.is_empty()
                    && !inner.ends_with(['/', '\\', '*', '_'])
                    && !inner.contains('*')
                {
                    let opening_word =
                        words[start].trim_start_matches(|ch| DELIMITERS.contains(ch));
                    words[start] = &opening_word[marker.len()..];
                    words[index] = inner;
                    opening = None;
                    continue;
                }
            }
            if let Some(marker) = ["***", "**", "*", "__", "_"]
                .into_iter()
                .find(|marker| word.starts_with(marker))
            {
                let inner = &word[marker.len()..];
                if inner
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_alphanumeric() || "\"'`“‘".contains(ch))
                    && !clean(inner.trim_end_matches(|ch| DELIMITERS.contains(ch)))
                        .ends_with(marker)
                    && !(marker.starts_with('_') && Path::new(inner).extension().is_some())
                {
                    opening = Some((index, marker));
                }
            }
        }
        words
    }

    text.lines()
        .flat_map(unpaired_words)
        .flat_map(|word| word.split(|c| DELIMITERS.contains(c)))
        .map(|token| {
            let token = clean(token);
            for marker in ["***", "**", "*", "__", "_"] {
                let Some(inner) = token
                    .strip_prefix(marker)
                    .and_then(|inner| inner.strip_suffix(marker))
                else {
                    continue;
                };
                let inner = clean(inner);
                if inner.is_empty()
                    || (marker == "*" && inner.contains('*'))
                    || (marker.starts_with('_') && Path::new(inner).extension().is_none())
                {
                    continue;
                }
                return inner;
            }
            token
        })
}

pub(crate) fn mentioned_paths(root: &Path, text: &str) -> BTreeSet<String> {
    path_tokens(text)
        .filter_map(|token| {
            if token.is_empty()
                || token.contains("://")
                || token.contains(['*', '?', '{', '}', '!'])
            {
                return None;
            }
            let normalized = token.replace('\\', "/");
            if normalized.split('/').any(|part| part == "..") {
                return None;
            }
            let path = Path::new(&normalized);
            let path = if path.is_absolute() {
                path.strip_prefix(root).ok()?
            } else {
                if normalized.contains(':') || path.has_root() {
                    return None;
                }
                path.strip_prefix("./").unwrap_or(path)
            };
            let path = path.to_str()?.replace('\\', "/");
            (Path::new(&path).extension().is_some()
                || (path.contains('/') && !path.ends_with('/'))
                || root.join(&path).is_file())
            .then_some(path)
        })
        .collect()
}

fn score(
    root: &Path,
    entry: &Entry,
    prompt: &BTreeSet<String>,
    languages: &[String],
    changed: &BTreeSet<String>,
) -> usize {
    let mut terms = words(&entry.meta.name);
    terms.extend(
        words(&entry.meta.description)
            .into_iter()
            .filter(|word| !generic_request_verb(word)),
    );
    let relevant = terms.intersection(prompt).count();
    let mut builder = GitignoreBuilder::new(root);
    for glob in &entry.meta.globs {
        let _ = builder.add_line(None, glob);
    }
    let Ok(patterns) = builder.build() else {
        return relevant;
    };
    let matches = |path: &str| patterns.matched(path, false).is_ignore();
    if changed.iter().any(|file| matches(file)) {
        return PATH_MATCH + relevant;
    }
    if changed
        .iter()
        .any(|file| patterns.matched(file, false).is_whitelist())
    {
        return 0;
    }
    let mut filenames = GitignoreBuilder::new(root);
    let mut language_paths = GitignoreBuilder::new(root);
    for glob in &entry.meta.globs {
        for path in brace_paths(glob) {
            let unnegated = path.strip_prefix('!').unwrap_or(&path);
            let tail = unnegated.rsplit('/').next().unwrap_or_default();
            let identifies_name = tail.chars().any(|ch| !matches!(ch, '*' | '?' | '.'));
            if !identifies_name && tail.contains('.') {
                continue;
            }
            let _ = language_paths.add_line(None, &path);
            // A directory-scoped exclusion must not become a global filename exclusion.
            let filename_pattern = if path.starts_with('!') {
                unnegated.strip_prefix("**/").unwrap_or(unnegated)
            } else {
                tail
            };
            if identifies_name && !filename_pattern.contains('/') {
                if path.starts_with('!') {
                    let _ = filenames.add_line(None, &format!("!{filename_pattern}"));
                } else {
                    let _ = filenames.add_line(None, filename_pattern);
                }
            }
        }
    }
    let language_paths = language_paths.build().ok();
    let filenames = filenames.build().ok();
    let language_match = languages
        .iter()
        .flat_map(|lang| extensions(lang))
        .any(|ext| {
            let sample = format!("sample.{ext}");
            language_paths.as_ref().is_some_and(|patterns| {
                patterns.matched(&sample, false).is_ignore()
                    || patterns.matched(format!("src/{sample}"), false).is_ignore()
            }) || filenames
                .as_ref()
                .is_some_and(|patterns| patterns.matched(&sample, false).is_ignore())
        });
    relevant + 3 * usize::from(language_match)
}

fn section(
    entries: Vec<Entry>,
    title: &str,
    label: &str,
    limit: usize,
    cap: usize,
    rank: impl Fn(&Entry) -> (bool, usize),
) -> (String, Vec<String>) {
    if entries.is_empty() {
        return (String::new(), vec![]);
    }
    let mut ranked: Vec<_> = entries.iter().map(|entry| (rank(entry), entry)).collect();
    ranked.sort_by(|(a, entry_a), (b, entry_b)| {
        b.cmp(a).then_with(|| entry_a.path.cmp(&entry_b.path))
    });
    let mut relevant = 0;
    let mut selected: Vec<_> = ranked
        .into_iter()
        .filter(|((always, points), _)| {
            if *always || (label == "regra" && *points >= PATH_MATCH) {
                return true;
            }
            if *points == 0 || relevant >= limit {
                return false;
            }
            relevant += 1;
            true
        })
        .map(|((always, _), entry)| (always, entry))
        .collect();
    let mut file_rules: Vec<_> = entries
        .iter()
        .filter(|entry| {
            label == "regra"
                && !entry.meta.globs.is_empty()
                && !selected.iter().any(|(_, chosen)| chosen.path == entry.path)
        })
        .collect();
    file_rules.sort_by(|a, b| a.path.cmp(&b.path));
    let render = |selected: &[(bool, &Entry)], descriptions: usize, file_rules: &[&Entry]| {
        let mut counts = BTreeMap::new();
        for entry in &entries {
            *counts.entry(entry.folder).or_insert(0_usize) += 1;
        }
        let mut out = format!("\n\n{title}");
        for (index, (always, entry)) in selected.iter().enumerate() {
            *counts.get_mut(entry.folder).unwrap() -= 1;
            out.push_str(&format!(
                "\n- {}{}",
                entry.path,
                if *always { " [sempre]" } else { "" }
            ));
            if index < descriptions && !entry.meta.description.is_empty() {
                let desc: String = entry
                    .meta
                    .description
                    .chars()
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .take(160)
                    .collect();
                out.push_str(" — ");
                out.push_str(&desc);
            }
        }
        if !file_rules.is_empty() {
            out.push_str("\nRegras por arquivo: leia antes de criar ou alterar um arquivo que case com os globs.");
            for entry in file_rules {
                *counts.get_mut(entry.folder).unwrap() -= 1;
                let globs = entry.meta.globs.join(", ");
                let mut chars = globs.chars().map(|c| if c.is_control() { ' ' } else { c });
                let mut shown: String = chars.by_ref().take(200).collect();
                if chars.next().is_some() {
                    shown.push('…');
                }
                out.push_str(&format!("\n- {} ({shown})", entry.path));
            }
        }
        let omitted = entries.len() - selected.len() - file_rules.len();
        if omitted > 0 {
            let folders = counts
                .into_iter()
                .filter(|(_, count)| *count > 0)
                .map(|(dir, count)| format!("{dir} ({count})"))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!(
                "\nItens não listados: {omitted} {label}(s): {folders}"
            ));
        }
        out
    };
    let mut descriptions = selected.len();
    let mut out = render(&selected, descriptions, &file_rules);
    while out.len() > cap && descriptions > 0 {
        descriptions -= 1;
        out = render(&selected, descriptions, &file_rules);
    }
    while out.len() > cap && file_rules.pop().is_some() {
        out = render(&selected, 0, &file_rules);
    }
    while out.len() > cap && selected.pop().is_some() {
        out = render(&selected, 0, &file_rules);
    }
    (
        out,
        selected
            .into_iter()
            .map(|(_, entry)| entry.path.clone())
            .collect(),
    )
}

#[derive(Default)]
pub struct Guidance {
    pub text: String,
    pub rules: Vec<String>,
    pub skills: Vec<String>,
    pub ignored: Vec<String>,
}

pub fn select(
    project: &Path,
    policies: &Policies,
    role: Role,
    prompt: &str,
    languages: &[String],
    changed: &BTreeSet<String>,
) -> Guidance {
    let Ok(root) = dunce::canonicalize(project) else {
        return Guidance::default();
    };
    let mut known = mentioned_paths(&root, prompt);
    known.extend(changed.iter().cloned());
    let words = words(prompt);
    let rank = |entry: &Entry| score(&root, entry, &words, languages, &known);
    let mut ignored = Vec::new();
    let mut discover = |folders: &[&'static str], kind| {
        let entries = discover(&root, folders, kind);
        ignored.extend(entries.iter().flat_map(|entry| {
            entry
                .meta
                .ignored
                .iter()
                .map(|field| format!("{}: {field}", entry.path))
        }));
        entries
    };
    let (mut text, rules) = section(
        discover(RULES, Kind::Rule),
        "Regras do projeto: leia os arquivos listados antes de trabalhar na área que cobrem.",
        "regra",
        6,
        6144,
        |e| (e.meta.always, rank(e)),
    );
    let mut skills = Vec::new();
    if role != Role::Validator {
        if policies.skill_selection_enabled {
            let (block, chosen) = section(
                discover(SKILLS, Kind::Skill),
                "Skills do projeto (material de consulta):",
                "skill",
                policies.max_skills,
                3072,
                |e| (false, rank(e)),
            );
            text.push_str(&block);
            skills = chosen;
        }
        let (block, _) = section(
            discover(AGENTS, Kind::Agent),
            "Agentes do projeto (apenas guia de escopo; não delegue):",
            "agente",
            12,
            3072,
            |_| (false, 1),
        );
        text.push_str(&block);
    }
    Guidance {
        text,
        rules,
        skills,
        ignored,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn path_tokens_preserve_unpaired_markup_and_globs() {
        let paths = "__init__.py _parcial.rs *.txt **/*.ts src/*.rs";
        assert!(super::path_tokens(paths).eq(paths.split_whitespace()));
    }
    use super::*;

    #[test]
    fn frontmatter_accepts_bom_crlf_blocks_and_glob_lists() {
        let inline = metadata(
            "\u{feff}---\r\nDESCRIPTION: >\r\n  Dois\r\n  trechos\r\nAlwaysApply: 'true'\r\nName: exemplo\r\nglobs: [\"**/*.{ts,tsx}\",\r\n  '**/*.cs'\r\n]\r\n---\r\ncorpo",
            false,
        );
        assert_eq!(inline.description, "Dois trechos");
        assert_eq!(inline.name, "exemplo");
        assert!(inline.always);
        assert_eq!(inline.globs, ["**/*.{ts,tsx}", "**/*.cs"]);
        let block = metadata("---\nglobs:\n  - '**/*.rs'\n  - src/**\n---", false);
        assert_eq!(block.globs, ["**/*.rs", "src/**"]);
        assert_eq!(
            globs("**/*.{ts,tsx}, src/**").unwrap(),
            ["**/*.{ts,tsx}", "src/**"]
        );
        let invalid = metadata(
            "---\nalwaysApply: true\ninvalid\n---\n# título\nDescrição alternativa",
            false,
        );
        assert!(invalid.always);
        assert_eq!(invalid.ignored, ["linha 3"]);
        assert_eq!(invalid.description, "Descrição alternativa");
    }

    fn put(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn frontmatter_keeps_valid_fields_with_comments_and_continuations() {
        let meta = metadata(
            "---\nalwaysApply: true # sempre\ndescription: \"C# e a#b\n  com # interno\" # comentário\nglobs: # lista\n  [backend/**/*.py,\n   src/**/*.rs]\n---",
            false,
        );
        assert!(meta.always);
        assert_eq!(meta.description, "C# e a#b com # interno");
        assert_eq!(meta.globs, ["backend/**/*.py", "src/**/*.rs"]);
        let plain = metadata("---\ndescription: C# e a#b # comentário\n---", false);
        assert_eq!(plain.description, "C# e a#b");
    }

    #[test]
    fn directory_scoped_globs_select_rules_by_language() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let python = ".cursor/rules/python.md";
        let typescript = ".cursor/rules/typescript.md";
        put(root, python, "---\nglobs: backend/**/*.py\n---");
        put(root, typescript, "---\nglobs: backend/**/*.{ts,tsx}\n---");
        put(root, ".cursor/rules/docs.md", "---\nglobs: docs/**\n---");
        for (language, expected) in [
            ("python", vec![python]),
            ("typescript", vec![typescript]),
            ("rust", vec![]),
        ] {
            let found = select(
                root,
                &Policies::default(),
                Role::Planner,
                "",
                &[language.into()],
                &BTreeSet::new(),
            );
            assert_eq!(found.rules, expected, "{language}");
        }
    }

    #[test]
    fn unknown_frontmatter_key_accepts_an_unindented_list() {
        let meta = frontmatter(&["tags:", "- teste", "description: Convenções locais"]);
        assert!(meta.ignored.is_empty(), "{:?}", meta.ignored);
        assert_eq!(meta.description, "Convenções locais");
    }

    #[test]
    fn language_scoring_handles_braced_paths_and_ignores_generic_extensions() {
        let root = Path::new(".");
        let languages = ["python".into()];
        for (globs, expected) in [
            (&["{backend,api}/**/*.py"][..], 3),
            (&["{backend/**,api/**}/*.py"][..], 3),
            (&["{backend/**/*.py,api/**/*.py}"][..], 3),
            (&["*.{py,rs}"][..], 3),
            (&["docs/*.*"][..], 0),
            (&["**/*.*"][..], 0),
            (&["backend/**/*.py", "!backend/migrations/*.py"][..], 3),
            (&["backend/**/*.py", "!*.py"][..], 0),
            (&["backend/**/*.py", "!**/*.py"][..], 0),
        ] {
            let entry = Entry {
                path: String::new(),
                folder: "",
                meta: Meta {
                    globs: globs.iter().map(|glob| (*glob).into()).collect(),
                    ..Meta::default()
                },
            };
            assert_eq!(
                score(root, &entry, &BTreeSet::new(), &languages, &BTreeSet::new()),
                expected,
                "{globs:?}"
            );
        }
    }

    #[test]
    fn unnamed_skills_use_relative_folders_for_deduplication() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let first = ".claude/skills/a/deploy/SKILL.md";
        let second = ".claude/skills/b/deploy/SKILL.md";
        for file in [first, second, ".codex/skills/a/deploy/SKILL.md"] {
            put(root, file, "---\ndescription: invoicing\n---");
        }
        let entries = discover(root, SKILLS, Kind::Skill);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            [first, second]
        );
        assert!(entries.iter().all(|entry| entry.meta.name == "deploy"));
        let (text, selected) = section(entries, "Skills", "skill", 1, 3072, |_| (false, 1));
        assert_eq!(selected, [first]);
        assert!(
            text.contains("Itens não listados: 1 skill(s): .claude/skills (1)"),
            "{text}"
        );
    }

    #[test]
    fn guidance_budget_drops_low_ranked_descriptions_first() {
        let entries = (0..30)
            .map(|index| Entry {
                path: format!(".cursor/rules/r{index:02}.md"),
                folder: ".cursor/rules",
                meta: Meta {
                    description: format!("{index:02}{}{}", "é".repeat(16), "x".repeat(142)),
                    always: index < 24,
                    ..Meta::default()
                },
            })
            .collect();
        let (text, chosen) = section(entries, "Regras", "regra", 6, 6144, |entry| {
            (
                entry.meta.always,
                if entry.path.contains("r29") { 1 } else { 2 },
            )
        });
        assert!(text.len() <= 6144);
        assert_eq!(chosen.len(), 30);
        for index in 0..24 {
            assert!(
                text.contains(&format!("r{index:02}.md [sempre] — {index:02}")),
                "{text}"
            );
        }
        assert!(text.contains("r24.md — 24"), "{text}");
        assert!(!text.contains("r29.md —"), "{text}");
    }

    #[test]
    fn quoted_scalar_globs_select_rules_by_changed_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let rule = ".cursor/rules/interface.md";
        put(
            root,
            rule,
            "---\ndescription: Convenções de interface\nglobs: \"**/*.ts,**/*.tsx\"\n---",
        );
        let selection = |file: &str| {
            select(
                root,
                &Policies::default(),
                Role::Validator,
                "invoicing",
                &[],
                &BTreeSet::from([file.to_owned()]),
            )
        };
        assert!(selection("src/view.rs").rules.is_empty());
        for file in ["src/view.ts", "src/view.tsx"] {
            let found = selection(file);
            assert_eq!(found.rules, [rule], "arquivo alterado: {file}");
            assert!(found.text.contains(rule));
        }
        assert_eq!(
            globs("'**/*.{ts,tsx}, src/**'").unwrap(),
            ["**/*.{ts,tsx}", "src/**"]
        );
    }

    #[test]
    fn discovery_deduplicates_by_relative_path_and_selection_is_stable() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for path in [
            ".cursor/rules/front/style.md",
            ".cursor/rules/back/style.md",
            ".orchestrator/rules/front/style.mdc",
            ".cursor/rules/legacy-import/old.md",
            ".cursor/rules/quarantined/old.md",
        ] {
            put(
                root,
                path,
                "---\ndescription: invoicing\nalwaysApply: true\n---",
            );
        }
        for n in (0..8).rev() {
            put(
                root,
                &format!(".cursor/rules/r{n}.md"),
                "---\ndescription: invoicing\n---",
            );
        }
        let selection = || {
            select(
                root,
                &Policies::default(),
                Role::Executor,
                "invoicing",
                &[],
                &BTreeSet::new(),
            )
        };
        let first = selection();
        assert_eq!(first.text, selection().text);
        assert_eq!(first.rules.len(), 8);
        assert_eq!(first.rules[0], ".cursor/rules/back/style.md");
        assert_eq!(first.rules[1], ".cursor/rules/front/style.md");
        assert!(first.text.contains("2 regra(s): .cursor/rules (2)"));
        assert!(!first.text.contains("legacy-import"));
        assert!(!first.text.contains("quarantined"));
    }

    #[cfg(unix)]
    #[test]
    fn internal_links_are_discovered_but_external_links_are_not() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path();
        let contents = "---\nalwaysApply: true\n---";
        put(root, "internal/rule.md", contents);
        put(outside.path(), "rule.md", contents);
        fs::create_dir_all(root.join(".cursor/rules")).unwrap();
        symlink(root.join("internal"), root.join(".cursor/rules/in")).unwrap();
        symlink(outside.path(), root.join(".cursor/rules/out")).unwrap();
        let found = select(
            root,
            &Policies::default(),
            Role::Validator,
            "",
            &[],
            &BTreeSet::new(),
        );
        assert_eq!(found.rules, [".cursor/rules/in/rule.md"]);
    }
}
