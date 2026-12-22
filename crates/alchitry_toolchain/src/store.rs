use std::{
    fs::{self, File},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{Release, SmokeReport, ToolchainError, platform::Profile, store_util};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallKind {
    User,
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
    pub size_bytes: u64,
    pub smoke: SmokeReport,
    pub installed_at: String,
}

#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
    kind: InstallKind,
}

pub struct InstallLock {
    _file: File,
}

impl InstallLock {
    pub(crate) fn new(file: File) -> Self {
        Self { _file: file }
    }
}

pub(crate) fn dev_target_dir() -> PathBuf {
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
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .or(from_exe)
        .or(from_manifest)
        .unwrap_or_else(|| PathBuf::from("target"))
}

impl Store {
    /// The per-user store. `ALCHITRY_TOOLCHAIN_STORE` relocates it (used by tests and CI).
    pub fn user() -> Self {
        Self {
            root: store_util::user_store_root("ALCHITRY_TOOLCHAIN_STORE", &["toolchains"]),
            kind: InstallKind::User,
        }
    }

    /// `target/toolchain`, found from `CARGO_TARGET_DIR`, from a binary living in
    /// `target/<profile>/`, or relative to the working directory.
    pub fn dev() -> Self {
        Self {
            root: dev_target_dir().join("toolchain"),
            kind: InstallKind::Dev,
        }
    }

    pub fn at(root: impl Into<PathBuf>, kind: InstallKind) -> Self {
        Self {
            root: root.into(),
            kind,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn kind(&self) -> InstallKind {
        self.kind
    }

    pub fn lock(&self) -> Result<InstallLock, ToolchainError> {
        store_util::lock_dir(&self.root)
    }

    /// Like [`Store::lock`], but fails with [`ToolchainError::Busy`] instead of waiting.
    pub fn try_lock(&self) -> Result<InstallLock, ToolchainError> {
        store_util::try_lock_dir(&self.root)
    }

    /// Deletes an install. If it was active, switches to the newest remaining install
    /// (or clears the active selection when none remain).
    pub fn remove(&self, id: &str) -> Result<(), ToolchainError> {
        let install = self
            .list()
            .into_iter()
            .find(|install| install.id == id && install.root != self.root)
            .ok_or_else(|| {
                ToolchainError::InvalidConfig(format!("toolchain `{id}` is not installed"))
            })?;
        let was_active = self.active().is_some_and(|active| active.id == id);
        let _lock = self.lock()?;
        let doomed = self.staging_dir(&format!("{id}.removing"));
        store_util::remove_dir_via_staging(&self.root, &install.root, &doomed)
            .map_err(|error| in_use_error(id, error))?;
        if was_active {
            if let Some(next) = self.list().into_iter().max_by(|left, right| {
                left.release
                    .date
                    .cmp(&right.release.date)
                    .then_with(|| left.id.cmp(&right.id))
            }) {
                self.set_active(&next.id)?;
            } else {
                self.clear_active()?;
            }
        }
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
        let active = store_util::read_active_id(&self.root)?;
        self.list().into_iter().find(|install| install.id == active)
    }

    pub fn set_active(&self, id: &str) -> Result<(), ToolchainError> {
        let install = self
            .list()
            .into_iter()
            .find(|install| install.id == id)
            .ok_or_else(|| {
                ToolchainError::InvalidConfig(format!("toolchain `{id}` is not installed"))
            })?;
        store_util::write_active_id(&self.root, install.id)
    }

    /// Forgets the active selection, so locating falls back to the dev install.
    pub fn clear_active(&self) -> Result<(), ToolchainError> {
        store_util::clear_active_id(&self.root)
    }

    pub(crate) fn staging_dir(&self, id: &str) -> PathBuf {
        self.root.join(".staging").join(id)
    }

    pub(crate) fn install_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    pub(crate) fn write_install(&self, install: &Installed) -> Result<(), ToolchainError> {
        store_util::write_json_pretty(&install.root.join("toolchain.json"), install)
    }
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
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use crate::{InstallKind, Installed, Profile, Release, SmokeReport, Store, ToolchainError};

    struct TempStore {
        store: Store,
    }

    impl TempStore {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "alchitry-store-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&root);
            Self {
                store: Store::at(root, InstallKind::User),
            }
        }
    }

    impl Drop for TempStore {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.store.root());
        }
    }

    fn write_install_at(store: &Store, root: PathBuf, id: &str, date: &str) {
        fs::create_dir_all(&root).unwrap();
        store
            .write_install(&Installed {
                id: id.to_owned(),
                root,
                kind: InstallKind::User,
                release: Release {
                    id: format!("oss-cad-{date}"),
                    date: date.to_owned(),
                    platform: "linux-x64".to_owned(),
                    url: String::new(),
                    sha256: String::new(),
                    size: 0,
                },
                profiles: vec![Profile::Sim],
                size_bytes: 0,
                smoke: SmokeReport::default(),
                installed_at: "0".to_owned(),
            })
            .unwrap();
    }

    fn write_install(store: &Store, id: &str, date: &str) {
        write_install_at(store, store.install_dir(id), id, date);
    }

    #[test]
    fn a_second_installer_sees_the_store_as_busy() {
        let temp = TempStore::new("busy");
        let held = temp.store.lock().unwrap();
        assert!(matches!(temp.store.try_lock(), Err(ToolchainError::Busy)));
        drop(held);
        assert!(temp.store.try_lock().is_ok());
    }

    #[test]
    fn store_set_active_switches_and_rejects_missing_id() {
        let temp = TempStore::new("switch");
        write_install(&temp.store, "first", "2026-12-08");
        write_install(&temp.store, "second", "2027-01-15");

        temp.store.set_active("second").unwrap();
        assert_eq!(temp.store.active().unwrap().id, "second");

        temp.store.set_active("first").unwrap();
        assert_eq!(temp.store.active().unwrap().id, "first");

        assert!(matches!(
            temp.store.set_active("missing"),
            Err(ToolchainError::InvalidConfig(_))
        ));
    }

    #[test]
    fn store_remove_active_falls_back_to_newest_and_clears_when_empty() {
        let temp = TempStore::new("remove-active");
        write_install(&temp.store, "first", "2026-12-08");
        write_install(&temp.store, "second", "2027-01-15");
        temp.store.set_active("first").unwrap();

        temp.store.remove("first").unwrap();
        assert_eq!(temp.store.active().unwrap().id, "second");
        assert_eq!(
            temp.store
                .list()
                .into_iter()
                .map(|install| install.id)
                .collect::<Vec<_>>(),
            ["second"]
        );

        temp.store.remove("second").unwrap();
        assert!(temp.store.list().is_empty());
        assert!(temp.store.active().is_none());
    }

    #[test]
    fn store_remove_rejects_missing_id() {
        let temp = TempStore::new("remove-missing");
        assert!(matches!(
            temp.store.remove("nonexistent"),
            Err(ToolchainError::InvalidConfig(_))
        ));
    }

    #[test]
    fn store_remove_preserves_active_when_removing_inactive_install() {
        let temp = TempStore::new("remove-inactive");
        write_install(&temp.store, "first", "2026-12-08");
        write_install(&temp.store, "second", "2027-01-15");
        temp.store.set_active("first").unwrap();

        temp.store.remove("second").unwrap();
        assert_eq!(temp.store.active().unwrap().id, "first");
        assert_eq!(temp.store.list().len(), 1);
    }

    #[test]
    fn store_list_skips_staging_and_includes_root_level_install_that_remove_refuses() {
        let temp = TempStore::new("staging-and-root");
        write_install_at(
            &temp.store,
            temp.store.root().to_path_buf(),
            "root-install",
            "2026-01-01",
        );
        write_install(&temp.store, "sub-install", "2026-02-01");
        write_install_at(
            &temp.store,
            temp.store.staging_dir("in-progress"),
            "staged-install",
            "2026-03-01",
        );

        let ids: Vec<_> = temp.store.list().into_iter().map(|i| i.id).collect();
        assert_eq!(ids, vec!["root-install", "sub-install"]);
        assert!(matches!(
            temp.store.remove("root-install"),
            Err(ToolchainError::InvalidConfig(_))
        ));
    }

    #[test]
    fn clear_active_is_idempotent() {
        let temp = TempStore::new("clear-active");
        write_install(&temp.store, "first", "2026-12-08");
        temp.store.set_active("first").unwrap();
        assert!(temp.store.active().is_some());

        temp.store.clear_active().unwrap();
        assert!(temp.store.active().is_none());
        temp.store.clear_active().unwrap();
        assert!(temp.store.active().is_none());
    }
}
