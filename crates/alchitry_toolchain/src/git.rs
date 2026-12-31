use std::{
    cmp::Ordering,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{
    CancelToken, InstallStage, Platform, Progress, Release, ToolchainError,
    install::{cached_archive_valid, directory_size, download, extract_tgz_strip, hash_file},
    platform::{git_artifact, git_version},
    store_util,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitSource {
    Env,
    User,
    Managed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitBinary {
    pub path: PathBuf,
    pub root: Option<PathBuf>,
    pub source: GitSource,
}

impl GitBinary {
    /// Builds a [`Command`] configured to run this Git executable, including the
    /// relocatable environment variables required by managed `dugite-native`
    /// distributions.
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.path);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        if self.source == GitSource::Managed
            && let Some(root) = &self.root
        {
            configure_managed_env(&mut command, root, Platform::host().ok());
        }
        command
    }

    /// Runs `git --version` and parses the semantic version string.
    pub fn version(&self) -> Option<String> {
        git_version_of_command(self.command())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledGit {
    pub version: String,
    pub root: PathBuf,
    pub path: PathBuf,
    pub source: GitSource,
    pub size_bytes: u64,
}

#[derive(Serialize, Deserialize)]
struct GitMetadata {
    version: String,
    size_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct GitStore {
    root: PathBuf,
}

impl GitStore {
    pub fn user() -> Self {
        Self {
            root: store_util::user_store_root("ALCHITRY_GIT_STORE", &["tools", "git"]),
        }
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn list(&self) -> Vec<InstalledGit> {
        let platform = Platform::host().ok();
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
                let binary = managed_git_binary(&path, platform);
                if !binary.is_file() {
                    return None;
                }
                let size_bytes = read_metadata(&path)
                    .map(|meta| meta.size_bytes)
                    .unwrap_or_else(|| fs::metadata(&binary).map_or(0, |meta| meta.len()));
                Some(InstalledGit {
                    version: name,
                    root: path,
                    path: binary,
                    source: GitSource::Managed,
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

    pub fn active(&self) -> Option<InstalledGit> {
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
                ToolchainError::InvalidConfig(format!("git `{version}` is not installed"))
            })?;
        store_util::write_active_id(&self.root, install.version)
    }

    pub fn clear_active(&self) -> Result<(), ToolchainError> {
        store_util::clear_active_id(&self.root)
    }

    /// Removes a downloaded Git version. If it was active, switches to the newest
    /// remaining version (or clears the active selection when none remain).
    pub fn remove(&self, version: &str) -> Result<(), ToolchainError> {
        let _lock = store_util::lock_dir(&self.root)?;
        let install = self
            .list()
            .into_iter()
            .find(|install| install.version == version)
            .ok_or_else(|| {
                ToolchainError::InvalidConfig(format!("git `{version}` is not installed"))
            })?;
        let was_active = self
            .active()
            .is_some_and(|active| active.version == version);
        let doomed = self
            .root
            .join(".staging")
            .join(format!("{version}.removing"));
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
}

pub fn locate_git() -> Option<GitBinary> {
    let platform = Platform::host().ok()?;
    locate_git_from(
        std::env::var_os("ALCHITRY_GIT").map(PathBuf::from),
        std::env::var_os("PATH"),
        platform,
        &GitStore::user(),
    )
}

pub fn locate_git_in(store: &GitStore) -> Option<GitBinary> {
    let platform = Platform::host().ok()?;
    locate_git_from(
        std::env::var_os("ALCHITRY_GIT").map(PathBuf::from),
        std::env::var_os("PATH"),
        platform,
        store,
    )
}

pub fn locate_git_from(
    env_override: Option<PathBuf>,
    path: Option<OsString>,
    platform: Platform,
    store: &GitStore,
) -> Option<GitBinary> {
    let executable = |candidate: PathBuf| candidate.is_file().then_some(candidate);
    if let Some(path) = env_override.and_then(executable) {
        return Some(GitBinary {
            path,
            root: None,
            source: GitSource::Env,
        });
    }

    let name = format!("git{}", platform_exe_suffix(platform));
    if let Some(path) = path {
        for directory in std::env::split_paths(&path) {
            if let Some(candidate) = executable(directory.join(&name))
                && is_usable_system_git(&candidate, platform)
            {
                return Some(GitBinary {
                    path: candidate,
                    root: None,
                    source: GitSource::User,
                });
            }
        }
    }

    if platform == Platform::WindowsX64 {
        for candidate in standard_windows_git_candidates() {
            if candidate.is_file() {
                return Some(GitBinary {
                    path: candidate,
                    root: None,
                    source: GitSource::User,
                });
            }
        }
    }

    store.active().map(|installed| GitBinary {
        path: installed.path,
        root: Some(installed.root),
        source: GitSource::Managed,
    })
}

pub fn install_git(
    progress: &dyn Progress,
    cancel: &CancelToken,
) -> Result<GitBinary, ToolchainError> {
    install_git_to(&GitStore::user(), progress, cancel)
}

pub fn install_git_to(
    store: &GitStore,
    progress: &dyn Progress,
    cancel: &CancelToken,
) -> Result<GitBinary, ToolchainError> {
    let _lock = store_util::lock_dir(&store.root)?;
    let platform = Platform::host()?;
    let artifact = git_artifact(platform)?;
    let version = git_version()?;
    let version_root = store.root.join(&version);
    let cache = store.root.join("cache");
    fs::create_dir_all(&cache)?;
    let archive_path = cache.join(format!("{}-{}", artifact.sha256, artifact.name));
    let release = Release {
        id: format!("git-{version}-{}", platform.key()),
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
        .join(format!(".git-stage-{}-{sequence}", std::process::id()));
    fs::create_dir_all(&staging)?;
    progress.stage(InstallStage::Extract);
    progress.log("Extracting the portable Git archive");
    let install_result = (|| -> Result<PathBuf, ToolchainError> {
        extract_tgz_strip(&archive_path, &staging, "", cancel)?;
        let staged_binary = managed_git_binary(&staging, Some(platform));
        if !staged_binary.is_file() {
            return Err(ToolchainError::InvalidArchive(format!(
                "archive {} does not contain the git executable at {}",
                release.sha256,
                staged_binary.display()
            )));
        }
        set_executable(&staged_binary)?;
        let size_bytes = directory_size(&staging)?;
        store_util::write_json_pretty(
            &staging.join("git.json"),
            &GitMetadata {
                version: version.clone(),
                size_bytes,
            },
        )?;
        let backup = store
            .root
            .join(format!(".git-backup-{}-{sequence}", std::process::id()));
        let had_previous = version_root.exists();
        if had_previous {
            if backup.exists() {
                store_util::remove_dir_all_with_retry(&backup)?;
            }
            store_util::rename_with_retry(&version_root, &backup)?;
        }
        if let Err(error) = store_util::rename_with_retry(&staging, &version_root) {
            if had_previous {
                let _ = store_util::rename_with_retry(&backup, &version_root);
            }
            return Err(error.into());
        }
        if had_previous {
            let _ = store_util::remove_dir_all_with_retry(&backup);
        }
        Ok(managed_git_binary(&version_root, Some(platform)))
    })();
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    let destination = install_result?;
    progress.stage(InstallStage::Activate);
    store.set_active(&version)?;
    Ok(GitBinary {
        path: destination,
        root: Some(version_root),
        source: GitSource::Managed,
    })
}

pub fn git_version_of(path: &Path) -> Option<String> {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut command = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    git_version_of_command(command)
}

fn git_version_of_command(mut command: Command) -> Option<String> {
    let output = command.arg("--version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    parse_git_version(&stdout).or_else(|| parse_git_version(&stderr))
}

pub(crate) fn parse_git_version(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        line.split_whitespace().find_map(|token| {
            let stripped = token.strip_prefix('v').unwrap_or(token);
            let first = stripped.chars().next()?;
            if !first.is_ascii_digit() || !stripped.contains('.') {
                return None;
            }
            // Strip platform suffixes such as `.windows.1` or `.vfs.0.1` so
            // version comparisons and badges stay clean (e.g. `2.56.1`).
            let parts: Vec<&str> = stripped
                .split('.')
                .take_while(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
                .collect();
            (!parts.is_empty()).then(|| parts.join("."))
        })
    })
}

fn managed_git_binary(root: &Path, platform: Option<Platform>) -> PathBuf {
    if platform == Some(Platform::WindowsX64) || cfg!(windows) {
        root.join("cmd").join("git.exe")
    } else {
        root.join("bin").join("git")
    }
}

fn configure_managed_env(command: &mut Command, root: &Path, platform: Option<Platform>) {
    let is_windows = platform.map_or(cfg!(windows), |p| p == Platform::WindowsX64);
    if is_windows {
        let flavor = if root.join("ucrt64").is_dir() {
            "ucrt64"
        } else {
            "mingw64"
        };
        command.env(
            "GIT_EXEC_PATH",
            root.join(flavor).join("libexec").join("git-core"),
        );
        let mut paths = vec![
            root.join(flavor).join("bin"),
            root.join(flavor).join("usr").join("bin"),
        ];
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        if let Ok(joined) = std::env::join_paths(paths) {
            command.env("PATH", joined);
        }
        return;
    }

    command.env("GIT_EXEC_PATH", root.join("libexec").join("git-core"));
    command.env(
        "GIT_TEMPLATE_DIR",
        root.join("share").join("git-core").join("templates"),
    );
    let system_config = root.join("etc").join("gitconfig");
    if std::env::var_os("GIT_CONFIG_SYSTEM").is_none() && system_config.is_file() {
        command.env("GIT_CONFIG_SYSTEM", system_config);
    }
    let is_linux = platform.map_or(cfg!(target_os = "linux"), |p| {
        matches!(p, Platform::LinuxX64 | Platform::LinuxArm64)
    });
    if is_linux {
        command.env("PREFIX", root);
        let cacert = root.join("ssl").join("cacert.pem");
        if std::env::var_os("GIT_SSL_CAINFO").is_none() && cacert.is_file() {
            command.env("GIT_SSL_CAINFO", cacert);
        }
    }
}

fn is_usable_system_git(path: &Path, platform: Platform) -> bool {
    // On macOS, `/usr/bin/git` is an xcrun shim that opens an OS installer dialog
    // if Xcode Command Line Tools are not installed. Check `xcode-select -p`
    // before accepting `/usr/bin/git`.
    if platform == Platform::DarwinArm64 && path == Path::new("/usr/bin/git") {
        return Command::new("/usr/bin/xcode-select")
            .arg("-p")
            .output()
            .is_ok_and(|output| output.status.success());
    }
    true
}

fn standard_windows_git_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(dir) = std::env::var_os(env_key) {
            candidates.push(PathBuf::from(dir).join("Git").join("cmd").join("git.exe"));
        }
    }
    if let Some(dir) = std::env::var_os("LocalAppData") {
        candidates.push(
            PathBuf::from(dir)
                .join("Programs")
                .join("Git")
                .join("cmd")
                .join("git.exe"),
        );
    }
    candidates
}

fn read_metadata(root: &Path) -> Option<GitMetadata> {
    let bytes = fs::read(root.join("git.json")).ok()?;
    serde_json::from_slice(&bytes).ok()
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
        sync::atomic::{AtomicU64, Ordering as AtomicOrdering},
    };

    use super::{
        GitBinary, GitSource, GitStore, configure_managed_env, locate_git_from, managed_git_binary,
        parse_git_version,
    };
    use crate::{Platform, ToolchainError};

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let id = NEXT_ID.fetch_add(1, AtomicOrdering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("alchitry-git-test-{}-{id}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn seed_versions(temp: &TestDirectory, versions: &[&str]) -> GitStore {
        let store = GitStore::at(&temp.0);
        let platform = Platform::host().ok();
        for version in versions {
            let root = temp.0.join(version);
            let binary = managed_git_binary(&root, platform);
            fs::create_dir_all(binary.parent().unwrap()).unwrap();
            fs::write(&binary, b"git").unwrap();
        }
        store
    }

    #[test]
    fn locate_prefers_env_then_path_then_managed() {
        let temp = TestDirectory::new();
        let env_binary = temp.0.join("custom-git");
        let path_dir = temp.0.join("path");
        let path_binary = path_dir.join("git");
        let store_dir = temp.0.join("store");
        let store = GitStore::at(&store_dir);
        fs::create_dir_all(&path_dir).unwrap();
        fs::write(&env_binary, b"env").unwrap();
        fs::write(&path_binary, b"path").unwrap();

        let managed_bin = managed_git_binary(&store_dir.join("2.56.1"), Some(Platform::LinuxX64));
        fs::create_dir_all(managed_bin.parent().unwrap()).unwrap();
        fs::write(&managed_bin, b"managed").unwrap();

        let from_env = locate_git_from(
            Some(env_binary.clone()),
            Some(path_dir.clone().into_os_string()),
            Platform::LinuxX64,
            &store,
        )
        .unwrap();
        assert_eq!(from_env.source, GitSource::Env);
        assert_eq!(from_env.path, env_binary);

        let from_path = locate_git_from(
            Some(temp.0.join("missing-env-git")),
            Some(path_dir.into_os_string()),
            Platform::LinuxX64,
            &store,
        )
        .unwrap();
        assert_eq!(from_path.source, GitSource::User);
        assert_eq!(from_path.path, path_binary);

        let from_managed = locate_git_from(None, None, Platform::LinuxX64, &store).unwrap();
        assert_eq!(from_managed.source, GitSource::Managed);
        assert_eq!(from_managed.root, Some(store_dir.join("2.56.1")));
    }

    #[test]
    fn git_store_lists_switches_and_removes_versions() {
        let temp = TestDirectory::new();
        let store = seed_versions(&temp, &["2.50.0", "2.56.1"]);
        assert_eq!(store.active().unwrap().version, "2.56.1");

        store.set_active("2.50.0").unwrap();
        assert_eq!(store.active().unwrap().version, "2.50.0");

        store.remove("2.50.0").unwrap();
        assert_eq!(store.active().unwrap().version, "2.56.1");
        assert_eq!(store.installed_versions(), ["2.56.1"]);

        assert!(matches!(
            store.remove("9.9.9"),
            Err(ToolchainError::InvalidConfig(_))
        ));
    }

    #[test]
    fn parse_git_version_handles_unix_macos_and_windows_formats() {
        assert_eq!(
            parse_git_version("git version 2.56.1\n").as_deref(),
            Some("2.56.1")
        );
        assert_eq!(
            parse_git_version("git version 2.56.1.windows.1\n").as_deref(),
            Some("2.56.1")
        );
        assert_eq!(
            parse_git_version("git version 2.39.5 (Apple Git-154)\n").as_deref(),
            Some("2.39.5")
        );
        assert_eq!(parse_git_version("not a version"), None);
    }

    #[test]
    fn managed_command_sets_portable_environment_variables() {
        let temp = TestDirectory::new();
        let root = temp.0.join("2.56.1");
        fs::create_dir_all(root.join("etc")).unwrap();
        fs::write(root.join("etc").join("gitconfig"), b"[core]\n").unwrap();
        let mut cmd = std::process::Command::new(root.join("bin").join("git"));
        configure_managed_env(&mut cmd, &root, Some(Platform::LinuxX64));
        let envs: Vec<_> = cmd.get_envs().collect();
        let expected_exec_path = root.join("libexec").join("git-core");
        let expected_template_dir = root.join("share").join("git-core").join("templates");
        assert!(
            envs.iter().any(|(k, v)| {
                *k == "GIT_EXEC_PATH" && *v == Some(expected_exec_path.as_os_str())
            })
        );
        assert!(envs.iter().any(|(k, v)| {
            *k == "GIT_TEMPLATE_DIR" && *v == Some(expected_template_dir.as_os_str())
        }));
        assert!(
            envs.iter()
                .any(|(k, v)| *k == "PREFIX" && *v == Some(root.as_os_str()))
        );

        // Verify system git binary doesn't panic on command()
        let sys = GitBinary {
            path: PathBuf::from("git"),
            root: None,
            source: GitSource::User,
        };
        assert_eq!(sys.command().get_program(), "git");
    }
}
