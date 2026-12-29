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
    collections::{BTreeSet, HashMap},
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
    /// Estado do git antes da primeira alteração; base do diff do validador.
    pub start: Option<Baseline>,
    pub changed: BTreeSet<String>,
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
}

fn file(project: &Path, id: &str, kind: &str) -> PathBuf {
    let runs = database_path(project).with_file_name("runs");
    runs.join(format!("{id}.{kind}"))
}

// Serializa gravações e mudanças de dono com a limpeza de saída.
static OWNED_RUNS: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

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
    }
}

/// Prova de que há um processo executando a tarefa.
pub struct Owner {
    _lock: File,
    path: PathBuf,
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
                    owned.insert(path.clone());
                    return Ok(Self { _lock: lock, path });
                }
                Ok(()) | Err(TryLockError::WouldBlock) => {
                    drop(lock);
                    drop(owned);
                    sleep(Duration::from_millis(50));
                }
                Err(TryLockError::Error(e)) => return Err(e.into()),
            }
        }
        Err(Error::Usage(format!(
            "a tarefa {id} já está sendo executada por outro processo"
        )))
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        let mut owned = OWNED_RUNS.lock().unwrap_or_else(PoisonError::into_inner);
        // Antes de soltar a trava: depois dela o arquivo já pode ser de outro dono.
        if owned.remove(&self.path) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Após confirmar o cancelamento, limpa os arquivos deste processo. Mantenha a guarda
/// até sair para impedir que o fluxo recrie os arquivos.
pub fn clean_owned_run_for_exit(
    project: &Path,
    id: &str,
) -> MutexGuard<'static, BTreeSet<PathBuf>> {
    let mut owned = OWNED_RUNS.lock().unwrap_or_else(PoisonError::into_inner);
    let lock = file(project, id, "lock");
    if owned.remove(&lock) {
        Checkpoint::remove(project, id);
        let _ = fs::remove_file(lock);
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

/// Limpa uma tarefa depois de confirmar seu encerramento no banco.
pub(crate) fn discard(project: &Path, id: &str) {
    Checkpoint::remove(project, id);
    if file(project, id, "lock").exists() {
        drop(Owner::claim(project, id));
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

/// Cancela e apaga o que ficou no disco. Um dono vivo apaga o dele ao parar.
pub fn cancel(repo: &mut Repository, project: &Path, id: &str, reason: &str) -> Result<TaskRecord> {
    if !is_interrupted(project, &repo.require(id)?) {
        return repo.cancel(id, reason);
    }
    let _owner = Owner::claim(project, id)?;
    let task = repo.end_abandoned(id, reason)?;
    Checkpoint::remove(project, id);
    Ok(task)
}
