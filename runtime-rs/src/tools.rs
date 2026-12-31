//! Ferramentas que o modelo pode pedir e que rodam nesta máquina.
//!
//! As de arquivo ficam presas ao projeto. `run_command` não: um comando de shell
//! alcança o que o usuário alcança, como já acontecia com as CLIs. Por isso ele só
//! é oferecido aos papéis que escrevem.

use crate::{ai_host, process, scope};
use regex::RegexBuilder;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

/// O ai-host limita catálogo e argumentos a 64 KiB; o resultado segue a mesma ordem de grandeza.
const MAX_RESULT: usize = 48 * 1024;
const MAX_FILE: u64 = 8 * 1024 * 1024;
const MAX_ENTRIES: usize = 500;
const MAX_LINE: usize = 400;
const DEFAULT_COMMAND_SECS: u64 = 120;
const MAX_COMMAND_SECS: u64 = 900;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    ReadOnly,
    /// Também edita arquivos e roda comandos.
    Write,
}

pub struct Toolbox {
    root: PathBuf,
    access: Access,
    scope: Vec<String>,
    written: BTreeSet<String>,
    effect: Option<Effect>,
}

/// O que a última chamada fez, para acompanhamento. Um comando que sai com erro também devolve
/// `Ok` ao modelo, então só o resultado da chamada não diz se ele falhou.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Created,
    Changed,
    Command { code: Option<i32>, timed_out: bool },
}

type ToolResult = Result<String, String>;

#[derive(Deserialize)]
struct ReadArgs {
    path: String,
    start_line: Option<usize>,
    max_lines: Option<usize>,
}
#[derive(Deserialize)]
struct ListArgs {
    path: Option<String>,
}
#[derive(Deserialize)]
struct SearchArgs {
    pattern: String,
    path: Option<String>,
}
#[derive(Deserialize)]
struct ReplaceArgs {
    path: String,
    old_text: String,
    new_text: String,
}
#[derive(Deserialize)]
struct WriteArgs {
    path: String,
    content: String,
}
#[derive(Deserialize)]
struct CommandArgs {
    command: String,
    timeout_seconds: Option<u64>,
}

impl Toolbox {
    pub fn new(project: &Path, access: Access) -> std::io::Result<Self> {
        Ok(Self {
            root: dunce::canonicalize(project)?,
            access,
            scope: Vec::new(),
            written: BTreeSet::new(),
            effect: None,
        })
    }

    pub fn with_scope(mut self, declared: &[String]) -> Self {
        self.scope = scope::normalize(declared);
        self
    }

    /// Efeito da última chamada. `None` se ela só leu ou não chegou a executar.
    pub fn effect(&self) -> Option<Effect> {
        self.effect
    }

    /// Arquivos gravados pelas ferramentas de edição, relativos ao projeto.
    pub fn written(&self) -> &BTreeSet<String> {
        &self.written
    }

    pub fn definitions(&self) -> Vec<Value> {
        let text = json!({"type": "string"});
        let count = json!({"type": "integer", "minimum": 1});
        let tool = |name: &str, description: &str, properties: Value, required: Value| {
            json!({
                "type": "function", "name": name, "description": description, "strict": false,
                "parameters": {
                    "type": "object", "properties": properties, "required": required,
                    "additionalProperties": false,
                },
            })
        };
        let mut tools = vec![
            tool(
                "read_file",
                "Lê um arquivo de texto do projeto, com as linhas numeradas. Arquivos longos vêm em partes: continue com start_line.",
                json!({"path": text, "start_line": count, "max_lines": count}),
                json!(["path"]),
            ),
            tool(
                "list_files",
                "Lista os arquivos do projeto ou de uma pasta, sem os ignorados pelo git.",
                json!({"path": text}),
                json!([]),
            ),
            tool(
                "search",
                "Procura uma expressão regular nos arquivos do projeto. Devolve caminho, linha e trecho.",
                json!({"pattern": text, "path": text}),
                json!(["pattern"]),
            ),
        ];
        if self.access == Access::Write {
            let shell = if cfg!(windows) { "PowerShell" } else { "sh" };
            tools.extend([
                tool(
                    "replace_in_file",
                    "Troca um trecho de um arquivo. old_text precisa aparecer exatamente uma vez, sem os números de linha.",
                    json!({"path": text, "old_text": text, "new_text": text}),
                    json!(["path", "old_text", "new_text"]),
                ),
                tool(
                    "write_file",
                    "Cria um arquivo ou substitui todo o conteúdo, até 40 KiB por chamada. Para alterar parte de um arquivo, use replace_in_file.",
                    json!({"path": text, "content": text}),
                    json!(["path", "content"]),
                ),
                tool(
                    "run_command",
                    &format!("Roda um comando em {shell} na raiz do projeto, sem entrada interativa. Prazo padrão de {DEFAULT_COMMAND_SECS} s."),
                    json!({"command": text, "timeout_seconds": {"type": "integer", "minimum": 1, "maximum": MAX_COMMAND_SECS}}),
                    json!(["command"]),
                ),
            ]);
        }
        tools
    }

    /// Executa uma chamada. A falha volta ao modelo como texto, para ele corrigir.
    /// `left` é o que resta do prazo do agente.
    pub fn call(&mut self, name: &str, arguments: &str, left: Duration) -> ToolResult {
        fn args<'a, T: Deserialize<'a>>(raw: &'a str) -> Result<T, String> {
            serde_json::from_str(raw).map_err(|e| format!("argumentos inválidos: {e}"))
        }
        self.effect = None;
        let writes = matches!(name, "replace_in_file" | "write_file" | "run_command");
        if writes && self.access != Access::Write {
            return Err(format!("{name} não está disponível para este papel"));
        }
        match name {
            "read_file" => self.read(args(arguments)?),
            "list_files" => self.list(args(arguments)?),
            "search" => self.search(args(arguments)?),
            "replace_in_file" => self.replace(args(arguments)?),
            "write_file" => self.write(args(arguments)?),
            "run_command" => self.command(args(arguments)?, left),
            _ => Err(format!("ferramenta desconhecida: {name}")),
        }
    }

    /// Caminho real dentro do projeto. Segue links antes de comparar, então um
    /// link que aponta para fora também é recusado.
    fn locate(&self, raw: &str) -> Result<PathBuf, String> {
        let outside = || format!("caminho fora do projeto: {raw}");
        let mut path = PathBuf::new();
        // Normaliza `.` e `..` sem depender de o arquivo existir.
        for part in self.root.join(raw.trim()).components() {
            match part {
                Component::CurDir => {}
                Component::ParentDir => {
                    if !path.pop() {
                        return Err(outside());
                    }
                }
                other => path.push(other),
            }
        }
        let mut existing = path.as_path();
        // `symlink_metadata`: um link quebrado existe e não pode ser pulado.
        while fs::symlink_metadata(existing).is_err() {
            existing = existing.parent().ok_or_else(outside)?;
        }
        let real = dunce::canonicalize(existing).map_err(|_| outside())?;
        let rest = path.strip_prefix(existing).map_err(|_| outside())?;
        let full = if rest.as_os_str().is_empty() {
            real
        } else {
            real.join(rest)
        };
        if full.starts_with(&self.root) {
            Ok(full)
        } else {
            Err(outside())
        }
    }

    fn relative(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    }

    /// `locate` para escrita: preserva o histórico do git e o banco do orquestrador.
    fn locate_for_write(&self, raw: &str) -> Result<PathBuf, String> {
        let path = self.locate(raw)?;
        let relative = self.relative(&path).to_lowercase();
        if relative.is_empty()
            || relative.split('/').any(|part| part == ".git")
            || relative.starts_with(".orchestrator/data/")
        {
            return Err(format!("escrita não permitida em {raw}"));
        }
        if !self.scope.is_empty() {
            let relative = path
                .strip_prefix(&self.root)
                .expect("caminho dentro do projeto");
            let relative = relative
                .to_str()
                .ok_or_else(|| format!("caminho resolvido sem representação UTF-8: {raw}"))?;
            let relative = if cfg!(windows) {
                relative.replace('\\', "/")
            } else {
                relative.to_owned()
            };
            if !scope::outside(std::iter::once(&relative), &self.scope).is_empty() {
                return Err(format!(
                    "escrita recusada fora do escopo declarado: {raw:?} (caminho resolvido: {relative:?}). Termine o que cabe no escopo e devolva scope_needed com o caminho resolvido em scope_paths."
                ));
            }
        }
        Ok(path)
    }

    fn read(&self, a: ReadArgs) -> ToolResult {
        let (text, note) = read_any(&self.locate(&a.path)?)?;
        let start = a.start_line.unwrap_or(1).max(1);
        let limit = a.max_lines.unwrap_or(usize::MAX);
        let total = text.lines().count();
        let mut out = note.to_owned();
        let mut next = start;
        for (i, line) in text.lines().enumerate().skip(start - 1).take(limit) {
            let line = format!("{}\t{line}\n", i + 1);
            if out.len() + line.len() > MAX_RESULT {
                if next == start {
                    out.push_str(clip(&line, MAX_RESULT));
                    out.push_str("\n[linha cortada]\n");
                    next = i + 2;
                }
                break;
            }
            out.push_str(&line);
            next = i + 2;
        }
        if next <= total {
            out.push_str(&format!(
                "[{total} linhas; continue com start_line={next}]\n"
            ));
        }
        Ok(if out.is_empty() {
            format!("[nada a mostrar; o arquivo tem {total} linhas]")
        } else {
            out
        })
    }

    fn walk(&self, path: Option<&str>) -> Result<impl Iterator<Item = PathBuf> + use<>, String> {
        let start = self.locate(path.unwrap_or("."))?;
        if !start.exists() {
            return Err(format!("não existe: {}", path.unwrap_or(".")));
        }
        Ok(ignore::WalkBuilder::new(start)
            .hidden(false)
            .filter_entry(|e| e.file_name() != ".git")
            .sort_by_file_path(Path::cmp)
            .build()
            .flatten()
            .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            .map(|e| e.into_path()))
    }

    fn list(&self, a: ListArgs) -> ToolResult {
        let files = self.walk(a.path.as_deref())?.map(|p| self.relative(&p));
        Ok(join_bounded(files))
    }

    fn search(&self, a: SearchArgs) -> ToolResult {
        let regex = RegexBuilder::new(&a.pattern)
            .size_limit(1 << 20)
            .build()
            .map_err(|e| format!("expressão inválida: {e}"))?;
        let hits = self.walk(a.path.as_deref())?.flat_map(|path| {
            let name = self.relative(&path);
            let (text, _) = read_any(&path).unwrap_or_default(); // binário ou grande demais
            text.lines()
                .enumerate()
                .filter(|(_, line)| regex.is_match(line))
                .map(|(i, line)| format!("{name}:{}: {}", i + 1, clip(line.trim(), MAX_LINE)))
                .collect::<Vec<_>>()
        });
        Ok(join_bounded(hits))
    }

    fn replace(&mut self, a: ReplaceArgs) -> ToolResult {
        let path = self.locate_for_write(&a.path)?;
        let text = read_text(&path)?;
        let (mut old, mut new) = (a.old_text, a.new_text);
        if old.is_empty() {
            return Err("old_text vazio".into());
        }
        // O modelo não vê o `\r`: adapta o trecho ao fim de linha do arquivo. Em arquivo
        // misto o trecho pode estar na parte que já usa `\n`.
        if text.contains("\r\n") && !old.contains('\r') && !text.contains(&old) {
            old = old.replace('\n', "\r\n");
            new = to_crlf(&new);
        } else if text.contains("\r\n") && !old.contains('\n') && !has_bare_lf(&text) {
            new = to_crlf(&new);
        }
        match text.matches(&old).count() {
            0 => return Err("old_text não encontrado; leia o arquivo de novo".into()),
            1 => {}
            n => {
                return Err(format!(
                    "old_text aparece {n} vezes; inclua mais linhas em volta"
                ));
            }
        }
        self.store(&path, &text.replacen(&old, &new, 1))
    }

    fn write(&mut self, a: WriteArgs) -> ToolResult {
        let path = self.locate_for_write(&a.path)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        // Reescrever um arquivo não pode trocar o fim de linha nem perder o BOM dele: o
        // modelo não viu nenhum dos dois, e o diff viraria o arquivo inteiro.
        let mut content = a.content;
        if path.is_file() {
            let old = read_text(&path)?;
            if old.contains("\r\n") && !has_bare_lf(&old) {
                content = to_crlf(&content);
            }
            if old.starts_with(BOM) && !content.starts_with(BOM) {
                content.insert(0, BOM);
            }
        }
        self.store(&path, &content)
    }

    fn store(&mut self, path: &Path, content: &str) -> ToolResult {
        let existed = path.exists();
        fs::write(path, content).map_err(|e| e.to_string())?;
        self.effect = Some(if existed {
            Effect::Changed
        } else {
            Effect::Created
        });
        let name = self.relative(path);
        self.written.insert(name.clone());
        Ok(format!("gravado: {name}"))
    }

    fn command(&mut self, a: CommandArgs, left: Duration) -> ToolResult {
        let seconds = a
            .timeout_seconds
            .unwrap_or(DEFAULT_COMMAND_SECS)
            .clamp(1, MAX_COMMAND_SECS);
        let limit = Duration::from_secs(seconds).min(left);
        let mut command = if cfg!(windows) {
            let mut c = Command::new("powershell");
            // Sem isto o PowerShell 5 escreve na codepage do console e os acentos se perdem.
            let script = format!(
                "[Console]::OutputEncoding = [Text.Encoding]::UTF8; {}",
                a.command
            );
            c.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", &a.command]);
            c
        };
        ai_host::hide_credentials(&mut command);
        command
            .current_dir(&self.root)
            // O comando não pode abrir outra orquestração dentro desta.
            .env("ORCHESTRATOR_CHILD_AGENT", "1");
        let keep = MAX_RESULT as u64 / 2;
        let output = process::run(&mut command, limit, Some(keep)).map_err(|e| e.to_string())?;
        self.effect = Some(Effect::Command {
            code: output.code,
            timed_out: output.timed_out,
        });
        let outcome = match output.code {
            _ if output.timed_out => format!("encerrado após {} s", limit.as_secs()),
            Some(code) => format!("código de saída {code}"),
            None => "encerrado por sinal".into(),
        };
        let mut text = format!("[{outcome}]\n");
        for (label, bytes) in [("stdout", &output.stdout), ("stderr", &output.stderr)] {
            if !bytes.is_empty() {
                let cut = if bytes.len() as u64 == keep {
                    ", só o final"
                } else {
                    ""
                };
                text.push_str(&format!(
                    "--- {label}{cut}\n{}\n",
                    String::from_utf8_lossy(bytes)
                ));
            }
        }
        Ok(text)
    }
}

const BOM: char = '\u{feff}';

fn to_crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

/// Alguma linha termina só com `\n`.
fn has_bare_lf(text: &str) -> bool {
    text.split_inclusive('\n')
        .any(|line| line.ends_with('\n') && !line.ends_with("\r\n"))
}

/// Texto para ler ou procurar. Fonte antigo em Windows-1252 é comum: aparece com um aviso,
/// em vez de sumir da busca. Editá-lo aqui estragaria os acentos, então `read_text` o recusa.
fn read_any(path: &Path) -> Result<(String, &'static str), String> {
    let bytes = read_bytes(path)?;
    match String::from_utf8(bytes) {
        Ok(text) => Ok((text, "")),
        Err(error) if error.as_bytes().contains(&0) => Err("arquivo binário".into()),
        Err(error) => Ok((
            String::from_utf8_lossy(error.as_bytes()).into_owned(),
            "[não é UTF-8: \u{fffd} marca o que não deu para ler; replace_in_file e write_file \
             recusam este arquivo]\n",
        )),
    }
}

fn read_text(path: &Path) -> ToolResult {
    String::from_utf8(read_bytes(path)?).map_err(|_| "o arquivo não é texto UTF-8".into())
}

fn read_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("não é um arquivo".into());
    }
    if meta.len() > MAX_FILE {
        return Err(format!("arquivo de {} bytes, grande demais", meta.len()));
    }
    if crate::workspace::is_database(path) {
        return Err("o banco do orquestrador não pode ser lido como arquivo".into());
    }
    fs::read(path).map_err(|e| e.to_string())
}

fn clip(text: &str, max: usize) -> &str {
    &text[..text.floor_char_boundary(max)]
}

fn join_bounded(lines: impl Iterator<Item = String>) -> String {
    let mut out = String::new();
    for (i, line) in lines.enumerate() {
        if i == MAX_ENTRIES || out.len() + line.len() > MAX_RESULT {
            out.push_str("[há mais resultados; restrinja o caminho ou o padrão]\n");
            break;
        }
        out.push_str(&line);
        out.push('\n');
    }
    if out.is_empty() {
        "[nenhum resultado]".into()
    } else {
        out
    }
}
