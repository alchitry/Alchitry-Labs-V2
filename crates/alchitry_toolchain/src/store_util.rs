//! Shared filesystem store helpers for versioned toolchains (`Store`, `OpenXc7Store`, `TyStore`).

use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
};

use fs4::{FileExt, TryLockError};
use serde::{Deserialize, Serialize};

use crate::{InstallLock, ToolchainError};

#[derive(Serialize, Deserialize)]
struct ActiveState {
    active: String,
}

/// Resolves a per-user store root, honoring `env_var` when set and otherwise
/// placing it under `<data_local_dir>/alchitry/<subpath...>`.
pub(crate) fn user_store_root(env_var: &str, subpath: &[&str]) -> PathBuf {
    if let Some(root) = std::env::var_os(env_var) {
        return PathBuf::from(root);
    }
    let mut path = dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("alchitry");
    for segment in subpath {
        path.push(segment);
    }
    path
}

pub(crate) fn lock_dir(root: &Path) -> Result<InstallLock, ToolchainError> {
    fs::create_dir_all(root)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(".install.lock"))?;
    FileExt::lock(&file)?;
    Ok(InstallLock::new(file))
}

pub(crate) fn try_lock_dir(root: &Path) -> Result<InstallLock, ToolchainError> {
    fs::create_dir_all(root)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(".install.lock"))?;
    match FileExt::try_lock(&file) {
        Ok(()) => Ok(InstallLock::new(file)),
        Err(TryLockError::WouldBlock) => Err(ToolchainError::Busy),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

pub(crate) fn read_active_id(root: &Path) -> Option<String> {
    let bytes = fs::read(root.join("state.json")).ok()?;
    let state: ActiveState = serde_json::from_slice(&bytes).ok()?;
    Some(state.active)
}

pub(crate) fn write_active_id(root: &Path, active: String) -> Result<(), ToolchainError> {
    static NEXT_TEMP_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    fs::create_dir_all(root)?;
    let state_path = root.join("state.json");
    let seq = NEXT_TEMP_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp_path = root.join(format!(".state-{}-{seq}.tmp", std::process::id()));
    let data = serde_json::to_vec(&ActiveState { active })
        .map_err(|error| ToolchainError::InvalidConfig(error.to_string()))?;
    fs::write(&temp_path, data)?;
    // `rename` replaces the destination atomically on every platform, Windows included.
    fs::rename(temp_path, state_path)?;
    Ok(())
}

pub(crate) fn clear_active_id(root: &Path) -> Result<(), ToolchainError> {
    match fs::remove_file(root.join("state.json")) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

pub(crate) fn write_json_pretty<T: Serialize>(
    path: &Path,
    value: &T,
) -> Result<(), ToolchainError> {
    let file = File::create(path)?;
    serde_json::to_writer_pretty(file, value)
        .map_err(|error| ToolchainError::InvalidConfig(error.to_string()))?;
    Ok(())
}

/// Moves `install_root` into `staging_doomed` before deleting so a partial delete
/// never leaves a half-valid install behind.
pub(crate) fn remove_dir_via_staging(
    root: &Path,
    install_root: &Path,
    staging_doomed: &Path,
) -> std::io::Result<()> {
    if staging_doomed.exists() {
        fs::remove_dir_all(staging_doomed)?;
    }
    fs::create_dir_all(staging_doomed.parent().unwrap_or(root))?;
    fs::rename(install_root, staging_doomed)?;
    fs::remove_dir_all(staging_doomed)
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::{clear_active_id, read_active_id, remove_dir_via_staging, write_active_id};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-store-util-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn remove_dir_via_staging_replaces_preexisting_doomed_dir_and_deletes_install() {
        let temp = TempDir::new("staging-remove");
        let root = temp.path();
        let install = root.join("v1");
        let doomed = root.join(".staging/v1.removing");
        fs::create_dir_all(&install).unwrap();
        fs::write(install.join("file.txt"), b"live").unwrap();
        fs::create_dir_all(&doomed).unwrap();
        fs::write(doomed.join("stale.txt"), b"leftover").unwrap();

        remove_dir_via_staging(root, &install, &doomed).unwrap();
        assert!(!install.exists());
        assert!(!doomed.exists());
    }

    #[test]
    fn active_id_round_trips_and_clear_is_idempotent() {
        let temp = TempDir::new("active-id");
        let root = temp.path();
        assert_eq!(read_active_id(root), None);
        clear_active_id(root).unwrap();

        write_active_id(root, "v2".to_owned()).unwrap();
        assert_eq!(read_active_id(root).as_deref(), Some("v2"));

        clear_active_id(root).unwrap();
        assert_eq!(read_active_id(root), None);
        clear_active_id(root).unwrap();
    }
}
