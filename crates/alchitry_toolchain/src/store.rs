use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
};

use fs4::fs_std::FileExt;
use serde::{Deserialize, Serialize};

use crate::{Release, SmokeReport, ToolchainError, platform::Profile};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallKind {
    User,
    Bundled,
    Dev,
    Override,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Installed {
    pub id: String,
    pub root: PathBuf,
    pub kind: InstallKind,
    pub release: Release,
    pub profiles: Vec<Profile>,
    #[serde(default)]
    pub openxc7: Option<String>,
    pub size_bytes: u64,
    pub smoke: SmokeReport,
    pub installed_at: String,
}

#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
    kind: InstallKind,
    read_only: bool,
}

#[derive(Serialize, Deserialize)]
struct State {
    active: String,
}

pub struct InstallLock {
    _file: File,
}

impl Store {
    /// The per-user store. `ALCHITRY_TOOLCHAIN_STORE` relocates it (used by tests and CI).
    pub fn user() -> Self {
        let root = std::env::var_os("ALCHITRY_TOOLCHAIN_STORE")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::data_local_dir()
                    .unwrap_or_else(std::env::temp_dir)
                    .join("alchitry")
                    .join("toolchains")
            });
        Self {
            root,
            kind: InstallKind::User,
            read_only: false,
        }
    }

    pub fn bundled() -> Option<Self> {
        let root = std::env::current_exe().ok()?.parent()?.join("toolchain");
        root.exists().then_some(Self {
            root,
            kind: InstallKind::Bundled,
            read_only: true,
        })
    }

    /// `target/toolchain`, found from `CARGO_TARGET_DIR`, from a binary living in
    /// `target/<profile>/`, or relative to the working directory.
    pub fn dev() -> Self {
        let from_exe = std::env::current_exe().ok().and_then(|exe| {
            let profile_dir = exe.parent()?;
            let profile_dir = if profile_dir.ends_with("deps") {
                profile_dir.parent()?
            } else {
                profile_dir
            };
            let target = profile_dir.parent()?;
            (target.file_name()? == "target").then(|| target.to_path_buf())
        });
        let from_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .map(|workspace| workspace.join("target"));
        let root = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .or(from_exe)
            .or(from_manifest)
            .unwrap_or_else(|| PathBuf::from("target"))
            .join("toolchain");
        Self {
            root,
            kind: InstallKind::Dev,
            read_only: false,
        }
    }

    pub fn at(root: impl Into<PathBuf>, kind: InstallKind) -> Self {
        Self {
            root: root.into(),
            kind,
            read_only: kind == InstallKind::Bundled,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn kind(&self) -> InstallKind {
        self.kind
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn lock(&self) -> Result<InstallLock, ToolchainError> {
        if self.read_only {
            return Err(read_only_error());
        }
        fs::create_dir_all(&self.root)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.root.join(".install.lock"))?;
        file.lock_exclusive()?;
        Ok(InstallLock { _file: file })
    }

    /// Like [`Store::lock`], but fails with [`ToolchainError::Busy`] instead of waiting.
    pub fn try_lock(&self) -> Result<InstallLock, ToolchainError> {
        if self.read_only {
            return Err(read_only_error());
        }
        fs::create_dir_all(&self.root)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.root.join(".install.lock"))?;
        match file.try_lock_exclusive() {
            Ok(true) => Ok(InstallLock { _file: file }),
            Ok(false) => Err(ToolchainError::Busy),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                Err(ToolchainError::Busy)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Deletes an install. The active install and anything in a read-only (bundled) store are kept.
    pub fn remove(&self, id: &str) -> Result<(), ToolchainError> {
        if self.read_only {
            return Err(read_only_error());
        }
        if self.active().is_some_and(|active| active.id == id) {
            return Err(ToolchainError::Unsupported(format!(
                "toolchain `{id}` is active; switch to another version with `alchitry toolchain use` first"
            )));
        }
        let install = self
            .list()
            .into_iter()
            .find(|install| install.id == id && install.root != self.root)
            .ok_or_else(|| {
                ToolchainError::InvalidConfig(format!("toolchain `{id}` is not installed"))
            })?;
        let _lock = self.lock()?;
        // Move it aside first so a partial delete never leaves a half-valid install behind.
        let doomed = self.staging_dir(&format!("{id}.removing"));
        if doomed.exists() {
            fs::remove_dir_all(&doomed)?;
        }
        fs::create_dir_all(doomed.parent().unwrap_or(&self.root))?;
        fs::rename(&install.root, &doomed).map_err(|error| in_use_error(id, error))?;
        fs::remove_dir_all(&doomed)?;
        Ok(())
    }

    pub fn list(&self) -> Vec<Installed> {
        let mut installs = Vec::new();
        if let Some(installed) = read_installed(&self.root, self.kind) {
            installs.push(installed);
        }
        let Ok(entries) = fs::read_dir(&self.root) else {
            return installs;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir()
                && path.file_name().is_some_and(|name| name != ".staging")
                && let Some(installed) = read_installed(&path, self.kind)
            {
                installs.push(installed);
            }
        }
        installs.sort_by(|left, right| left.id.cmp(&right.id));
        installs.dedup_by(|left, right| left.id == right.id);
        installs
    }

    pub fn active(&self) -> Option<Installed> {
        let state: State =
            serde_json::from_slice(&fs::read(self.root.join("state.json")).ok()?).ok()?;
        self.list()
            .into_iter()
            .find(|install| install.id == state.active)
    }

    pub fn set_active(&self, id: &str) -> Result<(), ToolchainError> {
        if self.read_only {
            return Err(ToolchainError::Unsupported(
                "the bundled toolchain store is read-only".to_owned(),
            ));
        }
        let install = self
            .list()
            .into_iter()
            .find(|install| install.id == id)
            .ok_or_else(|| {
                ToolchainError::InvalidConfig(format!("toolchain `{id}` is not installed"))
            })?;
        let state_path = self.root.join("state.json");
        let temp_path = self.root.join(format!(".state-{}.tmp", std::process::id()));
        let data = serde_json::to_vec(&State { active: install.id })
            .map_err(|error| ToolchainError::InvalidConfig(error.to_string()))?;
        fs::write(&temp_path, data)?;
        // `rename` replaces the destination atomically on every platform, Windows included.
        fs::rename(temp_path, state_path)?;
        Ok(())
    }

    /// Forgets the active selection, so locating falls back to the bundled or dev install.
    pub fn clear_active(&self) -> Result<(), ToolchainError> {
        if self.read_only {
            return Err(read_only_error());
        }
        match fs::remove_file(self.root.join("state.json")) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    pub(crate) fn staging_dir(&self, id: &str) -> PathBuf {
        self.root.join(".staging").join(id)
    }

    pub(crate) fn install_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    pub(crate) fn write_install(&self, install: &Installed) -> Result<(), ToolchainError> {
        let file = File::create(install.root.join("toolchain.json"))?;
        serde_json::to_writer_pretty(file, install)
            .map_err(|error| ToolchainError::InvalidConfig(error.to_string()))?;
        Ok(())
    }
}

fn read_only_error() -> ToolchainError {
    ToolchainError::Unsupported(
        "the bundled toolchain is read-only; updates are installed to the user store".to_owned(),
    )
}

fn in_use_error(id: &str, error: std::io::Error) -> ToolchainError {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        ToolchainError::Unsupported(format!(
            "toolchain `{id}` is in use; close running simulations and try again"
        ))
    } else {
        error.into()
    }
}

pub(crate) fn read_installed(root: &Path, kind: InstallKind) -> Option<Installed> {
    let file = File::open(root.join("toolchain.json")).ok()?;
    let mut installed: Installed = serde_json::from_reader(file).ok()?;
    installed.root = root.to_path_buf();
    installed.kind = kind;
    Some(installed)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::{InstallKind, Store};

    #[test]
    fn lock_is_exclusive_and_released_on_drop() {
        let root = std::env::temp_dir().join(format!("alchitry-store-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let store = Store::at(&root, InstallKind::User);
        let lock = store.lock().unwrap();
        drop(lock);
        assert!(store.lock().is_ok());
        let _ = fs::remove_dir_all(root);
    }
}
