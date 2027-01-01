//! Tarefa interrompida no meio: quem a executa morreu, mas ela pode continuar.
//!
//! O dono segura uma trava de arquivo, que o sistema solta quando o processo acaba, seja como
//! for. O que só existia na memória dele fica em um arquivo ao lado, regravado a cada etapa.

use crate::{
    Error, Result, git_workspace::Baseline, models::TaskRecord, repository::Repository,
    state::TaskState, testing::TestRun, validation::Verdict, workspace::database_path,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, File, TryLockError},
    io,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
    thread::sleep,
    time::Duration,
};

/// O que o fluxo precisa para continuar sem planejar de novo nem perder o que já fez.
#[derive(Default, Deserialize, Serialize)]
pub struct Checkpoint {
    pub plan: Option<String>,
    /// Preparação ainda não concluída antes da primeira alteração.
    #[serde(default)]
    pub(crate) preparation: Option<Preparation>,
    /// Estado do git antes da primeira alteração; base do diff do validador.
    pub start: Option<Baseline>,
    pub changed: BTreeSet<String>,
    #[serde(default)]
    pub(crate) written: BTreeSet<String>,
    #[serde(default)]
    pub(crate) neighbors: Vec<crate::scope::Neighbor>,
    #[serde(default)]
    pub(crate) excluded: crate::scope::Excluded,
    #[serde(default)]
    pub outside_scope: BTreeSet<String>,
    pub baseline_tests: Vec<TestRun>,
    pub tests: Vec<TestRun>,
    pub verdict: Option<Verdict>,
    /// Relato do último executor.
    pub report: String,
    pub warnings: BTreeSet<String>,
    /// Provedores que de fato escreveram: o ai-host pode trocar de rota.
    pub authors: BTreeSet<String>,
    pub repeated: HashMap<String, usize>,
    pub continuations: usize,
    /// Voltas já encerradas: a retomada começa na seguinte. O número no banco não basta, porque
    /// a própria retomada pode cair antes de repor a volta. `None` em pontos antigos.
    #[serde(default)]
    pub finished_iterations: Option<i64>,
    /// A conversa de quem escreve caiu depois de alterar arquivos.
    #[serde(default)]
    pub interrupted: bool,
    /// O que o agente anterior disse que faltava.
    #[serde(default)]
    pub remaining: Option<Vec<String>>,
    /// A volta já foi escrita; falta testar e validar.
    #[serde(default)]
    pub developed: bool,
    /// Por que quem escreveu não concluiu. Sem isto, a retomada no validador poderia aprovar
    /// trabalho incompleto.
    #[serde(default)]
    pub unfinished: Option<String>,
    /// Tempo de execução já gasto pela tarefa quando este ponto foi gravado.
    #[serde(default)]
    pub spent_seconds: u64,
}

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Preparation {
    pub(crate) workspace: Option<Baseline>,
}

fn file(project: &Path, id: &str, kind: &str) -> PathBuf {
    let runs = database_path(project).with_file_name("runs");
    runs.join(format!("{id}.{kind}"))
}

// Serializa gravações e mudanças de dono com a limpeza de saída.
static OWNED_RUNS: Mutex<BTreeMap<PathBuf, File>> = Mutex::new(BTreeMap::new());

impl Checkpoint {
    pub fn load(project: &Path, id: &str) -> Result<Option<Self>> {
        match fs::read(file(project, id, "json")) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Troca o arquivo inteiro de uma vez: a queda pode vir no meio da gravação.
    pub fn save(&self, project: &Path, id: &str) -> Result<()> {
        let _owned = OWNED_RUNS.lock().unwrap_or_else(PoisonError::into_inner);
        let path = file(project, id, "json");
        let partial = file(project, id, "json.tmp");
        fs::create_dir_all(path.with_file_name(""))?;
        fs::write(&partial, serde_json::to_vec(self)?)?;
        Ok(fs::rename(partial, path)?)
    }

    pub fn remove(project: &Path, id: &str) {
        let _ = fs::remove_file(file(project, id, "json"));
        let _ = fs::remove_file(file(project, id, "json.tmp"));
        let _ = fs::remove_file(file(project, id, CHANGED_LIST));
    }
}

const CHANGED_LIST: &str = "files.txt";

/// Grava a lista completa de arquivos alterados, um por linha, para o agente consultar quando
/// ela não cabe no pedido. Devolve o caminho relativo ao projeto.
pub(crate) fn save_changed_list(
    project: &Path,
    id: &str,
    changed: &BTreeSet<String>,
) -> Result<String> {
    let _owned = OWNED_RUNS.lock().unwrap_or_else(PoisonError::into_inner);
    let path = file(project, id, CHANGED_LIST);
    fs::create_dir_all(path.with_file_name(""))?;
    let lines: String = changed.iter().map(|name| format!("{name}\n")).collect();
    fs::write(&path, lines)?;
    let shown = path.strip_prefix(project).unwrap_or(&path);
    Ok(shown.to_string_lossy().replace('\\', "/"))
}

/// Prova de que há um processo executando a tarefa.
pub struct Owner {
    path: PathBuf,
    parked: bool,
    admitted: bool,
}

impl Owner {
    pub fn claim(project: &Path, id: &str) -> Result<Self> {
        let path = file(project, id, "lock");
        // Quem consulta o estado segura a trava por um instante, e o dono anterior pode
        // estar saindo.
        for _ in 0..20 {
            let mut owned = OWNED_RUNS.lock().unwrap_or_else(PoisonError::into_inner);
            fs::create_dir_all(path.with_file_name(""))?;
            let lock = File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)?;
            match lock.try_lock() {
                // Se o dono anterior apagou o arquivo, esta trava já não vale.
                Ok(()) if path.exists() => {
                    owned.insert(path.clone(), lock);
                    return Ok(Self {
                        path,
                        parked: false,
                        admitted: false,
                    });
                }
                Ok(()) | Err(TryLockError::WouldBlock) => {
                    drop(lock);
                    drop(owned);
                    sleep(Duration::from_millis(50));
                }
                Err(TryLockError::Error(e)) => return Err(e.into()),
            }
        }
        Err(Error::TaskOwned(id.to_owned()))
    }

    /// Ao soltar a trava, deixa seu arquivo para permitir a retomada.
    pub fn park(&mut self) {
        self.parked = true;
    }

    pub(crate) fn mark_admitted(&mut self) {
        self.admitted = true;
    }

    /// Preserva a retomada em caso de erro, mas nunca estaciona uma tarefa encerrada.
    /// Devolve se a tentativa falhou antes da admissão e pode ser repetida.
    pub fn after_run_error(&mut self, project: &Path, task: &TaskRecord) -> bool {
        if task.status.is_terminal() {
            self.parked = false;
            Checkpoint::remove(project, &task.id);
        } else if task.status.is_active() && task.status != TaskState::WaitingForUser {
            self.park();
        }
        !self.admitted && task.status.is_active()
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        let mut owned = OWNED_RUNS.lock().unwrap_or_else(PoisonError::into_inner);
        // Antes de soltar a trava: depois dela o arquivo já pode ser de outro dono.
        if let Some(_lock) = owned.remove(&self.path)
            && !self.parked
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Após confirmar o cancelamento, limpa os arquivos deste processo. Mantenha a guarda
/// até sair para impedir que o fluxo recrie os arquivos.
pub fn clean_owned_run_for_exit(
    project: &Path,
    id: &str,
) -> MutexGuard<'static, BTreeMap<PathBuf, File>> {
    let mut owned = OWNED_RUNS.lock().unwrap_or_else(PoisonError::into_inner);
    let lock = file(project, id, "lock");
    if let Some(handle) = owned.remove(&lock) {
        Checkpoint::remove(project, id);
        let _ = fs::remove_file(&lock);
        drop(handle);
    }
    owned
}

#[derive(PartialEq, Eq)]
pub(crate) enum LockState {
    Absent,
    Held,
    Released,
}

pub(crate) fn lock_state(project: &Path, id: &str) -> LockState {
    let Ok(lock) = File::open(file(project, id, "lock")) else {
        return LockState::Absent;
    };
    match lock.try_lock_shared() {
        Ok(()) => LockState::Released,
        Err(TryLockError::WouldBlock) => LockState::Held,
        Err(TryLockError::Error(_)) => LockState::Absent,
    }
}

pub(crate) fn held_task_ids(project: &Path) -> Result<Vec<String>> {
    let runs = database_path(project).with_file_name("runs");
    let entries = match fs::read_dir(runs) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut ids = Vec::new();
    for entry in entries {
        let name = entry?.file_name();
        if let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".lock"))
            && lock_state(project, id) == LockState::Held
        {
            ids.push(id.to_owned());
        }
    }
    Ok(ids)
}

pub(crate) fn can_recover(project: &Path, id: &str, iteration: i64) -> bool {
    match Checkpoint::load(project, id) {
        Ok(Some(_)) => true,
        Ok(None) => iteration == 0,
        Err(_) => false,
    }
}

/// Começou, não terminou e ninguém a executa. Só vale para tarefa com trava: as do Python e
/// as de versões anteriores não têm uma.
pub fn is_interrupted(project: &Path, task: &TaskRecord) -> bool {
    task.status.is_active()
        && task.status != TaskState::WaitingForUser
        && lock_state(project, &task.id) == LockState::Released
}

/// Campo da análise que separa a parada por falta do ai-host da queda do processo.
pub(crate) const AI_HOST_PAUSED: &str = "ai_host_paused";

/// O aviso a quem consulta, se a tarefa parou porque o ai-host não respondeu.
pub fn paused(task: &TaskRecord) -> Option<String> {
    let marked = task
        .analysis
        .as_ref()
        .is_some_and(|a| a[AI_HOST_PAUSED].is_object());
    (marked && task.status.is_active()).then(|| {
        format!(
            "A tarefa parou porque o ai-host não respondeu. Quando ele voltar, continue com \
             `task resume {}` ou orchestrator_resume.",
            task.id
        )
    })
}

/// Limpa uma tarefa depois de confirmar seu encerramento no banco.
pub(crate) fn discard(project: &Path, id: &str) {
    Checkpoint::remove(project, id);
    // A limpeza de saída pode estar segurando OWNED_RUNS. Não registre outro dono
    // nem recrie o arquivo de uma tarefa que já foi encerrada.
    let path = file(project, id, "lock");
    for _ in 0..4 {
        let Ok(lock) = File::options().write(true).open(&path) else {
            break;
        };
        match lock.try_lock() {
            Ok(()) => {
                let _ = fs::remove_file(&path);
                break;
            }
            Err(TryLockError::WouldBlock) => sleep(Duration::from_millis(10)),
            Err(TryLockError::Error(_)) => break,
        }
    }
}

/// Uma tarefa interrompida, pronta para `Flow::run` continuar.
pub fn interrupted(repo: &Repository, project: &Path, id: &str) -> Result<TaskRecord> {
    let task = repo.require(id)?;
    if !is_interrupted(project, &task) {
        return Err(Error::Usage(format!(
            "a tarefa {id} está em {} e não foi interrompida: não há o que retomar",
            task.status
        )));
    }
    Ok(task)
}

/// Caminhos de uma pergunta de escopo ainda não consumida.
pub(crate) fn pending_scope(task: &TaskRecord) -> Vec<String> {
    if task.status != TaskState::WaitingForUser {
        return Vec::new();
    }
    task.analysis
        .as_ref()
        .and_then(|a| a["user_scope_paths"].as_array())
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_owned)
        .collect()
}

const UNREADABLE_CHECKPOINT: &str =
    "Não foi possível identificar os arquivos alterados: o ponto de retomada está ilegível.";

fn cancellation_checkpoint(project: &Path, id: &str) -> Result<Option<Checkpoint>> {
    let saved = Checkpoint::load(project, id);
    if saved.is_err() {
        eprintln!("[AVISO] tarefa {id}: {UNREADABLE_CHECKPOINT}");
    }
    saved
}

/// Reconstitui o que foi escrito desde o último ponto salvo, inclusive quando o
/// executor não chegou a devolver a resposta.
fn cancelled_files(
    repo: &Repository,
    task: &TaskRecord,
    mut saved: Checkpoint,
) -> BTreeSet<String> {
    saved.changed.extend(saved.written.iter().cloned());
    if let Some(start) = &saved.start {
        saved.changed.extend(start.changes().files);
    }
    saved
        .changed
        .retain(|path| !crate::agent::is_runtime_state(path));
    if let Ok(fresh) = repo.neighbors(&task.project_path, &task.id) {
        for neighbor in fresh {
            if let Some(previous) = saved.neighbors.iter_mut().find(|n| n.id == neighbor.id) {
                *previous = neighbor;
            } else {
                saved.neighbors.push(neighbor);
            }
        }
    }
    crate::scope::exclude_neighbors(
        &mut saved.changed,
        &task.constraints.scope,
        &saved.written,
        &saved.neighbors,
        &mut saved.excluded,
    );
    saved.changed
}

fn publish_cancelled_files(
    repo: &mut Repository,
    task: &TaskRecord,
    saved: Result<Option<Checkpoint>>,
) -> Result<()> {
    let status = task.status.as_str();
    let meta = match saved {
        Ok(Some(saved)) if task.status == TaskState::Cancelled => {
            let files = cancelled_files(repo, task, saved);
            serde_json::json!({"task_status": status, "changed_files": files})
        }
        Err(_) if matches!(task.status, TaskState::Cancelled | TaskState::Failed) => {
            serde_json::json!({"task_status": status, "warnings": [UNREADABLE_CHECKPOINT]})
        }
        _ => return Ok(()),
    };
    repo.add_artifact(
        &task.id,
        &crate::repository::Artifact {
            kind: crate::flow::RESULT_ARTIFACT.into(),
            path: String::new(),
            meta,
        },
    )?;
    Ok(())
}

/// Cancela a tarefa deste processo antes que o tratador de Ctrl+C limpe seu ponto de retomada.
pub fn cancel_owned_run(
    repo: &mut Repository,
    project: &Path,
    id: &str,
    reason: &str,
    stop_children: impl FnOnce(),
) -> Result<TaskRecord> {
    let before = repo.require(id)?;
    if before.status.is_terminal() {
        return Ok(before);
    }
    // Preserve o ponto antes que o fluxo reaja. Grave o cancelamento antes de
    // encerrar os filhos para que o fluxo não trate a interrupção como falha.
    let saved = cancellation_checkpoint(project, id);
    let task = repo.cancel(id, reason)?;
    stop_children();
    if task.status == TaskState::Cancelled {
        publish_cancelled_files(repo, &task, saved)?;
    }
    Ok(task)
}

/// Cancela e apaga o que ficou no disco. Um dono vivo apaga o dele ao parar.
pub fn cancel(repo: &mut Repository, project: &Path, id: &str, reason: &str) -> Result<TaskRecord> {
    let before = repo.require(id)?;
    if !is_interrupted(project, &before) {
        let task = repo.cancel(id, reason)?;
        if before.status == TaskState::WaitingForUser && task.status.is_terminal() {
            discard(project, id);
        }
        return Ok(task);
    }
    let _owner = Owner::claim(project, id)?;
    let saved = cancellation_checkpoint(project, id);
    let task = repo.end_abandoned(id, reason)?;
    let published = publish_cancelled_files(repo, &task, saved);
    Checkpoint::remove(project, id);
    published?;
    Ok(task)
}
