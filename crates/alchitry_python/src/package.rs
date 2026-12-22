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
    use super::{EMBEDDED_PYTHON_FILES, ensure_embedded_python_dir};

    #[test]
    fn embedded_python_package_extracts_all_files() {
        let dir = ensure_embedded_python_dir().unwrap();
        for (rel_path, embedded) in EMBEDDED_PYTHON_FILES {
            let actual = std::fs::read_to_string(dir.join(rel_path)).unwrap();
            assert_eq!(actual, *embedded, "mismatch for {rel_path}");
        }
    }
}
