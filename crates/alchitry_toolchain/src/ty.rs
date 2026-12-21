use std::{
    cmp::Ordering,
    ffi::OsString,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use tar::Archive;
use zip::ZipArchive;

use crate::{
    CancelToken, InstallStage, Platform, Progress, Release, ToolchainError,
    install::{cached_archive_valid, download, hash_file},
    platform::{ty_artifact, ty_version},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TySource {
    Env,
    User,
    Managed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TyBinary {
    pub path: PathBuf,
    pub source: TySource,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledTy {
    pub version: String,
    pub path: PathBuf,
    pub source: TySource,
    pub size_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct TyStore {
    root: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct State {
    active: String,
}

impl TyStore {
    pub fn user() -> Self {
        let root = std::env::var_os("ALCHITRY_TY_STORE")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::data_local_dir()
                    .unwrap_or_else(std::env::temp_dir)
                    .join("alchitry")
                    .join("tools")
                    .join("ty")
            });
        Self { root }
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn list(&self) -> Vec<InstalledTy> {
        let platform = Platform::host().ok();
        let binary_name = format!("ty{}", platform.map(platform_exe_suffix).unwrap_or(""));
        let mut installs = fs::read_dir(&self.root)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || name == "cache" || !path.is_dir() {
                    return None;
                }
                let binary = path.join(&binary_name);
                if !binary.is_file() {
                    return None;
                }
                let size_bytes = fs::metadata(&binary).map_or(0, |meta| meta.len());
                Some(InstalledTy {
                    version: name,
                    path: binary,
                    source: TySource::Managed,
                    size_bytes,
                })
            })
            .collect::<Vec<_>>();
        installs.sort_by(|left, right| compare_versions(&right.version, &left.version));
        installs
    }

    pub fn installed_versions(&self) -> Vec<String> {
        let mut versions = self
            .list()
            .into_iter()
            .map(|install| install.version)
            .collect::<Vec<_>>();
        versions.sort();
        versions
    }

    pub fn active(&self) -> Option<InstalledTy> {
        let installs = self.list();
        if let Ok(bytes) = fs::read(self.root.join("state.json"))
            && let Ok(state) = serde_json::from_slice::<State>(&bytes)
            && let Some(found) = installs
                .iter()
                .find(|install| install.version == state.active)
        {
            return Some(found.clone());
        }
        installs.into_iter().next()
    }

    pub fn set_active(&self, version: &str) -> Result<(), ToolchainError> {
        let install = self
            .list()
            .into_iter()
            .find(|install| install.version == version)
            .ok_or_else(|| {
                ToolchainError::InvalidConfig(format!("ty `{version}` is not installed"))
            })?;
        fs::create_dir_all(&self.root)?;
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
        match fs::remove_file(self.root.join("state.json")) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    /// Removes a downloaded Ty version. If it was active, switches to the newest
    /// remaining version (or clears the active selection when none remain).
    pub fn remove(&self, version: &str) -> Result<(), ToolchainError> {
        let exists = self.list().iter().any(|install| install.version == version);
        if !exists {
            return Err(ToolchainError::InvalidConfig(format!(
                "ty `{version}` is not installed"
            )));
        }
        let was_active = self
            .active()
            .is_some_and(|active| active.version == version);
        let target = self.root.join(version);
        fs::remove_dir_all(&target)?;
        if was_active {
            if let Some(next) = self.list().into_iter().next() {
                self.set_active(&next.version)?;
            } else {
                self.clear_active()?;
            }
        }
        Ok(())
    }
}

pub fn locate_ty() -> Option<TyBinary> {
    let platform = Platform::host().ok()?;
    locate_ty_from(
        std::env::var_os("ALCHITRY_TY").map(PathBuf::from),
        std::env::var_os("PATH"),
        platform,
        &TyStore::user(),
    )
}

pub fn locate_ty_in(store: &TyStore) -> Option<TyBinary> {
    let platform = Platform::host().ok()?;
    locate_ty_from(
        std::env::var_os("ALCHITRY_TY").map(PathBuf::from),
        std::env::var_os("PATH"),
        platform,
        store,
    )
}

fn locate_ty_from(
    env_override: Option<PathBuf>,
    path: Option<OsString>,
    platform: Platform,
    store: &TyStore,
) -> Option<TyBinary> {
    let executable = |path: PathBuf| path.is_file().then_some(path);
    if let Some(path) = env_override.and_then(executable) {
        return Some(TyBinary {
            path,
            source: TySource::Env,
        });
    }

    let name = format!("ty{}", platform_exe_suffix(platform));
    if let Some(path) = path {
        for directory in std::env::split_paths(&path) {
            if let Some(path) = executable(directory.join(&name)) {
                return Some(TyBinary {
                    path,
                    source: TySource::User,
                });
            }
        }
    }

    store.active().map(|installed| TyBinary {
        path: installed.path,
        source: TySource::Managed,
    })
}

pub fn install_ty(
    progress: &dyn Progress,
    cancel: &CancelToken,
) -> Result<TyBinary, ToolchainError> {
    install_ty_to(&TyStore::user(), progress, cancel)
}

pub fn install_ty_to(
    store: &TyStore,
    progress: &dyn Progress,
    cancel: &CancelToken,
) -> Result<TyBinary, ToolchainError> {
    let platform = Platform::host()?;
    let artifact = ty_artifact(platform)?;
    let version = ty_version()?;
    let version_root = store.root.join(&version);
    let cache = store.root.join("cache");
    fs::create_dir_all(&cache)?;
    let archive_path = cache.join(format!("{}-{}", artifact.sha256, artifact.name));
    let release = Release {
        id: format!("ty-{version}-{}", platform.key()),
        date: version.clone(),
        platform: platform.key().to_owned(),
        url: artifact.url,
        sha256: artifact.sha256,
        size: artifact.size.unwrap_or_default(),
    };

    cancel.check()?;
    progress.stage(InstallStage::Download);
    if !cached_archive_valid(&archive_path, &release.sha256)? {
        download(&release, &archive_path, progress, cancel)?;
    }
    progress.stage(InstallStage::Verify);
    let actual = hash_file(&archive_path)?;
    if !actual.eq_ignore_ascii_case(&release.sha256) {
        let _ = fs::remove_file(&archive_path);
        return Err(ToolchainError::Checksum {
            expected: release.sha256,
            actual,
        });
    }

    let sequence = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let staging = store
        .root
        .join(format!(".ty-stage-{}-{sequence}", std::process::id()));
    fs::create_dir_all(&staging)?;
    let staged_binary = staging.join(format!("ty{}", platform_exe_suffix(platform)));
    progress.stage(InstallStage::Extract);
    progress.log("Extracting the ty executable");
    let extraction = extract_binary(&archive_path, &staged_binary, &release.sha256);
    if let Err(error) = extraction {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    set_executable(&staged_binary)?;

    fs::create_dir_all(&version_root)?;
    let destination = version_root.join(format!("ty{}", platform_exe_suffix(platform)));
    if destination.exists() {
        fs::remove_file(&destination)?;
    }
    fs::rename(&staged_binary, &destination)?;
    fs::remove_dir_all(&staging)?;
    progress.stage(InstallStage::Activate);
    store.set_active(&version)?;
    Ok(TyBinary {
        path: destination,
        source: TySource::Managed,
    })
}

pub fn ty_version_of(path: &Path) -> Option<String> {
    let output = Command::new(path).arg("--version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    stdout.lines().chain(stderr.lines()).find_map(|line| {
        line.split_whitespace()
            .find(|token| {
                token
                    .chars()
                    .next()
                    .is_some_and(|character| character.is_ascii_digit())
            })
            .map(|version| version.trim_start_matches('v').to_owned())
    })
}

fn compare_versions(left: &str, right: &str) -> Ordering {
    let parse = |version: &str| {
        version
            .split('.')
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect::<Vec<_>>()
    };
    parse(left).cmp(&parse(right)).then_with(|| left.cmp(right))
}

fn extract_binary(
    archive_path: &Path,
    destination: &Path,
    archive_hash: &str,
) -> Result<(), ToolchainError> {
    if archive_path
        .extension()
        .is_some_and(|extension| extension == "zip")
    {
        let file = File::open(archive_path)?;
        let mut archive = ZipArchive::new(file)
            .map_err(|error| ToolchainError::InvalidArchive(error.to_string()))?;
        for index in 0..archive.len() {
            let mut entry = archive
                .by_index(index)
                .map_err(|error| ToolchainError::InvalidArchive(error.to_string()))?;
            if entry.is_file()
                && entry
                    .name()
                    .map_err(|error| ToolchainError::InvalidArchive(error.to_string()))?
                    .rsplit('/')
                    .next()
                    == Some("ty.exe")
            {
                let mut output = File::create(destination)?;
                io::copy(&mut entry, &mut output)?;
                return Ok(());
            }
        }
    } else {
        let file = File::open(archive_path)?;
        let mut archive = Archive::new(GzDecoder::new(file));
        let entries = archive
            .entries()
            .map_err(|error| ToolchainError::InvalidArchive(error.to_string()))?;
        for entry in entries {
            let mut entry =
                entry.map_err(|error| ToolchainError::InvalidArchive(error.to_string()))?;
            if entry.header().entry_type().is_file()
                && entry
                    .path()
                    .ok()
                    .and_then(|path| path.file_name().map(|name| name == "ty"))
                    .unwrap_or(false)
            {
                let mut output = File::create(destination)?;
                io::copy(&mut entry, &mut output)?;
                return Ok(());
            }
        }
    }
    Err(ToolchainError::InvalidArchive(format!(
        "archive {archive_hash} does not contain the ty executable"
    )))
}

fn set_executable(
    #[cfg_attr(not(unix), allow(unused_variables))] path: &Path,
) -> Result<(), ToolchainError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(path)?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

fn platform_exe_suffix(platform: Platform) -> &'static str {
    if platform == Platform::WindowsX64 {
        ".exe"
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::{TySource, TyStore, locate_ty_from};
    use crate::Platform;

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("alchitry-ty-test-{}-{id}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn locate_prefers_environment_override_over_path_and_managed_binary() {
        let temp = TestDirectory::new();
        let env_binary = temp.0.join("custom-ty");
        let path_dir = temp.0.join("path");
        let path_binary = path_dir.join("ty");
        let store = TyStore::at(temp.0.join("store"));
        fs::create_dir_all(&path_dir).unwrap();
        fs::write(&env_binary, b"env").unwrap();
        fs::write(&path_binary, b"path").unwrap();

        let located = locate_ty_from(
            Some(env_binary.clone()),
            Some(path_dir.into_os_string()),
            Platform::LinuxX64,
            &store,
        )
        .unwrap();

        assert_eq!(located.path, env_binary);
        assert_eq!(located.source, TySource::Env);
    }

    #[test]
    fn installed_versions_only_lists_directories_with_ty_binary() {
        let temp = TestDirectory::new();
        let store = TyStore::at(&temp.0);
        let binary_name = if cfg!(windows) { "ty.exe" } else { "ty" };
        fs::create_dir_all(temp.0.join("1.5.0")).unwrap();
        fs::write(temp.0.join("1.5.0").join(binary_name), b"ty").unwrap();
        fs::create_dir_all(temp.0.join("broken")).unwrap();
        fs::create_dir_all(temp.0.join("cache")).unwrap();

        assert_eq!(store.installed_versions(), ["1.5.0"]);
    }

    #[test]
    fn ty_store_switches_active_version_and_removes_versions() {
        let temp = TestDirectory::new();
        let store = TyStore::at(&temp.0);
        let binary_name = if cfg!(windows) { "ty.exe" } else { "ty" };
        for version in ["1.4.0", "1.5.0"] {
            fs::create_dir_all(temp.0.join(version)).unwrap();
            fs::write(temp.0.join(version).join(binary_name), b"ty").unwrap();
        }

        // Without state.json, active defaults to newest installed version.
        assert_eq!(store.active().unwrap().version, "1.5.0");

        store.set_active("1.4.0").unwrap();
        assert_eq!(store.active().unwrap().version, "1.4.0");
        let located = locate_ty_from(None, None, Platform::host().unwrap(), &store).unwrap();
        assert_eq!(located.source, TySource::Managed);
        assert!(located.path.ends_with(format!("1.4.0/{binary_name}")));

        // Removing the active version activates the newest remaining one.
        store.remove("1.4.0").unwrap();
        assert_eq!(store.active().unwrap().version, "1.5.0");
        assert_eq!(store.list().len(), 1);

        store.remove("1.5.0").unwrap();
        assert!(store.active().is_none());
        assert!(store.list().is_empty());
    }
}
