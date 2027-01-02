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
use tar::Archive;
use zip::ZipArchive;

use crate::{
    CancelToken, InstallStage, Platform, Progress, Release, ToolchainError,
    install::{cached_archive_valid, download, hash_file},
    platform::{ty_artifact, ty_version},
    store_util,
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

impl TyStore {
    pub fn user() -> Self {
        Self {
            root: store_util::user_store_root("ALCHITRY_TY_STORE", &["tools", "ty"]),
        }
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
        if let Some(active) = store_util::read_active_id(&self.root)
            && let Some(found) = installs.iter().find(|install| install.version == active)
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
        store_util::write_active_id(&self.root, install.version)
    }

    pub fn clear_active(&self) -> Result<(), ToolchainError> {
        store_util::clear_active_id(&self.root)
    }

    /// Removes a downloaded Ty version. If it was active, switches to the newest
    /// remaining version (or clears the active selection when none remain).
    pub fn remove(&self, version: &str) -> Result<(), ToolchainError> {
        let _lock = store_util::lock_dir(&self.root)?;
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
        store_util::remove_dir_all_with_retry(&target)?;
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
    let _lock = store_util::lock_dir(&store.root)?;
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
    let install_result = (|| -> Result<PathBuf, ToolchainError> {
        extract_binary(&archive_path, &staged_binary, &release.sha256)?;
        set_executable(&staged_binary)?;
        fs::create_dir_all(&version_root)?;
        let destination = version_root.join(format!("ty{}", platform_exe_suffix(platform)));
        #[cfg(windows)]
        if destination.exists() {
            fs::remove_file(&destination)?;
        }
        store_util::rename_with_retry(&staged_binary, &destination)?;
        Ok(destination)
    })();
    let _ = store_util::remove_dir_all_with_retry(&staging);
    let destination = install_result?;
    progress.stage(InstallStage::Activate);
    store.set_active(&version)?;
    Ok(TyBinary {
        path: destination,
        source: TySource::Managed,
    })
}

pub fn ty_version_of(path: &Path) -> Option<String> {
    let output =
        crate::process::retry_executable_file_busy(|| Command::new(path).arg("--version").output())
            .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    stdout.lines().chain(stderr.lines()).find_map(|line| {
        line.split_whitespace().find_map(|token| {
            let stripped = token.strip_prefix('v').unwrap_or(token);
            stripped
                .chars()
                .next()
                .is_some_and(|character| character.is_ascii_digit())
                .then(|| stripped.to_owned())
        })
    })
}

fn compare_versions(left: &str, right: &str) -> Ordering {
    fn split(version: &str) -> (Vec<u64>, Option<&str>) {
        let (core, pre) = match version.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (version, None),
        };
        let nums = core
            .split('.')
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect::<Vec<_>>();
        (nums, pre)
    }
    let (l_nums, l_pre) = split(left);
    let (r_nums, r_pre) = split(right);
    l_nums
        .cmp(&r_nums)
        .then_with(|| match (l_pre, r_pre) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(l), Some(r)) => l.cmp(r),
        })
        .then_with(|| left.cmp(right))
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
        cmp::Ordering,
        fs,
        io::Write as _,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering as AtomicOrdering},
    };

    use flate2::{Compression, write::GzEncoder};
    use zip::{ZipWriter, write::SimpleFileOptions};

    #[cfg(unix)]
    use super::ty_version_of;
    use super::{TySource, TyStore, compare_versions, extract_binary, locate_ty_from};
    use crate::{Platform, ToolchainError};

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let id = NEXT_ID.fetch_add(1, AtomicOrdering::Relaxed);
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

    fn seed_versions(temp: &TestDirectory, versions: &[&str]) -> (TyStore, &'static str) {
        let store = TyStore::at(&temp.0);
        let binary_name = if cfg!(windows) { "ty.exe" } else { "ty" };
        for version in versions {
            fs::create_dir_all(temp.0.join(version)).unwrap();
            fs::write(temp.0.join(version).join(binary_name), b"ty").unwrap();
        }
        (store, binary_name)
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
    fn locate_ty_from_falls_back_from_invalid_env_to_path_to_managed_to_none() {
        let temp = TestDirectory::new();
        let path_dir = temp.0.join("path");
        let path_binary = path_dir.join("ty");
        fs::create_dir_all(&path_dir).unwrap();
        fs::write(&path_binary, b"path").unwrap();

        let store_dir = temp.0.join("store");
        let store = TyStore::at(&store_dir);
        let binary_name = if cfg!(windows) { "ty.exe" } else { "ty" };
        fs::create_dir_all(store_dir.join("1.5.0")).unwrap();
        fs::write(store_dir.join("1.5.0").join(binary_name), b"managed").unwrap();

        // Invalid env override falls through to PATH over managed.
        let from_path = locate_ty_from(
            Some(temp.0.join("missing-env-ty")),
            Some(path_dir.into_os_string()),
            Platform::LinuxX64,
            &store,
        )
        .unwrap();
        assert_eq!(from_path.source, TySource::User);
        assert_eq!(from_path.path, path_binary);

        // Empty PATH falls back to managed.
        let from_managed = locate_ty_from(None, None, Platform::LinuxX64, &store).unwrap();
        assert_eq!(from_managed.source, TySource::Managed);

        // Empty store and no env/PATH returns None.
        let empty_store = TyStore::at(temp.0.join("empty"));
        assert_eq!(
            locate_ty_from(None, None, Platform::LinuxX64, &empty_store),
            None
        );
    }

    #[test]
    fn installed_versions_only_lists_directories_with_ty_binary() {
        let temp = TestDirectory::new();
        let (store, _) = seed_versions(&temp, &["1.5.0"]);
        fs::create_dir_all(temp.0.join("broken")).unwrap();
        fs::create_dir_all(temp.0.join("cache")).unwrap();

        assert_eq!(store.installed_versions(), ["1.5.0"]);
    }

    #[test]
    fn ty_store_defaults_active_to_newest_version() {
        let temp = TestDirectory::new();
        let (store, _) = seed_versions(&temp, &["1.4.0", "1.5.0", "1.10.0"]);
        assert_eq!(store.active().unwrap().version, "1.10.0");
    }

    #[test]
    fn ty_store_set_active_controls_managed_locate_result() {
        let temp = TestDirectory::new();
        let (store, binary_name) = seed_versions(&temp, &["1.4.0", "1.5.0"]);

        store.set_active("1.4.0").unwrap();
        assert_eq!(store.active().unwrap().version, "1.4.0");
        let located = locate_ty_from(None, None, Platform::host().unwrap(), &store).unwrap();
        assert_eq!(located.source, TySource::Managed);
        assert!(located.path.ends_with(format!("1.4.0/{binary_name}")));

        assert!(matches!(
            store.set_active("9.9.9"),
            Err(ToolchainError::InvalidConfig(_))
        ));
    }

    #[test]
    fn ty_store_remove_active_falls_back_and_clears_when_empty() {
        let temp = TestDirectory::new();
        let (store, _) = seed_versions(&temp, &["1.4.0", "1.5.0"]);
        store.set_active("1.4.0").unwrap();

        store.remove("1.4.0").unwrap();
        assert_eq!(store.active().unwrap().version, "1.5.0");
        assert_eq!(store.list().len(), 1);

        store.remove("1.5.0").unwrap();
        assert!(store.active().is_none());
        assert!(store.list().is_empty());
    }

    #[test]
    fn ty_store_remove_preserves_active_for_inactive_and_rejects_missing() {
        let temp = TestDirectory::new();
        let (store, _) = seed_versions(&temp, &["1.4.0", "1.5.0"]);
        store.set_active("1.4.0").unwrap();

        store.remove("1.5.0").unwrap();
        assert_eq!(store.active().unwrap().version, "1.4.0");
        assert!(matches!(
            store.remove("missing"),
            Err(ToolchainError::InvalidConfig(_))
        ));
    }

    #[test]
    fn compare_versions_orders_numerically() {
        assert_eq!(compare_versions("1.10.0", "1.2.0"), Ordering::Greater);
        assert_eq!(compare_versions("1.2.0", "1.10.0"), Ordering::Less);
        assert_eq!(compare_versions("1.5.0", "1.5.0"), Ordering::Equal);
    }

    #[test]
    fn extract_binary_handles_tar_gz_zip_and_missing_executable() {
        let temp = TestDirectory::new();

        // .tar.gz with nested `ty`
        let tgz = temp.0.join("ty.tar.gz");
        {
            let file = fs::File::create(&tgz).unwrap();
            let mut archive = tar::Builder::new(GzEncoder::new(file, Compression::fast()));
            let mut header = tar::Header::new_gnu();
            header.set_size(5);
            header.set_mode(0o755);
            header.set_cksum();
            archive
                .append_data(&mut header, "ty-1.5.0/ty", &b"elf64"[..])
                .unwrap();
            archive.into_inner().unwrap().finish().unwrap();
        }
        let dest_unix = temp.0.join("out-ty");
        extract_binary(&tgz, &dest_unix, "hash").unwrap();
        assert_eq!(fs::read(&dest_unix).unwrap(), b"elf64");

        // .zip with nested `ty.exe`
        let zip_path = temp.0.join("ty.zip");
        {
            let file = fs::File::create(&zip_path).unwrap();
            let mut zip = ZipWriter::new(file);
            zip.start_file("ty-1.5.0/ty.exe", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"pe64").unwrap();
            zip.finish().unwrap();
        }
        let dest_win = temp.0.join("out-ty.exe");
        extract_binary(&zip_path, &dest_win, "hash").unwrap();
        assert_eq!(fs::read(&dest_win).unwrap(), b"pe64");

        // Missing executable in archive
        let empty_zip = temp.0.join("empty.zip");
        {
            let file = fs::File::create(&empty_zip).unwrap();
            let mut zip = ZipWriter::new(file);
            zip.start_file("README.txt", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"hi").unwrap();
            zip.finish().unwrap();
        }
        assert!(matches!(
            extract_binary(&empty_zip, &temp.0.join("none"), "hash"),
            Err(ToolchainError::InvalidArchive(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn ty_version_of_parses_version_and_handles_failure() {
        use std::os::unix::fs::PermissionsExt;

        let temp = TestDirectory::new();
        let ok_script = temp.0.join("fake-ty");
        fs::write(&ok_script, "#!/bin/sh\necho 'ty 1.5.2 (abcdef)'\n").unwrap();
        fs::set_permissions(&ok_script, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(ty_version_of(&ok_script).as_deref(), Some("1.5.2"));

        let fail_script = temp.0.join("fail-ty");
        fs::write(&fail_script, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&fail_script, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(ty_version_of(&fail_script), None);
        assert_eq!(ty_version_of(&temp.0.join("missing")), None);
    }
}
