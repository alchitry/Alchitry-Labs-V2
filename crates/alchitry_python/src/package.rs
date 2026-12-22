use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use sha2::{Digest, Sha256};

pub const EMBEDDED_PYTHON_FILES: &[(&str, &str)] = &[
    (
        "alchitry/__init__.py",
        include_str!("../python/alchitry/__init__.py"),
    ),
    (
        "alchitry/lucid.py",
        include_str!("../python/alchitry/lucid.py"),
    ),
    (
        "alchitry/runner.py",
        include_str!("../python/alchitry/runner.py"),
    ),
    (
        "alchitry/py.typed",
        include_str!("../python/alchitry/py.typed"),
    ),
];

fn embedded_python_hash() -> String {
    let mut hasher = Sha256::new();
    for (rel_path, content) in EMBEDDED_PYTHON_FILES {
        hasher.update(rel_path.as_bytes());
        hasher.update([0]);
        hasher.update(content.as_bytes());
        hasher.update([0]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn embedded_files_present(dir: &Path) -> bool {
    EMBEDDED_PYTHON_FILES
        .iter()
        .all(|(rel_path, _)| dir.join(rel_path).is_file())
}

fn ensure_embedded_python_dir() -> io::Result<PathBuf> {
    static EXTRACT_LOCK: Mutex<()> = Mutex::new(());
    static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

    let _guard = EXTRACT_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let base = std::env::temp_dir();
    let hash = embedded_python_hash();
    let target = base.join(format!("alchitry-py-{hash}"));
    if embedded_files_present(&target) {
        return Ok(target);
    }

    let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
    let staging = base.join(format!(".alchitry-py-{hash}-{}-{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    for (rel_path, content) in EMBEDDED_PYTHON_FILES {
        let dest = staging.join(rel_path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&dest, content)?;
    }

    match fs::rename(&staging, &target) {
        Ok(()) => Ok(target),
        Err(rename_error) => {
            let _ = fs::remove_dir_all(&staging);
            if embedded_files_present(&target) {
                return Ok(target);
            }
            for (rel_path, content) in EMBEDDED_PYTHON_FILES {
                let dest = target.join(rel_path);
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)?;
                }
                if !dest.is_file() {
                    let tmp = dest.with_extension(format!("tmp-{}-{seq}", std::process::id()));
                    fs::write(&tmp, content)?;
                    if fs::rename(&tmp, &dest).is_err() {
                        let _ = fs::remove_file(&tmp);
                        if !dest.is_file() {
                            return Err(rename_error);
                        }
                    }
                }
            }
            Ok(target)
        }
    }
}

/// Returns a directory containing the `alchitry` Python package (honoring
/// `ALCHITRY_PYTHON_PATH` when set, otherwise extracting the embedded sources).
pub fn python_package_dir() -> io::Result<PathBuf> {
    if let Some(env_dir) = std::env::var_os("ALCHITRY_PYTHON_PATH") {
        let candidate = PathBuf::from(env_dir);
        if candidate.join("alchitry/__init__.py").is_file() {
            return Ok(candidate);
        }
    }
    ensure_embedded_python_dir()
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::{
            Mutex,
            atomic::{AtomicU64, Ordering},
        },
    };

    use super::{EMBEDDED_PYTHON_FILES, ensure_embedded_python_dir, python_package_dir};

    static ENV_LOCK: Mutex<()> = Mutex::new(());
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-pkg-test-{prefix}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct EnvVarGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: Option<&std::ffi::OsStr>) -> Self {
            let previous = std::env::var_os(key);
            // SAFETY: serialized by ENV_LOCK across all tests touching ALCHITRY_PYTHON_PATH.
            unsafe {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
            Self { key, previous }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            // SAFETY: serialized by ENV_LOCK across all tests touching ALCHITRY_PYTHON_PATH.
            unsafe {
                match &self.previous {
                    Some(v) => std::env::set_var(self.key, v),
                    None => std::env::remove_var(self.key),
                }
            }
        }
    }

    #[test]
    fn embedded_python_package_extracts_all_files() {
        let dir = ensure_embedded_python_dir().unwrap();
        for (rel_path, embedded) in EMBEDDED_PYTHON_FILES {
            let actual = fs::read_to_string(dir.join(rel_path)).unwrap();
            assert_eq!(actual, *embedded, "mismatch for {rel_path}");
        }
    }

    #[test]
    fn ensure_embedded_python_dir_is_idempotent() {
        let first = ensure_embedded_python_dir().unwrap();
        let second = ensure_embedded_python_dir().unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn python_package_dir_honors_valid_env_override() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = TempDir::new("valid");
        fs::create_dir_all(temp.0.join("alchitry")).unwrap();
        fs::write(temp.0.join("alchitry/__init__.py"), "# override\n").unwrap();

        let _env = EnvVarGuard::set("ALCHITRY_PYTHON_PATH", Some(temp.0.as_os_str()));
        let resolved = python_package_dir().unwrap();
        assert_eq!(resolved, temp.0);
    }

    #[test]
    fn python_package_dir_falls_back_when_env_is_invalid_or_unset() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let embedded = ensure_embedded_python_dir().unwrap();

        {
            let _env = EnvVarGuard::set("ALCHITRY_PYTHON_PATH", None);
            assert_eq!(python_package_dir().unwrap(), embedded);
        }

        let empty_dir = TempDir::new("empty");
        {
            let _env = EnvVarGuard::set("ALCHITRY_PYTHON_PATH", Some(empty_dir.0.as_os_str()));
            assert_eq!(python_package_dir().unwrap(), embedded);
        }
    }
}
