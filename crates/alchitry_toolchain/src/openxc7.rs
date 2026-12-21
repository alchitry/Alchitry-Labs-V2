use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
};

use fs4::{FileExt, TryLockError};
use serde::{Deserialize, Serialize};

use crate::{
    Artifact, CancelToken, InstallKind, InstallLock, InstallStage, Platform, Progress,
    ToolchainError,
    install::{directory_size, extract_tgz_strip, timestamp},
    overlay::{fetch_artifact, trim_openxc7},
    platform::{openxc7_keep_globs, openxc7_release, platform_spec},
    store::dev_target_dir,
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
    read_only: bool,
}

#[derive(Serialize, Deserialize)]
struct State {
    active: String,
}

impl OpenXc7Store {
    /// The per-user openXC7 store. `ALCHITRY_OPENXC7_STORE` relocates it (used by tests and CI).
    pub fn user() -> Self {
        let root = std::env::var_os("ALCHITRY_OPENXC7_STORE")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::data_local_dir()
                    .unwrap_or_else(std::env::temp_dir)
                    .join("alchitry")
                    .join("tools")
                    .join("openxc7")
            });
        Self {
            root,
            kind: InstallKind::User,
            read_only: false,
        }
    }

    pub fn bundled() -> Option<Self> {
        let root = std::env::current_exe()
            .ok()?
            .parent()?
            .join("tools")
            .join("openxc7");
        root.exists().then_some(Self {
            root,
            kind: InstallKind::Bundled,
            read_only: true,
        })
    }

    pub fn dev() -> Self {
        Self {
            root: dev_target_dir().join("tools").join("openxc7"),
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
        FileExt::lock(&file)?;
        Ok(InstallLock::new(file))
    }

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
        match FileExt::try_lock(&file) {
            Ok(()) => Ok(InstallLock::new(file)),
            Err(TryLockError::WouldBlock) => Err(ToolchainError::Busy),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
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
        let state: State =
            serde_json::from_slice(&fs::read(self.root.join("state.json")).ok()?).ok()?;
        self.list()
            .into_iter()
            .find(|install| install.version == state.active)
    }

    pub fn set_active(&self, version: &str) -> Result<(), ToolchainError> {
        if self.read_only {
            return Err(read_only_error());
        }
        let install = self
            .list()
            .into_iter()
            .find(|install| install.version == version)
            .ok_or_else(|| {
                ToolchainError::InvalidConfig(format!("openXC7 `{version}` is not installed"))
            })?;
        let state_path = self.root.join("state.json");
        let temp_path = self.root.join(format!(".state-{}.tmp", std::process::id()));
        let data = serde_json::to_vec(&State {
            active: install.version,
        })
        .map_err(|error| ToolchainError::InvalidConfig(error.to_string()))?;
        fs::write(&temp_path, data)?;
        fs::rename(temp_path, state_path)?;
        Ok(())
    }

    pub fn clear_active(&self) -> Result<(), ToolchainError> {
        if self.read_only {
            return Err(read_only_error());
        }
        match fs::remove_file(self.root.join("state.json")) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    /// Removes a downloaded openXC7 version. If it was active, switches to the newest
    /// remaining version (or clears the active selection when none remain).
    pub fn remove(&self, version: &str) -> Result<(), ToolchainError> {
        if self.read_only {
            return Err(read_only_error());
        }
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
        let _lock = self.lock()?;
        let doomed = self.staging_dir(&format!("{version}.removing"));
        if doomed.exists() {
            fs::remove_dir_all(&doomed)?;
        }
        fs::create_dir_all(doomed.parent().unwrap_or(&self.root))?;
        fs::rename(&install.root, &doomed)?;
        fs::remove_dir_all(&doomed)?;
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
        let file = File::create(install.root.join("openxc7.json"))?;
        serde_json::to_writer_pretty(file, install)
            .map_err(|error| ToolchainError::InvalidConfig(error.to_string()))?;
        Ok(())
    }
}

pub fn locate_openxc7() -> Option<InstalledOpenXc7> {
    locate_openxc7_in(
        std::env::var_os("ALCHITRY_OPENXC7").map(PathBuf::from),
        &OpenXc7Store::user(),
        OpenXc7Store::bundled().as_ref(),
        &OpenXc7Store::dev(),
    )
}

pub fn locate_openxc7_in(
    env_override: Option<PathBuf>,
    user: &OpenXc7Store,
    bundled: Option<&OpenXc7Store>,
    dev: &OpenXc7Store,
) -> Option<InstalledOpenXc7> {
    if let Some(path) = env_override {
        return load_override(&path);
    }
    if let Some(installed) = user.active() {
        return Some(installed);
    }
    if let Some(bundled) = bundled
        && let Some(installed) = bundled
            .active()
            .or_else(|| bundled.list().into_iter().next())
    {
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
        fs::remove_dir_all(&staging)?;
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
            let _ = fs::remove_dir_all(&staging);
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
            fs::remove_dir_all(&backup)?;
        }
        fs::rename(&final_root, &backup)?;
    }
    if let Err(error) = fs::rename(&staging, &final_root) {
        if had_previous {
            let _ = fs::rename(&backup, &final_root);
        }
        return Err(error.into());
    }
    if had_previous {
        let _ = fs::remove_dir_all(backup);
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

fn read_only_error() -> ToolchainError {
    ToolchainError::Unsupported(
        "the bundled openXC7 store is read-only; updates are installed to the user store"
            .to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use std::fs;

    use flate2::{Compression, write::GzEncoder};
    use sha2::{Digest, Sha256};

    use super::{OpenXc7Store, install_openxc7_artifact, locate_openxc7_in};
    use crate::{
        Artifact, CancelToken, InstallKind, NoopProgress, Platform, platform::openxc7_keep_globs,
    };

    fn fixture_openxc7_archive(root: &std::path::Path, name: &str) -> Artifact {
        let archive_path = root.join(name);
        let file = fs::File::create(&archive_path).unwrap();
        let encoder = GzEncoder::new(file, Compression::fast());
        let mut archive = tar::Builder::new(encoder);
        for (path, contents) in [
            ("bin/nextpnr-xilinx", b"nextpnr".as_slice()),
            ("bin/fasm2frames", b"fasm".as_slice()),
            ("bin/xc7frames2bit", b"frames".as_slice()),
            (
                "share/nextpnr/himbaechel/xilinx/chipdb-xc7a50t.bin",
                b"chipdb".as_slice(),
            ),
            (
                "share/nextpnr/external/prjxray-db/artix7/xc7a50t/tile.db",
                b"tile".as_slice(),
            ),
            (
                "share/nextpnr/external/prjxray-db/artix7/xc7k325t/tile.db",
                b"unused".as_slice(),
            ),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            archive.append_data(&mut header, path, contents).unwrap();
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

    #[test]
    fn openxc7_store_installs_switches_and_removes_versions_independently() {
        let root =
            std::env::temp_dir().join(format!("alchitry-openxc7-store-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let store = OpenXc7Store::at(root.join("store"), InstallKind::User);
        let globs = openxc7_keep_globs().unwrap();

        let old_artifact = fixture_openxc7_archive(&root, "openxc7-old.tgz");
        let new_artifact = fixture_openxc7_archive(&root, "openxc7-new.tgz");

        let first = install_openxc7_artifact(
            &store,
            Platform::LinuxX64,
            "2026-10-01",
            &old_artifact,
            &globs,
            &NoopProgress,
            &CancelToken::default(),
        )
        .unwrap();
        assert_eq!(first.version, "2026-10-01");
        assert!(
            !first
                .root
                .join("share/nextpnr/external/prjxray-db/artix7/xc7k325t/tile.db")
                .exists()
        );
        assert_eq!(store.active().unwrap().version, "2026-10-01");

        let second = install_openxc7_artifact(
            &store,
            Platform::LinuxX64,
            "2026-12-15",
            &new_artifact,
            &globs,
            &NoopProgress,
            &CancelToken::default(),
        )
        .unwrap();
        assert_eq!(second.version, "2026-12-15");
        assert_eq!(store.active().unwrap().version, "2026-12-15");
        assert_eq!(store.list().len(), 2);

        store.set_active("2026-10-01").unwrap();
        assert_eq!(store.active().unwrap().version, "2026-10-01");

        // Removing the active version falls back to the newest remaining one.
        store.remove("2026-10-01").unwrap();
        assert_eq!(store.list().len(), 1);
        assert_eq!(store.active().unwrap().version, "2026-12-15");

        // Removing the last version clears active cleanly.
        store.remove("2026-12-15").unwrap();
        assert!(store.list().is_empty());
        assert!(store.active().is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn locate_openxc7_prefers_override_then_user_then_bundled() {
        let root =
            std::env::temp_dir().join(format!("alchitry-openxc7-locate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let user = OpenXc7Store::at(root.join("user"), InstallKind::User);
        let bundled = OpenXc7Store::at(root.join("bundled"), InstallKind::User);
        let dev = OpenXc7Store::at(root.join("dev"), InstallKind::Dev);
        let globs = openxc7_keep_globs().unwrap();
        let artifact = fixture_openxc7_archive(&root, "openxc7.tgz");

        install_openxc7_artifact(
            &bundled,
            Platform::LinuxX64,
            "2026-11-01",
            &artifact,
            &globs,
            &NoopProgress,
            &CancelToken::default(),
        )
        .unwrap();
        let bundled = OpenXc7Store::at(root.join("bundled"), InstallKind::Bundled);
        let located = locate_openxc7_in(None, &user, Some(&bundled), &dev).unwrap();
        assert_eq!(located.kind, InstallKind::Bundled);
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
        let located = locate_openxc7_in(None, &user, Some(&bundled), &dev).unwrap();
        assert_eq!(located.kind, InstallKind::User);
        assert_eq!(located.version, "2026-12-15");

        user.clear_active().unwrap();
        let located = locate_openxc7_in(None, &user, Some(&bundled), &dev).unwrap();
        assert_eq!(located.kind, InstallKind::Bundled);

        let override_dir = root.join("custom");
        fs::create_dir_all(&override_dir).unwrap();
        let located = locate_openxc7_in(Some(override_dir), &user, Some(&bundled), &dev).unwrap();
        assert_eq!(located.kind, InstallKind::Override);

        let _ = fs::remove_dir_all(&root);
    }
}
