use std::{
    env,
    error::Error,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

use alchitry_toolchain::{
    CancelToken, InstallStage, Installer, OpenXc7Store, Pinned, Profile, Progress, ReleaseSource,
    Store, default_profiles_for_host, install_openxc7_to,
};

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("toolchain") => toolchain(args.collect()),
        Some("dist") => dist(args.collect()),
        _ => Err("usage: cargo xtask toolchain|dist [options]".into()),
    }
}

fn toolchain(args: Vec<String>) -> Result<(), Box<dyn Error>> {
    let mut release_date = "latest".to_owned();
    let mut profiles = default_profiles_for_host()?;
    let mut activate = true;
    let mut force = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--release" => {
                index += 1;
                release_date = args
                    .get(index)
                    .ok_or("--release needs a date or latest")?
                    .clone();
            }
            "--profile" => {
                index += 1;
                profiles = parse_profiles(
                    args.get(index)
                        .ok_or("--profile needs a comma-separated list")?,
                )?;
            }
            "--force" => force = true,
            "--no-activate" => activate = false,
            option => return Err(format!("unknown toolchain option `{option}`").into()),
        }
        index += 1;
    }
    let source = Pinned;
    let release = if release_date == "latest" {
        source.latest()?
    } else {
        source.get(&release_date)?
    };
    let store = Store::dev();
    let cancel = CancelToken::default();
    let cancel_handler = cancel.clone();
    ctrlc::set_handler(move || cancel_handler.cancel())?;
    let progress = TerminalProgress::default();
    let installer = Installer {
        store: &store,
        activate,
        force,
    };
    let installed = installer.install(&release, &profiles, &progress, &cancel)?;
    println!(
        "Installed {} ({}) with profiles {}: {:.1} MiB",
        installed.id,
        installed.release.date,
        installed
            .profiles
            .iter()
            .map(|profile| profile.key())
            .collect::<Vec<_>>()
            .join(","),
        installed.size_bytes as f64 / (1024.0 * 1024.0)
    );
    if profiles.contains(&Profile::Artix7) {
        let openxc7_store = OpenXc7Store::dev();
        let openxc7 = install_openxc7_to(&openxc7_store, &progress, &cancel)?;
        println!(
            "Installed openXC7 {}: {:.1} MiB",
            openxc7.version,
            openxc7.size_bytes as f64 / (1024.0 * 1024.0)
        );
    }
    Ok(())
}

fn parse_profiles(value: &str) -> Result<Vec<Profile>, Box<dyn Error>> {
    let mut profiles = Vec::new();
    for item in value.split(',').filter(|item| !item.is_empty()) {
        let profile = match item {
            "sim" => Profile::Sim,
            "ice40" => Profile::Ice40,
            "artix7" => Profile::Artix7,
            _ => return Err(format!("unknown profile `{item}`").into()),
        };
        if !profiles.contains(&profile) {
            profiles.push(profile);
        }
    }
    if profiles.is_empty() {
        return Err("at least one profile is required".into());
    }
    Ok(profiles)
}

fn dist(args: Vec<String>) -> Result<(), Box<dyn Error>> {
    let mut toolchain_mode = "bundled";
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--toolchain" => {
                index += 1;
                toolchain_mode = args.get(index).ok_or("--toolchain needs bundled or none")?;
                if !matches!(toolchain_mode, "bundled" | "none") {
                    return Err("--toolchain must be bundled or none".into());
                }
            }
            option => return Err(format!("unknown dist option `{option}`").into()),
        }
        index += 1;
    }

    let root = workspace_root();
    let target = target_dir(&root);
    let build = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .current_dir(&root)
        .args(["build", "--release", "-p", "alchitry_cli"])
        .status()?;
    if !build.success() {
        return Err("release build failed".into());
    }
    let binary_name = if cfg!(windows) {
        "alchitry.exe"
    } else {
        "alchitry"
    };
    let binary = target.join("release").join(binary_name);
    if !binary.is_file() {
        return Err(format!("release binary was not produced at {}", binary.display()).into());
    }
    let triple = host_triple();
    let package_name = format!("alchitry-{}-{triple}", env!("CARGO_PKG_VERSION"));
    let dist_dir = root.join("dist").join(&package_name);
    if dist_dir.exists() {
        fs::remove_dir_all(&dist_dir)?;
    }
    fs::create_dir_all(&dist_dir)?;
    fs::copy(binary, dist_dir.join(binary_name))?;

    if toolchain_mode == "bundled" {
        let installed = Store::dev()
            .active()
            .ok_or("no dev toolchain is installed; run `cargo xtask toolchain` first")?;
        copy_dir(&installed.root, &dist_dir.join("toolchain"))?;
        if let Some(openxc7) = OpenXc7Store::dev().active() {
            copy_dir(&openxc7.root, &dist_dir.join("tools").join("openxc7"))?;
        }
    }

    let output = root.join("dist").join(if cfg!(windows) {
        format!("{package_name}.zip")
    } else {
        format!("{package_name}.tar.gz")
    });
    if output.exists() {
        fs::remove_file(&output)?;
    }
    if cfg!(windows) {
        write_zip(&dist_dir, &output)?;
    } else {
        write_tar_gz(&dist_dir, &output)?;
    }
    println!("Created {}", output.display());
    Ok(())
}

fn write_tar_gz(directory: &Path, output: &Path) -> Result<(), Box<dyn Error>> {
    let file = fs::File::create(output)?;
    let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut archive = tar::Builder::new(encoder);
    let name = directory
        .file_name()
        .ok_or("distribution directory has no name")?;
    archive.append_dir_all(name, directory)?;
    archive.finish()?;
    Ok(())
}

fn write_zip(directory: &Path, output: &Path) -> Result<(), Box<dyn Error>> {
    let file = fs::File::create(output)?;
    let mut archive = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let root_name = directory
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("distribution directory has no name")?;
    let mut pending = vec![directory.to_path_buf()];
    while let Some(current) = pending.pop() {
        for entry in fs::read_dir(&current)? {
            let entry = entry?;
            let path = entry.path();
            let relative = path.strip_prefix(directory)?;
            let name = format!(
                "{root_name}/{}",
                relative.to_string_lossy().replace('\\', "/")
            );
            if entry.file_type()?.is_dir() {
                pending.push(path);
            } else {
                archive.start_file(name, options)?;
                let mut input = fs::File::open(path)?;
                io::copy(&mut input, &mut archive)?;
            }
        }
    }
    archive.finish()?;
    Ok(())
}

fn copy_dir(source: &Path, destination: &Path) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if entry.file_type()?.is_file() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn target_dir(root: &Path) -> PathBuf {
    env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"))
}

fn host_triple() -> String {
    match (env::consts::OS, env::consts::ARCH) {
        ("windows", "x86_64") => "x86_64-pc-windows-msvc".to_owned(),
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu".to_owned(),
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu".to_owned(),
        ("macos", "aarch64") => "aarch64-apple-darwin".to_owned(),
        (os, arch) => format!("{arch}-{os}"),
    }
}

#[derive(Default)]
struct TerminalProgress {
    last_progress_mb: AtomicU64,
}

impl Progress for TerminalProgress {
    fn stage(&self, stage: InstallStage) {
        println!("{:?}", stage);
    }

    fn bytes(&self, done: u64, total: Option<u64>) {
        let current_mb = done / 1_048_576;
        if self.last_progress_mb.swap(current_mb, Ordering::Relaxed) == current_mb {
            return;
        }
        if let Some(total) = total {
            eprint!(
                "\rDownloaded {:.1}/{:.1} MiB",
                done as f64 / 1048576.0,
                total as f64 / 1048576.0
            );
        } else {
            eprint!("\rDownloaded {:.1} MiB", done as f64 / 1048576.0);
        }
        let _ = io::stderr().flush();
    }

    fn log(&self, line: &str) {
        eprintln!("{line}");
    }
}
