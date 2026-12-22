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
            fs::remove_dir_all(&staging)?;
        }
        fs::create_dir_all(&staging)?;
        let result =
            self.install_staging(profiles, &spec, &staging, &cache_archive, progress, cancel);
        let (size_bytes, smoke_report) = match result {
            Ok(result) => result,
            Err(error) => {
                let _ = fs::remove_dir_all(&staging);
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
    let mut response: Box<dyn Read> = if let Some(path) = release.url.strip_prefix("file://") {
        let mut file = File::open(path)?;
        if offset > file.metadata()?.len() {
            offset = 0;
        }
        file.seek(SeekFrom::Start(offset))?;
        Box::new(file)
    } else {
        let request = ureq::get(&release.url)
            .config()
            .timeout_global(Some(std::time::Duration::from_secs(30)))
            .build();
        let request = if offset == 0 {
            request
        } else {
            request.header("Range", &format!("bytes={offset}-"))
        };
        let response = request
            .call()
            .map_err(|error| ToolchainError::Http(error.to_string()))?;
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
    fs::rename(partial, destination)?;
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
            #[cfg(windows)]
            {
                let target = entry
                    .link_name()
                    .map_err(|error| ToolchainError::InvalidArchive(error.to_string()))?
                    .ok_or_else(|| {
                        ToolchainError::InvalidArchive("symlink has no target".to_owned())
                    })?
                    .into_owned();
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
    for (link, target) in symlinks {
        let target_path = if target.is_absolute() {
            target
        } else {
            link.parent().unwrap_or(destination).join(target)
        };
        let root = destination.canonicalize()?;
        let target_path = target_path.canonicalize()?;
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
    Ok(())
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
    use std::fs;

    use flate2::{Compression, write::GzEncoder};
    use sha2::{Digest, Sha256};

    use super::{
        CancelToken, Installer, NoopProgress, archive_relative_path, extract_tgz_strip, install_id,
    };
    use crate::{InstallKind, Installed, Platform, Profile, Release, SmokeReport, Store};

    #[test]
    fn archive_paths_strip_the_suite_root_and_reject_traversal() {
        assert_eq!(
            archive_relative_path(
                std::path::Path::new("oss-cad-suite/bin/iverilog"),
                "oss-cad-suite"
            )
            .unwrap(),
            std::path::Path::new("bin/iverilog")
        );
        assert!(
            archive_relative_path(
                std::path::Path::new("oss-cad-suite/../../outside"),
                "oss-cad-suite"
            )
            .is_err()
        );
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
        let base = std::env::temp_dir().join(format!("alchitry-tar-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let archive_path = base.join("fixture.tgz");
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
        let encoder = archive.into_inner().unwrap();
        encoder.finish().unwrap();
        let output = base.join("output");
        fs::create_dir_all(&output).unwrap();
        extract_tgz_strip(
            &archive_path,
            &output,
            "oss-cad-suite",
            &CancelToken::default(),
        )
        .unwrap();
        assert_eq!(fs::read(output.join("bin/tool")).unwrap(), b"test");
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn extracts_hard_links_relative_to_destination() {
        let base = std::env::temp_dir().join(format!("alchitry-hardlink-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let archive_path = base.join("fixture.tgz");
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

        let output = base.join("output");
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
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn checksum_mismatch_is_rejected_before_extraction() {
        let root = std::env::temp_dir().join(format!("alchitry-bad-hash-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let archive = fixture_archive(&root);
        let release = Release {
            id: "fixture".to_owned(),
            date: "2026-01-01".to_owned(),
            platform: Platform::host().unwrap().key().to_owned(),
            url: format!("file://{}", archive.display()),
            sha256: "00".repeat(32),
            size: 0,
        };
        let store = Store::at(root.join("store"), InstallKind::User);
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
        assert!(matches!(
            result,
            Err(crate::ToolchainError::Checksum { .. })
        ));
        assert!(store.active().is_none());
        assert!(
            fs::read_dir(store.root().join("cache"))
                .unwrap()
                .next()
                .is_none()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn smoke_failure_keeps_the_current_active_install() {
        let root =
            std::env::temp_dir().join(format!("alchitry-failed-smoke-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let store = Store::at(root.join("store"), InstallKind::User);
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

        let archive = fixture_archive(&root);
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
        assert!(matches!(result, Err(crate::ToolchainError::Smoke(_))));
        assert_eq!(store.active().unwrap().id, old.id);
        assert_eq!(
            fs::read(store.root().join("state.json")).unwrap(),
            state_before
        );
        let id = super::install_id(&release, &[Profile::Ice40]);
        assert!(!store.staging_dir(&id).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn cancellation_before_download_leaves_store_untouched() {
        let root = std::env::temp_dir().join(format!("alchitry-cancel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let store = Store::at(root.join("store"), InstallKind::User);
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
        assert!(matches!(result, Err(crate::ToolchainError::Cancelled)));
        assert!(store.active().is_none());
        let _ = fs::remove_dir_all(root);
    }

    fn fixture_archive(root: &std::path::Path) -> std::path::PathBuf {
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
