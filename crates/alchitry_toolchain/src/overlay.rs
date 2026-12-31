use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Component, Path},
};

use globset::{GlobBuilder, GlobSetBuilder};
use sha2::{Digest, Sha256};
use zip::ZipArchive;

use crate::{
    Artifact, ToolchainError,
    install::{CancelToken, InstallStage, Progress, extract_tgz_strip},
};

pub(crate) fn trim_openxc7(root: &Path, keep_globs: &[String]) -> Result<(), ToolchainError> {
    let mut builder = GlobSetBuilder::new();
    for pattern in keep_globs {
        builder.add(
            GlobBuilder::new(pattern)
                .literal_separator(true)
                .build()
                .map_err(|error| {
                    ToolchainError::InvalidConfig(format!(
                        "invalid openXC7 keep glob `{pattern}`: {error}"
                    ))
                })?,
        );
    }
    let globs = builder
        .build()
        .map_err(|error| ToolchainError::InvalidConfig(error.to_string()))?;
    let mut paths = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                pending.push(path.clone());
            }
            paths.push(path);
        }
    }
    for path in paths.iter().rev() {
        let relative = path
            .strip_prefix(root)
            .map_err(|error| ToolchainError::InvalidConfig(error.to_string()))?;
        let relative = relative.to_string_lossy().replace('\\', "/");
        if !globs.is_match(&relative) {
            let metadata = fs::symlink_metadata(path)?;
            if metadata.is_dir() {
                if fs::read_dir(path)?.next().is_none() {
                    fs::remove_dir(path)?;
                }
            } else {
                fs::remove_file(path)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn install_python(
    root: &Path,
    runtime: &Artifact,
    wheels: &[Artifact],
    progress: &dyn Progress,
    cancel: &CancelToken,
) -> Result<(), ToolchainError> {
    let cache = root.join(".overlay-cache");
    fs::create_dir_all(&cache)?;
    let runtime_path = fetch_artifact(runtime, &cache, progress, cancel)?;
    progress.stage(InstallStage::Extract);
    let python_root = root.join("python");
    fs::create_dir_all(&python_root)?;
    extract_tgz_strip(&runtime_path, &python_root, "python", cancel)?;
    let site_packages = python_root.join("Lib").join("site-packages");
    fs::create_dir_all(&site_packages)?;
    for wheel in wheels {
        cancel.check()?;
        let archive = fetch_artifact(wheel, &cache, progress, cancel)?;
        unpack_wheel(&archive, &site_packages)?;
    }
    crate::store_util::remove_dir_all_with_retry(&cache)?;
    Ok(())
}

pub(crate) fn fetch_artifact(
    artifact: &Artifact,
    cache: &Path,
    progress: &dyn Progress,
    cancel: &CancelToken,
) -> Result<std::path::PathBuf, ToolchainError> {
    let name = Path::new(&artifact.name)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("artifact");
    let path = cache.join(name);
    if path.is_file() && hash_file(&path)?.eq_ignore_ascii_case(&artifact.sha256) {
        return Ok(path);
    }
    if path.exists() {
        fs::remove_file(&path)?;
    }
    let partial = path.with_extension("partial");
    let mut input: Box<dyn Read> = if let Some(local) = artifact.url.strip_prefix("file://") {
        Box::new(File::open(local)?)
    } else {
        Box::new(
            ureq::get(&artifact.url)
                .call()
                .map_err(|error| ToolchainError::Http(error.to_string()))?
                .into_body()
                .into_reader(),
        )
    };
    let mut output = File::create(&partial)?;
    let mut hash = Sha256::new();
    let mut read = 0u64;
    let mut buffer = [0; 64 * 1024];
    loop {
        cancel.check()?;
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        output.write_all(&buffer[..count])?;
        hash.update(&buffer[..count]);
        read += count as u64;
        progress.bytes(read, artifact.size);
    }
    output.sync_all()?;
    drop(output);
    let digest = hash.finalize();
    let actual = crate::digest_hex(&digest[..]);
    if !actual.eq_ignore_ascii_case(&artifact.sha256) {
        let _ = fs::remove_file(partial);
        return Err(ToolchainError::Checksum {
            expected: artifact.sha256.clone(),
            actual,
        });
    }
    crate::store_util::rename_with_retry(&partial, &path)?;
    Ok(path)
}

fn hash_file(path: &Path) -> Result<String, ToolchainError> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    let digest = hash.finalize();
    Ok(crate::digest_hex(&digest[..]))
}

fn unpack_wheel(archive: &Path, destination: &Path) -> Result<(), ToolchainError> {
    let file = File::open(archive)?;
    let mut zip =
        ZipArchive::new(file).map_err(|error| ToolchainError::InvalidArchive(error.to_string()))?;
    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|error| ToolchainError::InvalidArchive(error.to_string()))?;
        let relative = entry
            .enclosed_name()
            .ok_or_else(|| ToolchainError::InvalidArchive("unsafe wheel member path".to_owned()))?
            .to_path_buf();
        if relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
        {
            return Err(ToolchainError::InvalidArchive(
                "unsafe wheel member path".to_owned(),
            ));
        }
        let output = destination.join(relative);
        if !output.starts_with(destination) {
            return Err(ToolchainError::InvalidArchive(
                "wheel member escapes site-packages".to_owned(),
            ));
        }
        if entry.is_dir() {
            fs::create_dir_all(&output)?;
        } else {
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut file = File::create(output)?;
            std::io::copy(&mut entry, &mut file)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::Write,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    use flate2::{Compression, write::GzEncoder};
    use sha2::{Digest, Sha256};
    use zip::{ZipWriter, write::SimpleFileOptions};

    use super::{fetch_artifact, install_python, trim_openxc7, unpack_wheel};
    use crate::{Artifact, CancelToken, NoopProgress, ToolchainError};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-overlay-{label}-{}-{id}",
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

    #[test]
    fn wheel_unpacking_keeps_members_inside_site_packages_and_creates_dirs() {
        let temp = TempDir::new("wheel-ok");
        let archive_path = temp.path().join("test.whl");
        let file = fs::File::create(&archive_path).unwrap();
        let mut archive = ZipWriter::new(file);
        archive
            .add_directory("pkg/empty_dir/", SimpleFileOptions::default())
            .unwrap();
        archive
            .start_file("pkg/__init__.py", SimpleFileOptions::default())
            .unwrap();
        archive.write_all(b"value = 1\n").unwrap();
        archive.finish().unwrap();

        let output = temp.path().join("site-packages");
        fs::create_dir_all(&output).unwrap();
        unpack_wheel(&archive_path, &output).unwrap();
        assert!(output.join("pkg/empty_dir").is_dir());
        assert_eq!(
            fs::read(output.join("pkg/__init__.py")).unwrap(),
            b"value = 1\n"
        );
    }

    #[test]
    fn wheel_unpacking_rejects_zip_slip_and_invalid_archives() {
        let temp = TempDir::new("wheel-err");
        let output = temp.path().join("site-packages");
        fs::create_dir_all(&output).unwrap();

        let slip_path = temp.path().join("slip.whl");
        {
            let file = fs::File::create(&slip_path).unwrap();
            let mut archive = ZipWriter::new(file);
            archive
                .start_file("../escape.py", SimpleFileOptions::default())
                .unwrap();
            archive.write_all(b"bad").unwrap();
            archive.finish().unwrap();
        }
        assert!(matches!(
            unpack_wheel(&slip_path, &output),
            Err(ToolchainError::InvalidArchive(_))
        ));

        let bad_zip = temp.path().join("not-a-zip.whl");
        fs::write(&bad_zip, b"not zip bytes").unwrap();
        assert!(matches!(
            unpack_wheel(&bad_zip, &output),
            Err(ToolchainError::InvalidArchive(_))
        ));
    }

    #[test]
    fn trim_openxc7_keeps_matching_files_removes_unmatched_and_rejects_bad_glob() {
        let temp = TempDir::new("trim-openxc7");
        let root = temp.path();
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("unused/nested")).unwrap();
        fs::write(root.join("bin/keep"), b"ok").unwrap();
        fs::write(root.join("unused/nested/drop"), b"bye").unwrap();

        assert!(matches!(
            trim_openxc7(root, &["[unclosed".to_owned()]),
            Err(ToolchainError::InvalidConfig(_))
        ));

        trim_openxc7(root, &["bin/*".to_owned()]).unwrap();
        assert!(root.join("bin/keep").is_file());
        assert!(!root.join("unused").exists());
    }

    #[test]
    fn fetch_artifact_handles_cache_hit_corrupt_cache_checksum_cancel_and_sanitized_name() {
        let temp = TempDir::new("fetch");
        let cache = temp.path().join("cache");
        fs::create_dir_all(&cache).unwrap();

        let src = temp.path().join("payload.bin");
        let data = b"artifact-payload";
        fs::write(&src, data).unwrap();
        let sha = crate::digest_hex(&Sha256::digest(data)[..]);

        // Traversal in artifact.name is sanitized to its file_name inside cache.
        let artifact = Artifact {
            name: "../../evil/payload.bin".to_owned(),
            url: format!("file://{}", src.display()),
            sha256: sha.clone(),
            size: Some(data.len() as u64),
        };
        let fetched =
            fetch_artifact(&artifact, &cache, &NoopProgress, &CancelToken::default()).unwrap();
        assert_eq!(fetched, cache.join("payload.bin"));
        assert_eq!(fs::read(&fetched).unwrap(), data);

        // Cache hit: source removed, still succeeds from cache.
        fs::remove_file(&src).unwrap();
        let hit =
            fetch_artifact(&artifact, &cache, &NoopProgress, &CancelToken::default()).unwrap();
        assert_eq!(hit, fetched);

        // Corrupt cache is replaced on re-fetch.
        fs::write(&src, data).unwrap();
        fs::write(&fetched, b"corrupted").unwrap();
        let refreshed =
            fetch_artifact(&artifact, &cache, &NoopProgress, &CancelToken::default()).unwrap();
        assert_eq!(fs::read(&refreshed).unwrap(), data);

        // Checksum mismatch returns Checksum error and cleans up.
        fs::remove_file(&fetched).unwrap();
        let bad_hash = Artifact {
            sha256: "00".repeat(32),
            ..artifact.clone()
        };
        assert!(matches!(
            fetch_artifact(&bad_hash, &cache, &NoopProgress, &CancelToken::default()),
            Err(ToolchainError::Checksum { .. })
        ));
        assert!(!fetched.exists());

        // Pre-cancelled token returns Cancelled.
        let cancel = CancelToken::default();
        cancel.cancel();
        assert!(matches!(
            fetch_artifact(&artifact, &cache, &NoopProgress, &cancel),
            Err(ToolchainError::Cancelled)
        ));
    }

    #[test]
    fn install_python_extracts_runtime_and_wheels_from_local_files() {
        let temp = TempDir::new("install-py");
        let root = temp.path().join("install");
        fs::create_dir_all(&root).unwrap();

        let runtime_tgz = temp.path().join("python.tar.gz");
        {
            let file = fs::File::create(&runtime_tgz).unwrap();
            let mut archive = tar::Builder::new(GzEncoder::new(file, Compression::fast()));
            let mut header = tar::Header::new_gnu();
            header.set_size(4);
            header.set_mode(0o755);
            header.set_cksum();
            archive
                .append_data(&mut header, "python/python.exe", &b"py31"[..])
                .unwrap();
            archive.into_inner().unwrap().finish().unwrap();
        }
        let runtime_bytes = fs::read(&runtime_tgz).unwrap();
        let runtime = Artifact {
            name: "python.tar.gz".to_owned(),
            url: format!("file://{}", runtime_tgz.display()),
            sha256: crate::digest_hex(&Sha256::digest(&runtime_bytes)[..]),
            size: Some(runtime_bytes.len() as u64),
        };

        let wheel_path = temp.path().join("demo.whl");
        {
            let file = fs::File::create(&wheel_path).unwrap();
            let mut zip = ZipWriter::new(file);
            zip.start_file("demo/__init__.py", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"OK = True\n").unwrap();
            zip.finish().unwrap();
        }
        let wheel_bytes = fs::read(&wheel_path).unwrap();
        let wheel = Artifact {
            name: "demo.whl".to_owned(),
            url: format!("file://{}", wheel_path.display()),
            sha256: crate::digest_hex(&Sha256::digest(&wheel_bytes)[..]),
            size: Some(wheel_bytes.len() as u64),
        };

        install_python(
            &root,
            &runtime,
            &[wheel],
            &NoopProgress,
            &CancelToken::default(),
        )
        .unwrap();

        assert_eq!(fs::read(root.join("python/python.exe")).unwrap(), b"py31");
        assert_eq!(
            fs::read(root.join("python/Lib/site-packages/demo/__init__.py")).unwrap(),
            b"OK = True\n"
        );
        assert!(!root.join(".overlay-cache").exists());
    }
}
