use std::{
    fs::{self, File},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    Artifact, CancelToken, InstallKind, InstallLock, InstallStage, Platform, Progress,
    ToolchainError,
    install::{directory_size, extract_tgz_strip, timestamp},
    overlay::{fetch_artifact, trim_openxc7},
    platform::{openxc7_keep_globs, openxc7_release, platform_spec},
    store::dev_target_dir,
    store_util,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledOpenXc7 {
    pub version: String,
    pub root: PathBuf,
    pub kind: InstallKind,
    pub platform: String,
    pub size_bytes: u64,
    pub installed_at: String,
}

#[derive(Clone, Debug)]
pub struct OpenXc7Store {
    root: PathBuf,
    kind: InstallKind,
}

impl OpenXc7Store {
    /// The per-user openXC7 store. `ALCHITRY_OPENXC7_STORE` relocates it (used by tests and CI).
    pub fn user() -> Self {
        Self {
            root: store_util::user_store_root("ALCHITRY_OPENXC7_STORE", &["tools", "openxc7"]),
            kind: InstallKind::User,
        }
    }

    pub fn dev() -> Self {
        Self {
            root: dev_target_dir().join("tools").join("openxc7"),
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

    pub fn try_lock(&self) -> Result<InstallLock, ToolchainError> {
        store_util::try_lock_dir(&self.root)
    }

    pub fn list(&self) -> Vec<InstalledOpenXc7> {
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
                && path
                    .file_name()
                    .is_some_and(|name| name != ".staging" && name != "cache")
                && let Some(installed) = read_installed(&path, self.kind)
            {
                installs.push(installed);
            }
        }
        installs.sort_by(|left, right| right.version.cmp(&left.version));
        installs.dedup_by(|left, right| left.version == right.version);
        installs
    }

    pub fn active(&self) -> Option<InstalledOpenXc7> {
        let active = store_util::read_active_id(&self.root)?;
        self.list()
            .into_iter()
            .find(|install| install.version == active)
    }

    pub fn set_active(&self, version: &str) -> Result<(), ToolchainError> {
        let install = self
            .list()
            .into_iter()
            .find(|install| install.version == version)
            .ok_or_else(|| {
                ToolchainError::InvalidConfig(format!("openXC7 `{version}` is not installed"))
            })?;
        store_util::write_active_id(&self.root, install.version)
    }

    pub fn clear_active(&self) -> Result<(), ToolchainError> {
        store_util::clear_active_id(&self.root)
    }

    /// Removes a downloaded openXC7 version. If it was active, switches to the newest
    /// remaining version (or clears the active selection when none remain).
    pub fn remove(&self, version: &str) -> Result<(), ToolchainError> {
        let _lock = self.lock()?;
        let install = self
            .list()
            .into_iter()
            .find(|install| install.version == version && install.root != self.root)
            .ok_or_else(|| {
                ToolchainError::InvalidConfig(format!("openXC7 `{version}` is not installed"))
            })?;
        let was_active = self
            .active()
            .is_some_and(|active| active.version == version);
        let doomed = self.staging_dir(&format!("{version}.removing"));
        store_util::remove_dir_via_staging(&self.root, &install.root, &doomed)?;
        if was_active {
            if let Some(next) = self.list().into_iter().next() {
                self.set_active(&next.version)?;
            } else {
                self.clear_active()?;
            }
        }
        Ok(())
    }

    pub(crate) fn staging_dir(&self, id: &str) -> PathBuf {
        self.root.join(".staging").join(id)
    }

    pub(crate) fn install_dir(&self, version: &str) -> PathBuf {
        self.root.join(version)
    }

    pub fn write_install(&self, install: &InstalledOpenXc7) -> Result<(), ToolchainError> {
        store_util::write_json_pretty(&install.root.join("openxc7.json"), install)
    }
}

pub fn locate_openxc7() -> Option<InstalledOpenXc7> {
    locate_openxc7_in(
        std::env::var_os("ALCHITRY_OPENXC7").map(PathBuf::from),
        &OpenXc7Store::user(),
        &OpenXc7Store::dev(),
    )
}

pub fn locate_openxc7_in(
    env_override: Option<PathBuf>,
    user: &OpenXc7Store,
    dev: &OpenXc7Store,
) -> Option<InstalledOpenXc7> {
    if let Some(path) = env_override {
        return load_override(&path);
    }
    if let Some(installed) = user.active() {
        return Some(installed);
    }
    dev.active().or_else(|| dev.list().into_iter().next())
}

pub fn install_openxc7(
    progress: &dyn Progress,
    cancel: &CancelToken,
) -> Result<InstalledOpenXc7, ToolchainError> {
    install_openxc7_to(&OpenXc7Store::user(), progress, cancel)
}

pub fn install_openxc7_to(
    store: &OpenXc7Store,
    progress: &dyn Progress,
    cancel: &CancelToken,
) -> Result<InstalledOpenXc7, ToolchainError> {
    let platform = Platform::host()?;
    let spec = platform_spec(platform)?;
    let artifact = spec.openxc7.ok_or_else(|| {
        ToolchainError::Unsupported(format!(
            "the Artix-7 open source toolchain is not available on {}",
            platform.key()
        ))
    })?;
    let version = openxc7_release()?;
    install_openxc7_artifact(
        store,
        platform,
        &version,
        &artifact,
        &openxc7_keep_globs()?,
        progress,
        cancel,
    )
}

pub(crate) fn install_openxc7_artifact(
    store: &OpenXc7Store,
    platform: Platform,
    version: &str,
    artifact: &Artifact,
    keep_globs: &[String],
    progress: &dyn Progress,
    cancel: &CancelToken,
) -> Result<InstalledOpenXc7, ToolchainError> {
    cancel.check()?;
    let _lock = store.lock()?;
    if let Some(existing) = store
        .list()
        .into_iter()
        .find(|install| install.version == version)
    {
        progress.stage(InstallStage::Activate);
        store.set_active(version)?;
        return Ok(existing);
    }

    let cache = store.root().join("cache");
    fs::create_dir_all(&cache)?;
    progress.stage(InstallStage::Download);
    let archive = fetch_artifact(artifact, &cache, progress, cancel)?;
    progress.stage(InstallStage::Verify);

    let staging = store.staging_dir(version);
    if staging.exists() {
        store_util::remove_dir_all_with_retry(&staging)?;
    }
    fs::create_dir_all(&staging)?;
    let result = (|| -> Result<u64, ToolchainError> {
        progress.stage(InstallStage::Extract);
        progress.log("Extracting the openXC7 archive");
        extract_tgz_strip(&archive, &staging, "", cancel)?;
        progress.stage(InstallStage::Trim);
        trim_openxc7(&staging, keep_globs)?;
        verify_layout(&staging, platform)?;
        directory_size(&staging)
    })();
    let size_bytes = match result {
        Ok(size) => size,
        Err(error) => {
            let _ = store_util::remove_dir_all_with_retry(&staging);
            return Err(error);
        }
    };

    let final_root = store.install_dir(version);
    let installed = InstalledOpenXc7 {
        version: version.to_owned(),
        root: final_root.clone(),
        kind: store.kind(),
        platform: platform.key().to_owned(),
        size_bytes,
        installed_at: timestamp(),
    };
    store.write_install(&InstalledOpenXc7 {
        root: staging.clone(),
        ..installed.clone()
    })?;
    fs::create_dir_all(final_root.parent().unwrap_or(store.root()))?;
    let backup = store.staging_dir(&format!("{version}.previous-{}", std::process::id()));
    let had_previous = final_root.exists();
    if had_previous {
        if backup.exists() {
            store_util::remove_dir_all_with_retry(&backup)?;
        }
        store_util::rename_with_retry(&final_root, &backup)?;
    }
    if let Err(error) = store_util::rename_with_retry(&staging, &final_root) {
        if had_previous {
            let _ = store_util::rename_with_retry(&backup, &final_root);
        }
        let _ = fs::remove_dir_all(&staging);
        return Err(error.into());
    }
    if had_previous {
        let _ = store_util::remove_dir_all_with_retry(&backup);
    }
    progress.stage(InstallStage::Activate);
    store.set_active(version)?;
    Ok(installed)
}

fn verify_layout(root: &Path, platform: Platform) -> Result<(), ToolchainError> {
    let exe = if platform == Platform::WindowsX64 {
        ".exe"
    } else {
        ""
    };
    let fasm_dir = if platform == Platform::WindowsX64 {
        "libexec"
    } else {
        "bin"
    };
    let required_files = [
        root.join("bin").join(format!("nextpnr-xilinx{exe}")),
        root.join(fasm_dir).join("fasm2frames"),
        root.join("bin").join(format!("xc7frames2bit{exe}")),
        root.join("share/nextpnr/himbaechel/xilinx/chipdb-xc7a50t.bin"),
    ];
    for file in required_files {
        if !file.is_file() {
            return Err(ToolchainError::InvalidArchive(format!(
                "openXC7 archive is missing {}",
                file.strip_prefix(root).unwrap_or(&file).display()
            )));
        }
    }
    let db = root.join("share/nextpnr/external/prjxray-db/artix7");
    if !db.is_dir() {
        return Err(ToolchainError::InvalidArchive(
            "openXC7 archive is missing prjxray-db/artix7".to_owned(),
        ));
    }
    Ok(())
}

fn load_override(path: &Path) -> Option<InstalledOpenXc7> {
    if let Some(installed) = read_installed(path, InstallKind::Override) {
        return Some(installed);
    }
    if !path.is_dir() {
        return None;
    }
    Some(InstalledOpenXc7 {
        version: "environment-override".to_owned(),
        root: path.to_path_buf(),
        kind: InstallKind::Override,
        platform: Platform::host()
            .map(|platform| platform.key().to_owned())
            .unwrap_or_default(),
        size_bytes: 0,
        installed_at: String::new(),
    })
}

fn read_installed(root: &Path, kind: InstallKind) -> Option<InstalledOpenXc7> {
    let file = File::open(root.join("openxc7.json")).ok()?;
    let mut installed: InstalledOpenXc7 = serde_json::from_reader(file).ok()?;
    installed.root = root.to_path_buf();
    installed.kind = kind;
    Some(installed)
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    use flate2::{Compression, write::GzEncoder};
    use sha2::{Digest, Sha256};

    use super::{OpenXc7Store, install_openxc7_artifact, locate_openxc7_in, verify_layout};
    use crate::{
        Artifact, CancelToken, InstallKind, NoopProgress, Platform, ToolchainError,
        platform::openxc7_keep_globs,
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-openxc7-{label}-{}-{id}",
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

    fn build_archive(root: &Path, name: &str, entries: &[(&str, &[u8])]) -> Artifact {
        let archive_path = root.join(name);
        let file = fs::File::create(&archive_path).unwrap();
        let encoder = GzEncoder::new(file, Compression::fast());
        let mut archive = tar::Builder::new(encoder);
        for (path, contents) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            archive.append_data(&mut header, path, *contents).unwrap();
        }
        archive.into_inner().unwrap().finish().unwrap();
        let bytes = fs::read(&archive_path).unwrap();
        Artifact {
            name: name.to_owned(),
            url: format!("file://{}", archive_path.display()),
            sha256: crate::digest_hex(&Sha256::digest(&bytes)[..]),
            size: Some(bytes.len() as u64),
        }
    }

    fn fixture_openxc7_archive(root: &Path, name: &str) -> Artifact {
        build_archive(
            root,
            name,
            &[
                ("bin/nextpnr-xilinx", b"nextpnr"),
                ("bin/fasm2frames", b"fasm"),
                ("bin/xc7frames2bit", b"frames"),
                (
                    "share/nextpnr/himbaechel/xilinx/chipdb-xc7a50t.bin",
                    b"chipdb",
                ),
                (
                    "share/nextpnr/external/prjxray-db/artix7/xc7a50t/tile.db",
                    b"tile",
                ),
                (
                    "share/nextpnr/external/prjxray-db/artix7/xc7k325t/tile.db",
                    b"unused",
                ),
            ],
        )
    }

    #[test]
    fn install_openxc7_artifact_extracts_trims_and_activates() {
        let temp = TempDir::new("install");
        let store = OpenXc7Store::at(temp.path().join("store"), InstallKind::User);
        let globs = openxc7_keep_globs().unwrap();
        let artifact = fixture_openxc7_archive(temp.path(), "openxc7.tgz");

        let installed = install_openxc7_artifact(
            &store,
            Platform::LinuxX64,
            "2026-10-01",
            &artifact,
            &globs,
            &NoopProgress,
            &CancelToken::default(),
        )
        .unwrap();
        assert_eq!(installed.version, "2026-10-01");
        assert!(
            !installed
                .root
                .join("share/nextpnr/external/prjxray-db/artix7/xc7k325t/tile.db")
                .exists()
        );
        assert_eq!(store.active().unwrap().version, "2026-10-01");
    }

    #[test]
    fn install_openxc7_artifact_is_idempotent_and_cleans_staging_on_failure() {
        let temp = TempDir::new("idempotent");
        let store = OpenXc7Store::at(temp.path().join("store"), InstallKind::User);
        let globs = openxc7_keep_globs().unwrap();
        let artifact = fixture_openxc7_archive(temp.path(), "openxc7.tgz");

        let first = install_openxc7_artifact(
            &store,
            Platform::LinuxX64,
            "2026-10-01",
            &artifact,
            &globs,
            &NoopProgress,
            &CancelToken::default(),
        )
        .unwrap();
        store.clear_active().unwrap();

        // Reinstalling the same version short-circuits and reactivates without re-fetching.
        let broken_artifact = Artifact {
            name: "missing.tgz".to_owned(),
            url: "file:///does/not/exist.tgz".to_owned(),
            sha256: "00".repeat(32),
            size: None,
        };
        let second = install_openxc7_artifact(
            &store,
            Platform::LinuxX64,
            "2026-10-01",
            &broken_artifact,
            &globs,
            &NoopProgress,
            &CancelToken::default(),
        )
        .unwrap();
        assert_eq!(second.version, first.version);
        assert_eq!(store.active().unwrap().version, "2026-10-01");

        // An incomplete archive fails layout verification and removes its staging directory.
        let incomplete = build_archive(
            temp.path(),
            "incomplete.tgz",
            &[("bin/nextpnr-xilinx", b"x")],
        );
        let err = install_openxc7_artifact(
            &store,
            Platform::LinuxX64,
            "2026-12-31",
            &incomplete,
            &globs,
            &NoopProgress,
            &CancelToken::default(),
        );
        assert!(matches!(err, Err(ToolchainError::InvalidArchive(_))));
        assert!(!store.staging_dir("2026-12-31").exists());
    }

    #[test]
    fn openxc7_store_switches_active_version() {
        let temp = TempDir::new("switch");
        let store = OpenXc7Store::at(temp.path().join("store"), InstallKind::User);
        let globs = openxc7_keep_globs().unwrap();
        let artifact = fixture_openxc7_archive(temp.path(), "openxc7.tgz");

        for version in ["2026-10-01", "2026-12-15"] {
            install_openxc7_artifact(
                &store,
                Platform::LinuxX64,
                version,
                &artifact,
                &globs,
                &NoopProgress,
                &CancelToken::default(),
            )
            .unwrap();
        }
        assert_eq!(store.active().unwrap().version, "2026-12-15");
        assert_eq!(store.list().len(), 2);

        store.set_active("2026-10-01").unwrap();
        assert_eq!(store.active().unwrap().version, "2026-10-01");
        assert!(matches!(
            store.set_active("missing"),
            Err(ToolchainError::InvalidConfig(_))
        ));
    }

    #[test]
    fn openxc7_store_remove_active_falls_back_and_clears_when_empty() {
        let temp = TempDir::new("remove-active");
        let store = OpenXc7Store::at(temp.path().join("store"), InstallKind::User);
        let globs = openxc7_keep_globs().unwrap();
        let artifact = fixture_openxc7_archive(temp.path(), "openxc7.tgz");

        for version in ["2026-10-01", "2026-12-15"] {
            install_openxc7_artifact(
                &store,
                Platform::LinuxX64,
                version,
                &artifact,
                &globs,
                &NoopProgress,
                &CancelToken::default(),
            )
            .unwrap();
        }
        store.set_active("2026-10-01").unwrap();

        store.remove("2026-10-01").unwrap();
        assert_eq!(store.list().len(), 1);
        assert_eq!(store.active().unwrap().version, "2026-12-15");

        store.remove("2026-12-15").unwrap();
        assert!(store.list().is_empty());
        assert!(store.active().is_none());
    }

    #[test]
    fn openxc7_store_handles_missing_inactive_removal_and_busy_lock() {
        let temp = TempDir::new("misc");
        let store = OpenXc7Store::at(temp.path().join("store"), InstallKind::User);
        let globs = openxc7_keep_globs().unwrap();
        let artifact = fixture_openxc7_archive(temp.path(), "openxc7.tgz");

        for version in ["2026-10-01", "2026-12-15"] {
            install_openxc7_artifact(
                &store,
                Platform::LinuxX64,
                version,
                &artifact,
                &globs,
                &NoopProgress,
                &CancelToken::default(),
            )
            .unwrap();
        }
        store.remove("2026-10-01").unwrap();
        assert_eq!(store.active().unwrap().version, "2026-12-15");
        assert!(matches!(
            store.remove("missing"),
            Err(ToolchainError::InvalidConfig(_))
        ));

        let lock = store.lock().unwrap();
        assert!(matches!(store.try_lock(), Err(ToolchainError::Busy)));
        drop(lock);
        assert!(store.try_lock().is_ok());
    }

    #[test]
    fn verify_layout_checks_each_required_file_and_windows_layout() {
        let write_layout = |root: &Path, files: &[&str], with_db: bool| {
            for rel in files {
                let path = root.join(rel);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, b"x").unwrap();
            }
            if with_db {
                fs::create_dir_all(root.join("share/nextpnr/external/prjxray-db/artix7")).unwrap();
            }
        };

        let linux_files = [
            "bin/nextpnr-xilinx",
            "bin/fasm2frames",
            "bin/xc7frames2bit",
            "share/nextpnr/himbaechel/xilinx/chipdb-xc7a50t.bin",
        ];
        let full = TempDir::new("layout-full");
        write_layout(full.path(), &linux_files, true);
        assert!(verify_layout(full.path(), Platform::LinuxX64).is_ok());

        for omit in 0..linux_files.len() {
            let sub = TempDir::new("layout-missing");
            let subset: Vec<_> = linux_files
                .iter()
                .enumerate()
                .filter_map(|(idx, &p)| (idx != omit).then_some(p))
                .collect();
            write_layout(sub.path(), &subset, true);
            assert!(matches!(
                verify_layout(sub.path(), Platform::LinuxX64),
                Err(ToolchainError::InvalidArchive(_))
            ));
        }

        let no_db = TempDir::new("layout-nodb");
        write_layout(no_db.path(), &linux_files, false);
        assert!(matches!(
            verify_layout(no_db.path(), Platform::LinuxX64),
            Err(ToolchainError::InvalidArchive(_))
        ));

        let win = TempDir::new("layout-win");
        write_layout(
            win.path(),
            &[
                "bin/nextpnr-xilinx.exe",
                "libexec/fasm2frames",
                "bin/xc7frames2bit.exe",
                "share/nextpnr/himbaechel/xilinx/chipdb-xc7a50t.bin",
            ],
            true,
        );
        assert!(verify_layout(win.path(), Platform::WindowsX64).is_ok());
    }

    #[test]
    fn locate_openxc7_prefers_override_then_user_then_dev() {
        let temp = TempDir::new("locate");
        let root = temp.path();
        let user = OpenXc7Store::at(root.join("user"), InstallKind::User);
        let dev = OpenXc7Store::at(root.join("dev"), InstallKind::Dev);
        let globs = openxc7_keep_globs().unwrap();
        let artifact = fixture_openxc7_archive(root, "openxc7.tgz");

        install_openxc7_artifact(
            &dev,
            Platform::LinuxX64,
            "2026-11-01",
            &artifact,
            &globs,
            &NoopProgress,
            &CancelToken::default(),
        )
        .unwrap();
        let located = locate_openxc7_in(None, &user, &dev).unwrap();
        assert_eq!(located.kind, InstallKind::Dev);
        assert_eq!(located.version, "2026-11-01");

        install_openxc7_artifact(
            &user,
            Platform::LinuxX64,
            "2026-12-15",
            &artifact,
            &globs,
            &NoopProgress,
            &CancelToken::default(),
        )
        .unwrap();
        let located = locate_openxc7_in(None, &user, &dev).unwrap();
        assert_eq!(located.kind, InstallKind::User);
        assert_eq!(located.version, "2026-12-15");

        user.clear_active().unwrap();
        let located = locate_openxc7_in(None, &user, &dev).unwrap();
        assert_eq!(located.kind, InstallKind::Dev);

        let override_dir = root.join("custom");
        fs::create_dir_all(&override_dir).unwrap();
        let located = locate_openxc7_in(Some(override_dir), &user, &dev).unwrap();
        assert_eq!(located.kind, InstallKind::Override);
    }
}
