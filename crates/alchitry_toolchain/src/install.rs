use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};

use crate::{
    Installed, Release, SmokeReport, ToolchainError,
    platform::{Platform, PlatformSpec, Profile, PythonSource, platform_spec},
    shims, smoke,
    store::Store,
    trim,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallStage {
    Download,
    Verify,
    Extract,
    Trim,
    Smoke,
    Activate,
}

pub trait Progress: Sync {
    fn stage(&self, stage: InstallStage);
    fn bytes(&self, done: u64, total: Option<u64>);
    fn log(&self, line: &str);
}

#[derive(Default)]
pub struct NoopProgress;

impl Progress for NoopProgress {
    fn stage(&self, _: InstallStage) {}
    fn bytes(&self, _: u64, _: Option<u64>) {}
    fn log(&self, _: &str) {}
}

#[derive(Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub(crate) fn check(&self) -> Result<(), ToolchainError> {
        if self.is_cancelled() {
            Err(ToolchainError::Cancelled)
        } else {
            Ok(())
        }
    }
}

pub struct Installer<'a> {
    pub store: &'a Store,
    pub activate: bool,
    pub force: bool,
}

impl Installer<'_> {
    pub fn install(
        &self,
        release: &Release,
        profiles: &[Profile],
        progress: &dyn Progress,
        cancel: &CancelToken,
    ) -> Result<Installed, ToolchainError> {
        cancel.check()?;
        if profiles.is_empty() {
            return Err(ToolchainError::InvalidConfig(
                "at least one toolchain profile must be selected".to_owned(),
            ));
        }
        let platform = Platform::parse(&release.platform).ok_or_else(|| {
            ToolchainError::Unsupported(format!(
                "unsupported release platform `{}`",
                release.platform
            ))
        })?;
        let spec = platform_spec(platform)?;
        let id = install_id(release, profiles);
        if !self.force
            && let Some(existing) = self
                .store
                .list()
                .into_iter()
                .find(|install| install.id == id)
        {
            if self.activate {
                self.store.set_active(&id)?;
            }
            return Ok(existing);
        }
        let _lock = self.store.lock()?;
        if !self.force
            && let Some(existing) = self
                .store
                .list()
                .into_iter()
                .find(|install| install.id == id)
        {
            if self.activate {
                self.store.set_active(&id)?;
            }
            return Ok(existing);
        }

        fs::create_dir_all(self.store.root().join("cache"))?;
        let cache_archive = self
            .store
            .root()
            .join("cache")
            .join(format!("{}.tgz", release.sha256));
        progress.stage(InstallStage::Download);
        if !cached_archive_valid(&cache_archive, &release.sha256)? {
            download(release, &cache_archive, progress, cancel)?;
        }
        progress.stage(InstallStage::Verify);
        let actual = hash_file(&cache_archive)?;
        if !actual.eq_ignore_ascii_case(&release.sha256) {
            let _ = fs::remove_file(&cache_archive);
            return Err(ToolchainError::Checksum {
                expected: release.sha256.clone(),
                actual,
            });
        }

        let staging = self.store.staging_dir(&id);
        if staging.exists() {
            crate::store_util::remove_dir_all_with_retry(&staging)?;
        }
        fs::create_dir_all(&staging)?;
        let result =
            self.install_staging(profiles, &spec, &staging, &cache_archive, progress, cancel);
        let (size_bytes, smoke_report) = match result {
            Ok(result) => result,
            Err(error) => {
                let _ = crate::store_util::remove_dir_all_with_retry(&staging);
                return Err(error);
            }
        };

        let final_root = self.store.install_dir(&id);
        let installed = Installed {
            id: id.clone(),
            root: final_root.clone(),
            kind: self.store.kind(),
            release: release.clone(),
            profiles: profiles.to_vec(),
            size_bytes,
            smoke: smoke_report,
            installed_at: timestamp(),
        };
        self.store.write_install(&Installed {
            root: staging.clone(),
            ..installed.clone()
        })?;
        fs::create_dir_all(final_root.parent().unwrap_or(self.store.root()))?;
        let backup = self
            .store
            .staging_dir(&format!("{id}.previous-{}", std::process::id()));
        let had_previous = final_root.exists();
        if had_previous {
            if backup.exists() {
                crate::store_util::remove_dir_all_with_retry(&backup)?;
            }
            crate::store_util::rename_with_retry(&final_root, &backup)?;
        }
        if let Err(error) = crate::store_util::rename_with_retry(&staging, &final_root) {
            if had_previous {
                let _ = crate::store_util::rename_with_retry(&backup, &final_root);
            }
            let _ = fs::remove_dir_all(&staging);
            return Err(error.into());
        }
        if had_previous {
            let _ = crate::store_util::remove_dir_all_with_retry(&backup);
        }
        if self.activate {
            progress.stage(InstallStage::Activate);
            self.store.set_active(&id)?;
        }
        Ok(installed)
    }

    fn install_staging(
        &self,
        profiles: &[Profile],
        spec: &PlatformSpec,
        staging: &Path,
        archive: &Path,
        progress: &dyn Progress,
        cancel: &CancelToken,
    ) -> Result<(u64, SmokeReport), ToolchainError> {
        cancel.check()?;
        progress.stage(InstallStage::Extract);
        progress.log("Extracting the official OSS CAD Suite archive");
        extract_tgz_strip(archive, staging, "oss-cad-suite", cancel)?;

        progress.stage(InstallStage::Trim);
        trim::trim_tree(staging, profiles, spec)?;
        if let PythonSource::Standalone { runtime, wheels } = &spec.python {
            crate::overlay::install_python(staging, runtime, wheels, progress, cancel)?;
        }
        shims::install(staging, spec)?;

        progress.stage(InstallStage::Smoke);
        let smoke_report = smoke::run(staging, profiles, spec)?;
        if !smoke_report.passed() {
            return Err(ToolchainError::Smoke(smoke_report.failure_summary()));
        }
        cancel.check()?;

        let size_bytes = directory_size(staging)?;
        trim::check_size(staging, profiles, spec, size_bytes)?;
        Ok((size_bytes, smoke_report))
    }
}

fn install_id(release: &Release, profiles: &[Profile]) -> String {
    let mut profile_names: Vec<_> = profiles.iter().map(|profile| profile.key()).collect();
    profile_names.sort_unstable();
    let hash = Sha256::digest(profile_names.join(",").as_bytes());
    let profile_hash = hash
        .iter()
        .take(4)
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("oss-{}-{profile_hash}", release.date.replace('-', ""))
}

pub(crate) fn cached_archive_valid(path: &Path, expected: &str) -> Result<bool, ToolchainError> {
    if !path.is_file() {
        return Ok(false);
    }
    let actual = hash_file(path)?;
    if actual.eq_ignore_ascii_case(expected) {
        Ok(true)
    } else {
        fs::remove_file(path)?;
        Ok(false)
    }
}

pub(crate) fn download(
    release: &Release,
    destination: &Path,
    progress: &dyn Progress,
    cancel: &CancelToken,
) -> Result<(), ToolchainError> {
    let partial = destination.with_extension("partial");
    let mut offset = fs::metadata(&partial).map_or(0, |metadata| metadata.len());
    if offset > 0 && release.size > 0 {
        if offset == release.size {
            if let Ok(actual) = hash_file(&partial)
                && actual.eq_ignore_ascii_case(&release.sha256)
            {
                progress.bytes(offset, Some(release.size));
                crate::store_util::rename_with_retry(&partial, destination)?;
                return Ok(());
            }
            offset = 0;
        } else if offset > release.size {
            offset = 0;
        }
    }
    let mut response: Box<dyn Read> = if let Some(path) = release.url.strip_prefix("file://") {
        let mut file = File::open(path)?;
        if offset > file.metadata()?.len() {
            offset = 0;
        }
        file.seek(SeekFrom::Start(offset))?;
        Box::new(file)
    } else {
        let make_request = |range_offset: u64| {
            let request = ureq::get(&release.url)
                .config()
                .timeout_connect(Some(std::time::Duration::from_secs(30)))
                .timeout_recv_response(Some(std::time::Duration::from_secs(30)))
                .build();
            if range_offset == 0 {
                request
            } else {
                request.header("Range", &format!("bytes={range_offset}-"))
            }
        };
        let response = match make_request(offset).call() {
            Ok(response) => response,
            Err(ureq::Error::StatusCode(416)) if offset > 0 => {
                offset = 0;
                make_request(0)
                    .call()
                    .map_err(|error| ToolchainError::Http(error.to_string()))?
            }
            Err(error) => return Err(ToolchainError::Http(error.to_string())),
        };
        if offset > 0 && response.status() != 206 {
            offset = 0;
        }
        Box::new(response.into_body().into_reader())
    };
    let mut output = OpenOptions::new()
        .create(true)
        .truncate(offset == 0)
        .append(offset > 0)
        .write(true)
        .open(&partial)?;
    let mut hasher = Sha256::new();
    if offset > 0 {
        let mut prefix = File::open(&partial)?;
        let mut prefix_buffer = [0; 128 * 1024];
        loop {
            let count = prefix.read(&mut prefix_buffer)?;
            if count == 0 {
                break;
            }
            hasher.update(&prefix_buffer[..count]);
        }
    }
    let mut total_read = offset;
    progress.bytes(total_read, (release.size != 0).then_some(release.size));
    let mut buffer = [0; 128 * 1024];
    loop {
        cancel.check()?;
        let count = response.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        output.write_all(&buffer[..count])?;
        hasher.update(&buffer[..count]);
        total_read += count as u64;
        progress.bytes(total_read, (release.size != 0).then_some(release.size));
    }
    output.sync_all()?;
    drop(output);
    let digest = hasher.finalize();
    let actual = crate::digest_hex(&digest[..]);
    if !actual.eq_ignore_ascii_case(&release.sha256) {
        let _ = fs::remove_file(&partial);
        return Err(ToolchainError::Checksum {
            expected: release.sha256.clone(),
            actual,
        });
    }
    crate::store_util::rename_with_retry(&partial, destination)?;
    Ok(())
}

pub(crate) fn hash_file(path: &Path) -> Result<String, ToolchainError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0; 128 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    let digest = hasher.finalize();
    Ok(crate::digest_hex(&digest[..]))
}

pub(crate) fn extract_tgz_strip(
    archive_path: &Path,
    destination: &Path,
    strip_root: &str,
    cancel: &CancelToken,
) -> Result<(), ToolchainError> {
    let archive_file = File::open(archive_path)?;
    let mut archive = tar::Archive::new(GzDecoder::new(archive_file));
    let mut hard_links = Vec::new();
    #[cfg(windows)]
    let mut symlinks = Vec::new();
    let entries = archive
        .entries()
        .map_err(|error| ToolchainError::InvalidArchive(error.to_string()))?;
    for entry in entries {
        cancel.check()?;
        let mut entry = entry.map_err(|error| ToolchainError::InvalidArchive(error.to_string()))?;
        let original = entry
            .path()
            .map_err(|error| ToolchainError::InvalidArchive(error.to_string()))?
            .into_owned();
        let path = archive_relative_path(&original, strip_root)?;
        if path.as_os_str().is_empty() {
            continue;
        }
        let output = destination.join(&path);
        if !output.starts_with(destination) {
            return Err(ToolchainError::InvalidArchive(format!(
                "archive entry escapes its install root: {}",
                original.display()
            )));
        }
        ensure_no_symlink_ancestors(destination, &path)?;
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)?;
        }
        if entry.header().entry_type().is_hard_link() {
            let target = entry
                .link_name()
                .map_err(|error| ToolchainError::InvalidArchive(error.to_string()))?
                .ok_or_else(|| {
                    ToolchainError::InvalidArchive("hard link has no target".to_owned())
                })?
                .into_owned();
            let relative_target = archive_relative_path(&target, strip_root)?;
            let target_path = destination.join(&relative_target);
            if !target_path.starts_with(destination) {
                return Err(ToolchainError::InvalidArchive(format!(
                    "hard link target escapes its install root: {}",
                    target.display()
                )));
            }
            hard_links.push((output, target_path));
            continue;
        }
        if entry.header().entry_type().is_symlink() {
            let target = entry
                .link_name()
                .map_err(|error| ToolchainError::InvalidArchive(error.to_string()))?
                .ok_or_else(|| ToolchainError::InvalidArchive("symlink has no target".to_owned()))?
                .into_owned();
            validate_symlink_target(&path, &target)?;
            #[cfg(windows)]
            {
                symlinks.push((output, target));
                continue;
            }
        }
        entry
            .unpack(&output)
            .map_err(|error| ToolchainError::InvalidArchive(error.to_string()))?;
    }
    for (link, target) in hard_links {
        if !target.is_file() {
            return Err(ToolchainError::InvalidArchive(format!(
                "hard link target is missing: {}",
                target.display()
            )));
        }
        if link.exists() {
            fs::remove_file(&link)?;
        }
        if fs::hard_link(&target, &link).is_err() {
            fs::copy(&target, &link)?;
        }
    }
    #[cfg(windows)]
    {
        let root = destination.canonicalize()?;
        let symlink_map: std::collections::HashMap<PathBuf, PathBuf> = symlinks
            .iter()
            .map(|(link, target)| (link.clone(), target.clone()))
            .collect();
        for (link, target) in symlinks {
            let mut current_link = link.clone();
            let mut current_target = target;
            let mut visited = std::collections::HashSet::new();
            visited.insert(current_link.clone());
            let resolved = loop {
                let candidate = if current_target.is_absolute() {
                    current_target
                } else {
                    normalize_lexical(
                        &current_link
                            .parent()
                            .unwrap_or(destination)
                            .join(current_target),
                    )
                };
                if let Some(next_target) = symlink_map.get(&candidate) {
                    if !visited.insert(candidate.clone()) {
                        return Err(ToolchainError::InvalidArchive(
                            "symlink cycle detected in archive".to_owned(),
                        ));
                    }
                    current_link = candidate;
                    current_target = next_target.clone();
                } else {
                    break candidate;
                }
            };
            let Ok(target_path) = resolved.canonicalize() else {
                continue;
            };
            if !target_path.starts_with(&root) {
                return Err(ToolchainError::InvalidArchive(
                    "symlink target escapes the install root".to_owned(),
                ));
            }
            if target_path.is_file() {
                fs::copy(target_path, link)?;
            } else {
                return Err(ToolchainError::InvalidArchive(
                    "directory symlinks are not supported on Windows".to_owned(),
                ));
            }
        }
    }
    Ok(())
}

fn ensure_no_symlink_ancestors(destination: &Path, relative: &Path) -> Result<(), ToolchainError> {
    let mut current = destination.to_path_buf();
    for component in relative.parent().into_iter().flat_map(Path::components) {
        current.push(component.as_os_str());
        if let Ok(meta) = fs::symlink_metadata(&current)
            && meta.file_type().is_symlink()
        {
            return Err(ToolchainError::InvalidArchive(format!(
                "archive entry traverses symlinked directory: {}",
                relative.display()
            )));
        }
    }
    Ok(())
}

fn validate_symlink_target(link_relative: &Path, target: &Path) -> Result<(), ToolchainError> {
    if target.is_absolute() {
        return Err(ToolchainError::InvalidArchive(format!(
            "symlink target escapes its install root: {}",
            target.display()
        )));
    }
    let mut depth: isize = 0;
    if let Some(parent) = link_relative.parent() {
        for component in parent.components() {
            if matches!(component, std::path::Component::Normal(_)) {
                depth += 1;
            }
        }
    }
    for component in target.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::Normal(_) => depth += 1,
            std::path::Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return Err(ToolchainError::InvalidArchive(format!(
                        "symlink target escapes its install root: {}",
                        target.display()
                    )));
                }
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                return Err(ToolchainError::InvalidArchive(format!(
                    "symlink target escapes its install root: {}",
                    target.display()
                )));
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn archive_relative_path(path: &Path, strip_root: &str) -> Result<PathBuf, ToolchainError> {
    let mut components = path.components();
    let mut output = PathBuf::new();
    let mut saw_root = false;
    for component in components.by_ref() {
        match component {
            Component::Normal(part) if !saw_root => {
                saw_root = true;
                if part == strip_root {
                    continue;
                }
                output.push(part);
            }
            Component::Normal(part) => output.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ToolchainError::InvalidArchive(format!(
                    "unsafe archive path `{}`",
                    path.display()
                )));
            }
        }
    }
    Ok(output)
}

pub(crate) fn directory_size(path: &Path) -> Result<u64, ToolchainError> {
    let mut size = 0u64;
    for entry in fs::read_dir(path)? {
        let path = entry?.path();
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_dir() {
            size = size.saturating_add(directory_size(&path)?);
        } else if metadata.is_file() {
            size = size.saturating_add(metadata.len());
        }
    }
    Ok(size)
}

pub(crate) fn timestamp() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs().to_string())
        .unwrap_or_else(|_| "0".to_owned())
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::{
            Mutex,
            atomic::{AtomicU64, Ordering},
        },
    };

    use flate2::{Compression, write::GzEncoder};
    use sha2::{Digest, Sha256};

    use super::{
        CancelToken, InstallStage, Installer, NoopProgress, Progress, archive_relative_path,
        cached_archive_valid, directory_size, download, extract_tgz_strip, install_id,
    };
    use crate::{
        InstallKind, Installed, Platform, Profile, Release, SmokeReport, Store, ToolchainError,
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-install-{label}-{}-{id}",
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

    #[derive(Default)]
    struct RecordingProgress {
        bytes: Mutex<Vec<(u64, Option<u64>)>>,
    }

    impl Progress for RecordingProgress {
        fn stage(&self, _: InstallStage) {}
        fn bytes(&self, done: u64, total: Option<u64>) {
            self.bytes.lock().unwrap().push((done, total));
        }
        fn log(&self, _: &str) {}
    }

    #[test]
    fn archive_paths_strip_the_suite_root_and_reject_traversal() {
        assert_eq!(
            archive_relative_path(Path::new("oss-cad-suite/bin/iverilog"), "oss-cad-suite")
                .unwrap(),
            Path::new("bin/iverilog")
        );
        assert!(
            archive_relative_path(Path::new("oss-cad-suite/../../outside"), "oss-cad-suite")
                .is_err()
        );
        assert!(archive_relative_path(Path::new("/etc/passwd"), "oss-cad-suite").is_err());
    }

    #[test]
    fn install_id_reflects_release_date_and_profiles() {
        let release = Release {
            id: "fixture".to_owned(),
            date: "2026-12-08".to_owned(),
            platform: Platform::LinuxX64.key().to_owned(),
            url: String::new(),
            sha256: String::new(),
            size: 0,
        };
        let ice40_id = install_id(&release, &[Profile::Ice40]);
        let artix7_id = install_id(&release, &[Profile::Ice40, Profile::Artix7]);
        assert_ne!(ice40_id, artix7_id);
        assert!(artix7_id.starts_with("oss-20261208-"));
    }

    #[test]
    fn extracts_small_fixture_tarball() {
        let temp = TempDir::new("tar");
        let archive_path = temp.path().join("fixture.tgz");
        let file = fs::File::create(&archive_path).unwrap();
        let encoder = GzEncoder::new(file, Compression::fast());
        let mut archive = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(4);
        header.set_mode(0o644);
        header.set_cksum();
        archive
            .append_data(&mut header, "oss-cad-suite/bin/tool", &b"test"[..])
            .unwrap();
        archive.into_inner().unwrap().finish().unwrap();

        let output = temp.path().join("output");
        fs::create_dir_all(&output).unwrap();
        extract_tgz_strip(
            &archive_path,
            &output,
            "oss-cad-suite",
            &CancelToken::default(),
        )
        .unwrap();
        assert_eq!(fs::read(output.join("bin/tool")).unwrap(), b"test");
    }

    #[test]
    fn extracts_hard_links_relative_to_destination() {
        let temp = TempDir::new("hardlink");
        let archive_path = temp.path().join("fixture.tgz");
        let file = fs::File::create(&archive_path).unwrap();
        let encoder = GzEncoder::new(file, Compression::fast());
        let mut archive = tar::Builder::new(encoder);

        let mut file_header = tar::Header::new_gnu();
        file_header.set_size(7);
        file_header.set_mode(0o644);
        file_header.set_cksum();
        archive
            .append_data(&mut file_header, "./a/tileconn.json", &b"payload"[..])
            .unwrap();

        let mut link_header = tar::Header::new_gnu();
        link_header.set_entry_type(tar::EntryType::Link);
        link_header.set_size(0);
        link_header.set_mode(0o644);
        link_header.set_cksum();
        archive
            .append_link(&mut link_header, "./b/tileconn.json", "./a/tileconn.json")
            .unwrap();

        archive.into_inner().unwrap().finish().unwrap();

        let output = temp.path().join("output");
        fs::create_dir_all(&output).unwrap();
        extract_tgz_strip(&archive_path, &output, "", &CancelToken::default()).unwrap();
        assert_eq!(
            fs::read(output.join("a/tileconn.json")).unwrap(),
            b"payload"
        );
        assert_eq!(
            fs::read(output.join("b/tileconn.json")).unwrap(),
            b"payload"
        );
    }

    #[test]
    fn extract_tgz_strip_rejects_missing_and_escaping_hard_links_absolute_entries_and_cancellation()
    {
        let temp = TempDir::new("tar-errors");

        // 1. Missing hard-link target
        let missing_hl = temp.path().join("missing-hl.tgz");
        {
            let file = fs::File::create(&missing_hl).unwrap();
            let mut archive = tar::Builder::new(GzEncoder::new(file, Compression::fast()));
            let mut link_header = tar::Header::new_gnu();
            link_header.set_entry_type(tar::EntryType::Link);
            link_header.set_size(0);
            link_header.set_mode(0o644);
            link_header.set_cksum();
            archive
                .append_link(&mut link_header, "b/link", "a/does-not-exist")
                .unwrap();
            archive.into_inner().unwrap().finish().unwrap();
        }
        let out_missing = temp.path().join("out-missing");
        fs::create_dir_all(&out_missing).unwrap();
        assert!(matches!(
            extract_tgz_strip(&missing_hl, &out_missing, "", &CancelToken::default()),
            Err(ToolchainError::InvalidArchive(_))
        ));

        // 2. Escaping hard-link target
        let escaping_hl = temp.path().join("escaping-hl.tgz");
        {
            let file = fs::File::create(&escaping_hl).unwrap();
            let mut archive = tar::Builder::new(GzEncoder::new(file, Compression::fast()));
            let mut header = tar::Header::new_old();
            header.set_entry_type(tar::EntryType::Link);
            header.set_size(0);
            header.set_mode(0o644);
            header.as_old_mut().name[..6].copy_from_slice(b"b/link");
            header.as_old_mut().linkname[..10].copy_from_slice(b"../../evil");
            header.set_cksum();
            archive.append(&header, &[][..]).unwrap();
            archive.into_inner().unwrap().finish().unwrap();
        }
        let out_escape = temp.path().join("out-escape");
        fs::create_dir_all(&out_escape).unwrap();
        assert!(matches!(
            extract_tgz_strip(&escaping_hl, &out_escape, "", &CancelToken::default()),
            Err(ToolchainError::InvalidArchive(_))
        ));

        // 3. Absolute entry path
        let abs_tar = temp.path().join("abs.tgz");
        {
            let file = fs::File::create(&abs_tar).unwrap();
            let mut archive = tar::Builder::new(GzEncoder::new(file, Compression::fast()));
            let mut header = tar::Header::new_old();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(1);
            header.set_mode(0o644);
            header.as_old_mut().name[..9].copy_from_slice(b"/abs/file");
            header.set_cksum();
            archive.append(&header, &b"x"[..]).unwrap();
            archive.into_inner().unwrap().finish().unwrap();
        }
        let out_abs = temp.path().join("out-abs");
        fs::create_dir_all(&out_abs).unwrap();
        assert!(matches!(
            extract_tgz_strip(&abs_tar, &out_abs, "", &CancelToken::default()),
            Err(ToolchainError::InvalidArchive(_))
        ));

        // 4. Cancelled during extraction
        let normal = fixture_archive(temp.path());
        let out_cancel = temp.path().join("out-cancel");
        fs::create_dir_all(&out_cancel).unwrap();
        let cancel = CancelToken::default();
        cancel.cancel();
        assert!(matches!(
            extract_tgz_strip(&normal, &out_cancel, "oss-cad-suite", &cancel),
            Err(ToolchainError::Cancelled)
        ));
    }

    #[test]
    fn installer_rejects_empty_profiles_and_unsupported_platform() {
        let temp = TempDir::new("validate");
        let store = Store::at(temp.path().join("store"), InstallKind::User);
        let installer = Installer {
            store: &store,
            activate: true,
            force: false,
        };
        let release = Release {
            id: "fixture".to_owned(),
            date: "2026-01-01".to_owned(),
            platform: Platform::host().unwrap().key().to_owned(),
            url: String::new(),
            sha256: String::new(),
            size: 0,
        };
        assert!(matches!(
            installer.install(&release, &[], &NoopProgress, &CancelToken::default()),
            Err(ToolchainError::InvalidConfig(_))
        ));

        let bad_platform = Release {
            platform: "plan9-mips".to_owned(),
            ..release
        };
        assert!(matches!(
            installer.install(
                &bad_platform,
                &[Profile::Sim],
                &NoopProgress,
                &CancelToken::default()
            ),
            Err(ToolchainError::Unsupported(_))
        ));
    }

    #[test]
    fn installer_short_circuits_when_already_installed_and_not_forced() {
        let temp = TempDir::new("short-circuit");
        let store = Store::at(temp.path().join("store"), InstallKind::User);
        let release = Release {
            id: "fixture".to_owned(),
            date: "2026-05-01".to_owned(),
            platform: Platform::host().unwrap().key().to_owned(),
            url: "file:///does/not/exist.tgz".to_owned(),
            sha256: "00".repeat(32),
            size: 0,
        };
        let profiles = [Profile::Sim];
        let id = install_id(&release, &profiles);
        let install_root = store.install_dir(&id);
        fs::create_dir_all(&install_root).unwrap();
        store
            .write_install(&Installed {
                id: id.clone(),
                root: install_root,
                kind: InstallKind::User,
                release: release.clone(),
                profiles: profiles.to_vec(),
                size_bytes: 99,
                smoke: SmokeReport::default(),
                installed_at: "1".to_owned(),
            })
            .unwrap();

        let existing = Installer {
            store: &store,
            activate: true,
            force: false,
        }
        .install(&release, &profiles, &NoopProgress, &CancelToken::default())
        .unwrap();
        assert_eq!(existing.id, id);
        assert_eq!(existing.size_bytes, 99);
        assert_eq!(store.active().unwrap().id, id);
    }

    #[test]
    fn cached_archive_valid_removes_corrupt_cache_and_accepts_valid_hash() {
        let temp = TempDir::new("cache-valid");
        let path = temp.path().join("archive.tgz");
        assert!(!cached_archive_valid(&path, &"00".repeat(32)).unwrap());

        fs::write(&path, b"corrupt bytes").unwrap();
        assert!(!cached_archive_valid(&path, &"00".repeat(32)).unwrap());
        assert!(!path.exists(), "corrupt cached file should be deleted");

        fs::write(&path, b"good bytes").unwrap();
        let hash = crate::digest_hex(&Sha256::digest(b"good bytes")[..]);
        assert!(cached_archive_valid(&path, &hash).unwrap());
        assert!(path.is_file());
    }

    #[test]
    fn download_file_url_supports_resume_progress_and_cancellation() {
        let temp = TempDir::new("download");
        let source = temp.path().join("source.tgz");
        let payload = b"0123456789abcdef-rest-of-payload";
        fs::write(&source, payload).unwrap();
        let sha = crate::digest_hex(&Sha256::digest(payload)[..]);
        let release = Release {
            id: "fixture".to_owned(),
            date: "2026-01-01".to_owned(),
            platform: Platform::LinuxX64.key().to_owned(),
            url: format!("file://{}", source.display()),
            sha256: sha,
            size: payload.len() as u64,
        };

        // Pre-populate a partial file to exercise resume.
        let dest = temp.path().join("dest.tgz");
        let partial = dest.with_extension("partial");
        fs::write(&partial, &payload[..10]).unwrap();
        let progress = RecordingProgress::default();
        download(&release, &dest, &progress, &CancelToken::default()).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), payload);
        assert!(!partial.exists());
        let recorded = progress.bytes.lock().unwrap();
        assert_eq!(
            recorded.first().copied(),
            Some((10, Some(payload.len() as u64)))
        );
        assert_eq!(
            recorded.last().copied(),
            Some((payload.len() as u64, Some(payload.len() as u64)))
        );

        // Pre-cancelled token aborts before writing destination.
        let dest2 = temp.path().join("dest2.tgz");
        let cancel = CancelToken::default();
        cancel.cancel();
        assert!(matches!(
            download(&release, &dest2, &NoopProgress, &cancel),
            Err(ToolchainError::Cancelled)
        ));
        assert!(!dest2.exists());
    }

    #[test]
    fn directory_size_sums_nested_files_only() {
        let temp = TempDir::new("dirsize");
        fs::create_dir_all(temp.path().join("a/b")).unwrap();
        fs::write(temp.path().join("one.bin"), [0u8; 10]).unwrap();
        fs::write(temp.path().join("a/two.bin"), [0u8; 25]).unwrap();
        fs::write(temp.path().join("a/b/three.bin"), [0u8; 7]).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(temp.path().join("one.bin"), temp.path().join("link.bin"))
            .unwrap();

        assert_eq!(directory_size(temp.path()).unwrap(), 42);
    }

    #[test]
    fn checksum_mismatch_is_rejected_before_extraction() {
        let temp = TempDir::new("bad-hash");
        let archive = fixture_archive(temp.path());
        let release = Release {
            id: "fixture".to_owned(),
            date: "2026-01-01".to_owned(),
            platform: Platform::host().unwrap().key().to_owned(),
            url: format!("file://{}", archive.display()),
            sha256: "00".repeat(32),
            size: 0,
        };
        let store = Store::at(temp.path().join("store"), InstallKind::User);
        let result = Installer {
            store: &store,
            activate: true,
            force: false,
        }
        .install(
            &release,
            &[Profile::Ice40],
            &NoopProgress,
            &CancelToken::default(),
        );
        assert!(matches!(result, Err(ToolchainError::Checksum { .. })));
        assert!(store.active().is_none());
        assert!(
            fs::read_dir(store.root().join("cache"))
                .unwrap()
                .next()
                .is_none()
        );
    }

    #[test]
    fn smoke_failure_keeps_the_current_active_install() {
        let temp = TempDir::new("failed-smoke");
        let store = Store::at(temp.path().join("store"), InstallKind::User);
        let old_root = store.install_dir("old-install");
        fs::create_dir_all(&old_root).unwrap();
        let old = Installed {
            id: "old-install".to_owned(),
            root: old_root,
            kind: InstallKind::User,
            release: Release {
                id: "old".to_owned(),
                date: "2025-01-01".to_owned(),
                platform: Platform::host().unwrap().key().to_owned(),
                url: String::new(),
                sha256: String::new(),
                size: 0,
            },
            profiles: vec![Profile::Ice40],
            size_bytes: 0,
            smoke: SmokeReport::default(),
            installed_at: "0".to_owned(),
        };
        store.write_install(&old).unwrap();
        store.set_active(&old.id).unwrap();
        let state_before = fs::read(store.root().join("state.json")).unwrap();

        let archive = fixture_archive(temp.path());
        let bytes = fs::read(&archive).unwrap();
        let release = Release {
            id: "fixture".to_owned(),
            date: "2026-01-02".to_owned(),
            platform: Platform::host().unwrap().key().to_owned(),
            url: format!("file://{}", archive.display()),
            sha256: crate::digest_hex(&Sha256::digest(bytes)[..]),
            size: 0,
        };
        let result = Installer {
            store: &store,
            activate: true,
            force: false,
        }
        .install(
            &release,
            &[Profile::Ice40],
            &NoopProgress,
            &CancelToken::default(),
        );
        assert!(matches!(result, Err(ToolchainError::Smoke(_))));
        assert_eq!(store.active().unwrap().id, old.id);
        assert_eq!(
            fs::read(store.root().join("state.json")).unwrap(),
            state_before
        );
        let id = install_id(&release, &[Profile::Ice40]);
        assert!(!store.staging_dir(&id).exists());
    }

    #[test]
    fn cancellation_before_download_leaves_store_untouched() {
        let temp = TempDir::new("cancel");
        let store = Store::at(temp.path().join("store"), InstallKind::User);
        let release = Release {
            id: "fixture".to_owned(),
            date: "2026-01-03".to_owned(),
            platform: Platform::host().unwrap().key().to_owned(),
            url: String::new(),
            sha256: String::new(),
            size: 0,
        };
        let cancel = CancelToken::default();
        cancel.cancel();
        let result = Installer {
            store: &store,
            activate: true,
            force: false,
        }
        .install(&release, &[Profile::Sim], &NoopProgress, &cancel);
        assert!(matches!(result, Err(ToolchainError::Cancelled)));
        assert!(store.active().is_none());
    }

    fn fixture_archive(root: &Path) -> PathBuf {
        let archive_path = root.join("fixture.tgz");
        let file = fs::File::create(&archive_path).unwrap();
        let encoder = GzEncoder::new(file, Compression::fast());
        let mut archive = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(6);
        header.set_mode(0o644);
        header.set_cksum();
        archive
            .append_data(&mut header, "oss-cad-suite/unused", &b"unused"[..])
            .unwrap();
        archive.into_inner().unwrap().finish().unwrap();
        archive_path
    }
}
