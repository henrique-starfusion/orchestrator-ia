//! Exclusão entre rodadas de suítes no mesmo projeto.

use crate::Result;
use std::{
    fs::{self, File, TryLockError},
    io::Write,
    path::Path,
};

pub(crate) enum Acquisition {
    Acquired(File),
    Busy(Option<String>),
}

pub(crate) fn try_acquire(project: &Path, task_id: &str) -> Result<Acquisition> {
    let lock_path = crate::workspace::database_path(project).with_file_name("test-suites.lock");
    let dir = lock_path.parent().expect("a trava tem pasta");
    let owner_path = dir.join("test-suites.owner");
    fs::create_dir_all(dir)?;
    // Nunca remover a trava: processos poderiam travar inodes diferentes.
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)?;
    match file.try_lock() {
        Ok(()) => {
            // A identificação é informativa e fica separada do arquivo travado.
            if write_owner(&owner_path, task_id).is_err() {
                let _ = fs::remove_file(&owner_path);
            }
            Ok(Acquisition::Acquired(file))
        }
        Err(TryLockError::WouldBlock) => Ok(Acquisition::Busy(
            fs::read_to_string(owner_path)
                .ok()
                .filter(|id| !id.is_empty()),
        )),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

fn write_owner(path: &Path, task_id: &str) -> std::io::Result<()> {
    let mut owner = tempfile::NamedTempFile::new_in(path.parent().expect("o dono tem pasta"))?;
    owner.write_all(task_id.as_bytes())?;
    owner.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_write_failure_does_not_release_the_suite_lock() {
        let project = tempfile::tempdir().unwrap();
        let owner =
            crate::workspace::database_path(project.path()).with_file_name("test-suites.owner");
        fs::create_dir_all(owner).unwrap();
        let Acquisition::Acquired(guard) = try_acquire(project.path(), "first").unwrap() else {
            panic!("a primeira tarefa deve obter a trava");
        };
        assert!(matches!(
            try_acquire(project.path(), "second").unwrap(),
            Acquisition::Busy(None)
        ));
        drop(guard);
        assert!(matches!(
            try_acquire(project.path(), "second").unwrap(),
            Acquisition::Acquired(_)
        ));
    }
}
