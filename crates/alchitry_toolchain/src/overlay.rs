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
    fs::remove_dir_all(cache)?;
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
    fs::rename(partial, &path)?;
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
    use std::{fs, io::Write};

    use zip::{ZipWriter, write::SimpleFileOptions};

    use super::unpack_wheel;

    #[test]
    fn wheel_unpacking_keeps_members_inside_site_packages() {
        let root = std::env::temp_dir().join(format!("alchitry-wheel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let archive_path = root.join("test.whl");
        let file = fs::File::create(&archive_path).unwrap();
        let mut archive = ZipWriter::new(file);
        archive
            .start_file("pkg/__init__.py", SimpleFileOptions::default())
            .unwrap();
        archive.write_all(b"value = 1\n").unwrap();
        archive.finish().unwrap();
        let output = root.join("site-packages");
        fs::create_dir_all(&output).unwrap();
        unpack_wheel(&archive_path, &output).unwrap();
        assert_eq!(
            fs::read(output.join("pkg/__init__.py")).unwrap(),
            b"value = 1\n"
        );
        let _ = fs::remove_dir_all(root);
    }
}
