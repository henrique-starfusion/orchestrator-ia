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

fn frontmatter(lines: &[&str]) -> Option<Meta> {
    let mut meta = Meta::default();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let (key, value) = line.split_once(':')?;
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        let start = i;
        while i < lines.len()
            && (lines[i].starts_with(char::is_whitespace)
                || lines[i].trim_start().starts_with('-')
                || (key == "globs" && lines[i].trim() == "]"))
        {
            i += 1;
        }
        let extra = &lines[start..i];
        match key.as_str() {
            "name" => meta.name = scalar(value)?.to_owned(),
            "description" if value.starts_with(['>', '|']) => {
                meta.description = extra.iter().map(|s| s.trim()).collect::<Vec<_>>().join(" ")
            }
            "description" => meta.description = scalar(value)?.to_owned(),
            "alwaysapply" => meta.always = scalar(value)?.eq_ignore_ascii_case("true"),
            "globs" if value.is_empty() => {
                for item in extra.iter().filter(|s| !s.trim().is_empty()) {
                    meta.globs
                        .push(scalar(item.trim().strip_prefix('-')?)?.to_owned());
                }
            }
            "globs" => {
                let joined = std::iter::once(value)
                    .chain(extra.iter().map(|s| s.trim()))
                    .collect::<Vec<_>>()
                    .join(" ");
                meta.globs = globs(&joined)?;
            }
            _ => (),
        }
    }
    Some(meta)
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
        meta = frontmatter(&lines[1..end]).unwrap_or_default();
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
                    .and_then(Path::file_name)
                    .map_or_else(|| shown.clone(), |s| s.to_string_lossy().into_owned()),
                Kind::Agent => shown.clone(),
            };
            if seen.insert(key.to_lowercase()) {
                if meta.name.is_empty() {
                    meta.name = key;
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

fn words(text: &str) -> BTreeSet<String> {
    const STOP: &str = "para como sobre todos todas quando porque projeto arquivo arquivos usar deve esse essa isso mais pode fazer regra regras padrao padrão padroes padrões with that this from your have will";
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

fn score(
    root: &Path,
    entry: &Entry,
    prompt: &BTreeSet<String>,
    languages: &[String],
    changed: &BTreeSet<String>,
) -> usize {
    let relevant = words(&format!("{} {}", entry.meta.name, entry.meta.description))
        .intersection(prompt)
        .count();
    let mut builder = GitignoreBuilder::new(root);
    for glob in &entry.meta.globs {
        let _ = builder.add_line(None, glob);
    }
    let Ok(patterns) = builder.build() else {
        return relevant;
    };
    let matches = |path: &str| patterns.matched(path, false).is_ignore();
    let language_match = languages
        .iter()
        .flat_map(|lang| extensions(lang))
        .any(|ext| matches(&format!("sample.{ext}")) || matches(&format!("src/sample.{ext}")));
    relevant
        + 3 * usize::from(language_match)
        + 10_000 * usize::from(changed.iter().any(|file| matches(file)))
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
            if *always {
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
    let render = |selected: &[(bool, &Entry)], descriptions: bool| {
        let mut counts = BTreeMap::new();
        for entry in &entries {
            *counts.entry(entry.folder).or_insert(0_usize) += 1;
        }
        let mut out = format!("\n\n{title}");
        for (always, entry) in selected {
            *counts.get_mut(entry.folder).unwrap() -= 1;
            out.push_str(&format!(
                "\n- {}{}",
                entry.path,
                if *always { " [sempre]" } else { "" }
            ));
            if descriptions && !entry.meta.description.is_empty() {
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
        if entries.len() > selected.len() {
            let folders = counts
                .into_iter()
                .filter(|(_, count)| *count > 0)
                .map(|(dir, count)| format!("{dir} ({count})"))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!(
                "\nItens não listados: {} {label}(s): {folders}",
                entries.len() - selected.len()
            ));
        }
        out
    };
    let mut out = render(&selected, true);
    if out.len() > cap {
        out = render(&selected, false);
        while out.len() > cap && selected.pop().is_some() {
            out = render(&selected, false);
        }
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
    let words = words(prompt);
    let rank = |entry: &Entry| score(&root, entry, &words, languages, changed);
    let (mut text, rules) = section(
        discover(&root, RULES, Kind::Rule),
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
                discover(&root, SKILLS, Kind::Skill),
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
            discover(&root, AGENTS, Kind::Agent),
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
    }
}

#[cfg(test)]
mod tests {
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
        assert!(!invalid.always);
        assert_eq!(invalid.description, "Descrição alternativa");
    }

    fn put(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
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
