//! Shared filesystem store helpers for versioned toolchains (`Store`, `OpenXc7Store`, `TyStore`).

use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use fs4::{FileExt, TryLockError};
use serde::{Deserialize, Serialize};

use crate::{InstallLock, ToolchainError};

const WINDOWS_RETRY_TIMEOUT: Duration = Duration::from_secs(15);
const WINDOWS_INITIAL_BACKOFF: Duration = Duration::from_millis(50);
const WINDOWS_MAX_BACKOFF: Duration = Duration::from_millis(500);

fn is_transient_windows_fs_error(error: &io::Error) -> bool {
    // 5 = ERROR_ACCESS_DENIED (returned by MoveFileExW on directory renames when
    // any descendant handle is still open, e.g. Windows Defender or exiting child),
    // 32 = ERROR_SHARING_VIOLATION, 33 = ERROR_LOCK_VIOLATION.
    error.kind() == io::ErrorKind::PermissionDenied
        || matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

fn is_transient_windows_remove_error(error: &io::Error) -> bool {
    // 145 = ERROR_DIR_NOT_EMPTY (transient when a deleted child is still delete-pending).
    is_transient_windows_fs_error(error) || error.raw_os_error() == Some(145)
}

fn retry_windows_fs_op<F>(
    retry_enabled: bool,
    timeout: Duration,
    initial_backoff: Duration,
    max_backoff: Duration,
    is_transient: impl Fn(&io::Error) -> bool,
    mut op: F,
) -> io::Result<()>
where
    F: FnMut() -> io::Result<()>,
{
    let deadline = Instant::now() + timeout;
    let mut backoff = initial_backoff;
    loop {
        match op() {
            Ok(()) => return Ok(()),
            Err(error) if retry_enabled && is_transient(&error) && Instant::now() < deadline => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(error);
                }
                thread::sleep(backoff.min(remaining));
                backoff = (backoff * 2).min(max_backoff);
            }
            Err(error) => return Err(error),
        }
    }
}

/// Renames `from` to `to`, retrying transient Windows handle/antivirus lock
/// errors (`ERROR_ACCESS_DENIED`, `ERROR_SHARING_VIOLATION`, `ERROR_LOCK_VIOLATION`).
pub(crate) fn rename_with_retry(from: &Path, to: &Path) -> io::Result<()> {
    retry_windows_fs_op(
        cfg!(windows),
        WINDOWS_RETRY_TIMEOUT,
        WINDOWS_INITIAL_BACKOFF,
        WINDOWS_MAX_BACKOFF,
        is_transient_windows_fs_error,
        || fs::rename(from, to),
    )
    .map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "failed to rename {} to {}: {error}",
                from.display(),
                to.display()
            ),
        )
    })
}

/// Removes directory tree `path`, retrying transient Windows lock and
/// delete-pending errors. Missing directories succeed idempotently.
pub(crate) fn remove_dir_all_with_retry(path: &Path) -> io::Result<()> {
    retry_windows_fs_op(
        cfg!(windows),
        WINDOWS_RETRY_TIMEOUT,
        WINDOWS_INITIAL_BACKOFF,
        WINDOWS_MAX_BACKOFF,
        is_transient_windows_remove_error,
        || match fs::remove_dir_all(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        },
    )
    .map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("failed to remove directory {}: {error}", path.display()),
        )
    })
}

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
    rename_with_retry(&temp_path, &state_path)?;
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
        remove_dir_all_with_retry(staging_doomed)?;
    }
    fs::create_dir_all(staging_doomed.parent().unwrap_or(root))?;
    rename_with_retry(install_root, staging_doomed)?;
    remove_dir_all_with_retry(staging_doomed)
}

#[cfg(test)]
mod tests {
    use std::{
        fs, io,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
        time::Duration,
    };

    use super::{
        clear_active_id, is_transient_windows_fs_error, is_transient_windows_remove_error,
        read_active_id, remove_dir_all_with_retry, remove_dir_via_staging, rename_with_retry,
        retry_windows_fs_op, write_active_id,
    };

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

    #[test]
    fn retry_windows_fs_op_retries_transient_errors_and_stops_on_non_transient_or_disabled() {
        let mut attempts = 0usize;
        retry_windows_fs_op(
            true,
            Duration::from_millis(200),
            Duration::from_millis(1),
            Duration::from_millis(5),
            is_transient_windows_fs_error,
            || {
                attempts += 1;
                match attempts {
                    1 => Err(io::Error::new(io::ErrorKind::PermissionDenied, "locked")),
                    2 => Err(io::Error::from_raw_os_error(32)),
                    3 => Err(io::Error::from_raw_os_error(33)),
                    _ => Ok(()),
                }
            },
        )
        .unwrap();
        assert_eq!(attempts, 4);

        // Remove helper also retries ERROR_DIR_NOT_EMPTY (145).
        let mut remove_attempts = 0usize;
        retry_windows_fs_op(
            true,
            Duration::from_millis(200),
            Duration::from_millis(1),
            Duration::from_millis(5),
            is_transient_windows_remove_error,
            || {
                remove_attempts += 1;
                if remove_attempts == 1 {
                    Err(io::Error::from_raw_os_error(145))
                } else {
                    Ok(())
                }
            },
        )
        .unwrap();
        assert_eq!(remove_attempts, 2);

        // Non-transient errors fail immediately without retrying.
        let mut non_transient_attempts = 0usize;
        let err = retry_windows_fs_op(
            true,
            Duration::from_millis(200),
            Duration::from_millis(1),
            Duration::from_millis(5),
            is_transient_windows_fs_error,
            || {
                non_transient_attempts += 1;
                Err(io::Error::new(io::ErrorKind::NotFound, "missing"))
            },
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(non_transient_attempts, 1);

        // Disabled retry fails immediately even on PermissionDenied.
        let mut disabled_attempts = 0usize;
        let err = retry_windows_fs_op(
            false,
            Duration::from_millis(200),
            Duration::from_millis(1),
            Duration::from_millis(5),
            is_transient_windows_fs_error,
            || {
                disabled_attempts += 1;
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
            },
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(disabled_attempts, 1);
    }

    #[test]
    fn rename_and_remove_with_retry_handle_success_missing_and_error_context() {
        let temp = TempDir::new("retry-ops");
        let src = temp.path().join("src_dir");
        let dst = temp.path().join("dst_dir");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("bin.exe"), b"data").unwrap();

        rename_with_retry(&src, &dst).unwrap();
        assert!(!src.exists());
        assert!(dst.join("bin.exe").is_file());

        let err = rename_with_retry(&src, &dst).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(err.to_string().contains("failed to rename"), "{err}");

        remove_dir_all_with_retry(&dst).unwrap();
        assert!(!dst.exists());
        // Missing directory removal is idempotent.
        remove_dir_all_with_retry(&dst).unwrap();
    }
}
