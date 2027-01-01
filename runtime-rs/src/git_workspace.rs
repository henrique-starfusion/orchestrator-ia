//! O que mudou no projeto desde o início da task (`execution/git_workspace.py`).
//!
//! Une duas fontes: o que está sujo na árvore e o que foi commitado desde o
//! baseline. O Python só tem a primeira, por isso a entrega commitada pelo
//! executor some da lista e a task sai INCOMPLETE (issue #30).

use crate::process;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const GIT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Deserialize, Serialize)]
struct Snapshot {
    /// Raiz do repositório. Os caminhos do git são relativos a ela, e não ao
    /// projeto, quando o projeto é uma subpasta.
    root: PathBuf,
    /// Pasta do projeto dentro do repositório ("" na raiz, "sub/pasta/" abaixo dela).
    inside: String,
    /// `None` em repositório ainda sem commit.
    head: Option<String>,
    status: BTreeMap<String, String>,
    /// Conteúdo só do que já estava sujo: distingue uma nova edição com o mesmo
    /// código de status sem varrer a árvore inteira (bug-116).
    hashes: BTreeMap<String, String>,
}

/// Estado no início da task. Inclui repositórios que são filhos imediatos do
/// projeto, pois o `git status` da raiz não desce neles (bug-047).
#[derive(Deserialize, Serialize)]
pub struct Baseline {
    repos: Vec<(String, Snapshot)>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Changes {
    pub files: BTreeSet<String>,
    pub warnings: Vec<String>,
}

impl Baseline {
    pub fn capture(project: &Path) -> Self {
        let mut prefixes = vec![String::new()];
        prefixes.extend(nested_repos(project).iter().map(|name| format!("{name}/")));
        let snapshots = parallel(&prefixes, |prefix| Snapshot::take(&project.join(prefix)));
        let repos = prefixes.into_iter().zip(snapshots);
        Self {
            repos: repos.filter_map(|(p, s)| Some((p, s?))).collect(),
        }
    }

    pub fn is_available(&self) -> bool {
        !self.repos.is_empty()
    }

    /// Diff dos arquivos versionados de `files` desde o baseline, commitados ou não.
    pub fn diff(&self, files: &BTreeSet<String>) -> String {
        let mut text = String::new();
        for (prefix, snapshot) in &self.repos {
            let dir = snapshot.root.join(&snapshot.inside);
            let paths: Vec<&str> = files
                .iter()
                .filter(|f| {
                    // O arquivo do repositório filho não é do pai.
                    !prefix.is_empty()
                        || !self
                            .repos
                            .iter()
                            .any(|(p, _)| !p.is_empty() && f.starts_with(p))
                })
                .filter_map(|f| f.strip_prefix(prefix.as_str()))
                .collect();
            // Em lotes: a linha de comando do Windows tem limite.
            for batch in paths.chunks(100) {
                let mut args = vec![
                    "--literal-pathspecs",
                    "diff",
                    "--relative",
                    "--no-color",
                    "--no-ext-diff",
                    // A configuração do usuário pode trocar ou tirar os prefixos.
                    "--src-prefix=a/",
                    "--dst-prefix=b/",
                ];
                args.push(snapshot.head.as_deref().unwrap_or("--cached"));
                args.push("--");
                args.extend(batch);
                text.push_str(&git(&dir, &args).unwrap_or_default());
            }
        }
        text
    }

    /// Entre os caminhos detectados, quais não existiam no início do agente.
    pub(crate) fn created(&self, files: &BTreeSet<String>) -> BTreeSet<String> {
        let mut created = BTreeSet::new();
        for (prefix, snapshot) in &self.repos {
            let outside = "../".repeat(snapshot.inside.matches('/').count());
            let candidates: Vec<_> = files
                .iter()
                .filter_map(|file| {
                    let repo = self
                        .repos
                        .iter()
                        .filter(|(p, _)| file.starts_with(p))
                        .max_by_key(|(p, _)| p.len());
                    if repo.is_none_or(|(p, _)| p != prefix) {
                        return None;
                    }
                    let relative = file.strip_prefix(prefix.as_str())?;
                    let path = if !outside.is_empty() && relative.starts_with(&outside) {
                        relative.strip_prefix(&outside)?.to_owned()
                    } else {
                        format!("{}{relative}", snapshot.inside)
                    };
                    match snapshot.hashes.get(&path) {
                        Some(hash) if hash != "missing" => None,
                        Some(_) => {
                            created.insert(file.clone());
                            None
                        }
                        None => Some((file, path)),
                    }
                })
                .collect();
            for batch in candidates.chunks(100) {
                let listing = if let Some(head) = &snapshot.head {
                    let mut args = vec![
                        "--literal-pathspecs",
                        "ls-tree",
                        "-r",
                        "-z",
                        "--name-only",
                        head,
                        "--",
                    ];
                    args.extend(batch.iter().map(|(_, path)| path.as_str()));
                    let Some(listing) = git(&snapshot.root, &args) else {
                        continue;
                    };
                    listing
                } else {
                    String::new()
                };
                let existing: BTreeSet<_> = split_nul(&listing).collect();
                created.extend(
                    batch
                        .iter()
                        .filter(|(_, path)| !existing.contains(path.as_str()))
                        .map(|(file, _)| (*file).clone()),
                );
            }
        }
        created
    }

    pub fn changes(&self) -> Changes {
        let mut all = Changes::default();
        let found = parallel(&self.repos, |(_, snapshot)| snapshot.changes());
        for ((prefix, snapshot), (files, warning)) in self.repos.iter().zip(found) {
            let files = files.iter().map(|f| snapshot.project_relative(f));
            all.files.extend(files.map(|f| format!("{prefix}{f}")));
            all.warnings.extend(warning.map(|w| {
                let name = if prefix.is_empty() { "raiz" } else { prefix };
                format!("{name}: {w}")
            }));
        }
        all
    }
}

/// Aplica `work` a cada item, na ordem. O tempo aqui é quase todo de espera pelo git.
fn parallel<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    const THREADS: usize = 8;
    let work = &work;
    let mut results = Vec::with_capacity(items.len());
    for batch in items.chunks(THREADS) {
        std::thread::scope(|scope| {
            let threads: Vec<_> = batch.iter().map(|i| scope.spawn(move || work(i))).collect();
            for thread in threads {
                results.push(
                    thread
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                );
            }
        });
    }
    results
}

impl Snapshot {
    fn take(dir: &Path) -> Option<Self> {
        let place = git(dir, &["rev-parse", "--show-toplevel", "--show-prefix"])?;
        let mut lines = place.lines();
        let root = PathBuf::from(lines.next()?);
        let inside = lines.next().unwrap_or_default().to_owned();
        let status = status(&root)?;
        let hashes = status
            .keys()
            .map(|path| (path.clone(), content_hash(&root.join(path))))
            .collect();
        Some(Self {
            head: head(&root),
            root,
            inside,
            status,
            hashes,
        })
    }

    /// De relativo ao repositório para relativo ao projeto.
    fn project_relative(&self, path: &str) -> String {
        path.strip_prefix(&self.inside).map_or_else(
            || format!("{}{path}", "../".repeat(self.inside.matches('/').count())),
            str::to_owned,
        )
    }

    fn changes(&self) -> (BTreeSet<String>, Option<String>) {
        let Some(now) = status(&self.root) else {
            return (
                BTreeSet::new(),
                Some("git status falhou; não sei o que mudou".into()),
            );
        };
        let mut files: BTreeSet<String> = now
            .into_iter()
            .filter(|(path, code)| self.status.get(path) != Some(code))
            .map(|(path, _)| path)
            .collect();
        let candidates: Vec<_> = self
            .hashes
            .iter()
            .filter(|(path, _)| !files.contains(*path))
            .collect();
        let changed = |entries: &[(&String, &String)]| {
            entries
                .iter()
                .filter_map(|&(path, old)| {
                    (content_hash(&self.root.join(path)) != *old).then_some(path.clone())
                })
                .collect::<Vec<_>>()
        };
        if candidates.len() < 16 {
            files.extend(changed(&candidates));
        } else {
            std::thread::scope(|scope| {
                let changed = &changed;
                let workers: Vec<_> = candidates
                    .chunks(candidates.len().div_ceil(4))
                    .map(|entries| scope.spawn(move || changed(entries)))
                    .collect();
                for worker in workers {
                    files.extend(worker.join().unwrap());
                }
            });
        }
        let mut warning = None;
        match self.committed() {
            // Arquivos sujos no baseline já foram comparados acima.
            Ok(paths) => files.extend(
                paths
                    .into_iter()
                    .filter(|path| !self.hashes.contains_key(path)),
            ),
            Err(message) => warning = Some(message.to_owned()),
        }
        (files, warning)
    }

    /// Arquivos commitados desde o baseline. Inclui commits de terceiros feitos no
    /// intervalo: o git não diz qual processo commitou, e o escopo da task é que filtra.
    fn committed(&self) -> Result<Vec<String>, &'static str> {
        const FAILED: &str = "git diff falhou; arquivos commitados ficaram de fora";
        let head = head(&self.root);
        if head == self.head {
            return Ok(vec![]);
        }
        let Some(new) = head else {
            return Err("o HEAD deixou de existir durante a task");
        };
        let listing = match &self.head {
            None => git(&self.root, &["ls-tree", "-r", "-z", "--name-only", &new]),
            Some(old) => {
                // Rebase, amend ou troca de branch: o diff traria trabalho alheio.
                if git(&self.root, &["merge-base", "--is-ancestor", old, &new]).is_none() {
                    return Err(
                        "o histórico foi reescrito ou a branch mudou durante a task; \
                         arquivos commitados ficaram de fora",
                    );
                }
                git(
                    &self.root,
                    &["diff", "--name-only", "-z", "--find-renames", old, &new],
                )
            }
        };
        Ok(split_nul(&listing.ok_or(FAILED)?)
            .map(str::to_owned)
            .collect())
    }
}

/// `None` se o git faltar, falhar ou estourar o prazo.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    // Sem fsmonitor: o daemon sobreviveria ao processo segurando os arquivos de saída.
    let mut command = Command::new("git");
    command
        .args(["-c", "core.fsmonitor=false"])
        // Nomes com acento saem legíveis no diff.
        .args(["-c", "core.quotepath=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
    let output = process::run_git_query(&mut command, GIT_TIMEOUT).ok()?;
    output
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn head(root: &Path) -> Option<String> {
    git(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).map(|s| s.trim().to_owned())
}

fn split_nul(text: &str) -> impl Iterator<Item = &str> {
    text.split('\0').filter(|s| !s.is_empty())
}

/// Caminho -> código de status. O `-z` traz os nomes crus; sem ele o git
/// escapa acentos ("a\303\247") e o caminho não existe no disco.
///
/// `--untracked-files=all`: sem ele uma pasta nova vira uma linha só, e um arquivo
/// criado dentro de uma pasta que já não era versionada passaria despercebido.
fn status(root: &Path) -> Option<BTreeMap<String, String>> {
    let text = git(
        root,
        &["status", "--porcelain", "-z", "--untracked-files=all"],
    )?;
    let mut entries = split_nul(&text);
    let mut map = BTreeMap::new();
    while let Some(entry) = entries.next() {
        let (Some(code), Some(path)) = (entry.get(..2), entry.get(3..)) else {
            continue;
        };
        if code.contains(['R', 'C']) {
            entries.next(); // nome antigo
        }
        map.insert(path.to_owned(), code.to_owned());
    }
    Some(map)
}

pub(crate) fn content_hash(path: &Path) -> String {
    let hash = |bytes: &[u8]| {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    if crate::workspace::is_database(path) {
        return "database".into();
    }
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => "missing".into(),
        Err(e) => format!("unreadable:{:?}", e.kind()),
        Ok(meta) if meta.is_symlink() => match fs::read_link(path) {
            Ok(target) => format!("symlink:{}", hash(target.to_string_lossy().as_bytes())),
            Err(e) => format!("unreadable:{:?}", e.kind()),
        },
        Ok(meta) if !meta.is_file() => "non-file".into(),
        Ok(_) => {
            let mut hasher = Sha256::new();
            match fs::File::open(path)
                .and_then(|mut f| io::copy(&mut f, &mut HashWriter(&mut hasher)))
            {
                Ok(_) => format!(
                    "file:{}",
                    hasher
                        .finalize()
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>()
                ),
                Err(e) => format!("unreadable:{:?}", e.kind()),
            }
        }
    }
}

struct HashWriter<'a>(&'a mut Sha256);

impl io::Write for HashWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn nested_repos(project: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(project) else {
        return vec![];
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.file_name() != ".git" && e.path().join(".git").exists())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}
