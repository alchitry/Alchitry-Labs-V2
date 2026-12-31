use std::{
    env,
    error::Error,
    fmt::Write as _,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

use alchitry_toolchain::{
    CancelToken, InstallStage, Installer, OpenXc7Store, Pinned, Profile, Progress, ReleaseSource,
    Store, default_profiles_for_host, install_openxc7_to, install_ty,
};
use sha2::{Digest, Sha256};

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
        Some("ty") => ty(args.collect()),
        Some("dist") => dist(args.collect()),
        Some("stage") => stage(args.collect()),
        Some("conveyor") => conveyor(args.collect()),
        Some("update-aur") => update_aur(args.collect()),
        Some("publish") => publish(args.collect()),
        _ => Err(
            "usage: cargo xtask toolchain|ty|dist|stage|conveyor|update-aur|publish [options]"
                .into(),
        ),
    }
}

fn ty(args: Vec<String>) -> Result<(), Box<dyn Error>> {
    if args.as_slice() != ["install"] {
        return Err("usage: cargo xtask ty install".into());
    }
    let cancel = CancelToken::default();
    let cancel_handler = cancel.clone();
    ctrlc::set_handler(move || cancel_handler.cancel())?;
    let progress = TerminalProgress::default();
    let binary = install_ty(&progress, &cancel)?;
    println!("Installed ty at {}", binary.path.display());
    Ok(())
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
    if let Some(option) = args.first() {
        return Err(format!("unknown dist option `{option}`").into());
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

#[derive(Debug, PartialEq, Eq)]
struct StageOptions {
    platform: String,
    target: Option<String>,
    output_dir: PathBuf,
}

fn parse_stage_args(args: &[String], root: &Path) -> Result<StageOptions, Box<dyn Error>> {
    let mut platform = None;
    let mut target = None;
    let mut output_dir = root.join("dist").join("stage");
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--platform" => {
                index += 1;
                platform = Some(
                    args.get(index)
                        .ok_or("--platform needs a value (e.g. linux-x64)")?
                        .clone(),
                );
            }
            "--target" => {
                index += 1;
                target = Some(
                    args.get(index)
                        .ok_or("--target needs a Rust target triple")?
                        .clone(),
                );
            }
            "--output" => {
                index += 1;
                output_dir = PathBuf::from(args.get(index).ok_or("--output needs a directory")?);
            }
            option => return Err(format!("unknown stage option `{option}`").into()),
        }
        index += 1;
    }
    let platform = match platform {
        Some(value) => value,
        None => host_platform_key()?.to_owned(),
    };
    validate_stage_platform(&platform)?;
    Ok(StageOptions {
        platform,
        target,
        output_dir,
    })
}

fn validate_stage_platform(platform: &str) -> Result<(), Box<dyn Error>> {
    match platform {
        "windows-x64" | "linux-x64" | "linux-arm64" | "darwin-arm64" => Ok(()),
        other => Err(format!(
            "unsupported stage platform `{other}` (expected windows-x64, linux-x64, linux-arm64, or darwin-arm64)"
        )
        .into()),
    }
}

fn host_platform_key() -> Result<&'static str, Box<dyn Error>> {
    match (env::consts::OS, env::consts::ARCH) {
        ("windows", "x86_64") => Ok("windows-x64"),
        ("linux", "x86_64") => Ok("linux-x64"),
        ("linux", "aarch64") => Ok("linux-arm64"),
        ("macos", "aarch64") => Ok("darwin-arm64"),
        (os, arch) => Err(format!("unsupported host platform `{os}-{arch}`").into()),
    }
}

/// Builds release binaries (`alchitry-labs` GUI and `alchitry` CLI) and stages them into
/// `dist/stage/<platform>/` for Hydraulic Conveyor.
fn stage(args: Vec<String>) -> Result<(), Box<dyn Error>> {
    let root = workspace_root();
    let options = parse_stage_args(&args, &root)?;

    let mut command = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    command.current_dir(&root).args([
        "build",
        "--release",
        "-p",
        "alchitry_gui",
        "-p",
        "alchitry_cli",
    ]);
    if let Some(triple) = &options.target {
        command.args(["--target", triple]);
    }
    let status = command.status()?;
    if !status.success() {
        return Err("release build failed".into());
    }

    let release_dir = match &options.target {
        Some(triple) => target_dir(&root).join(triple).join("release"),
        None => target_dir(&root).join("release"),
    };
    let is_windows = options.platform.starts_with("windows-");
    let binaries = if is_windows {
        ["alchitry-labs.exe", "alchitry.exe"]
    } else {
        ["alchitry-labs", "alchitry"]
    };

    let stage_dir = options.output_dir.join(&options.platform);
    if stage_dir.exists() {
        fs::remove_dir_all(&stage_dir)?;
    }
    fs::create_dir_all(&stage_dir)?;

    for binary_name in binaries {
        let source = release_dir.join(binary_name);
        if !source.is_file() {
            return Err(format!("release binary was not produced at {}", source.display()).into());
        }
        let destination = stage_dir.join(binary_name);
        fs::copy(&source, &destination)?;
    }

    println!(
        "Staged {} binaries in {}",
        options.platform,
        stage_dir.display()
    );
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Channel {
    Stable,
    Beta,
    Nightly,
}

impl Channel {
    const fn config_file(self) -> &'static str {
        match self {
            Self::Stable => "stable.conf",
            Self::Beta => "beta.conf",
            Self::Nightly => "nightly.conf",
        }
    }

    const fn aur_package(self) -> &'static str {
        match self {
            Self::Stable => "alchitry-labs-bin",
            Self::Beta => "alchitry-labs-beta-bin",
            Self::Nightly => "alchitry-labs-nightly-bin",
        }
    }

    fn linux_tarball_url(self, version: &str) -> String {
        match self {
            Self::Stable => format!(
                "https://github.com/alchitry/Alchitry-Labs-V2/releases/download/{version}/alchitry-labs-{version}-linux-amd64.tar.gz"
            ),
            Self::Beta => format!(
                "https://github.com/alchitry/Alchitry-Labs-V2-Beta/releases/download/{version}/alchitry-labs-beta-{version}-linux-amd64.tar.gz"
            ),
            Self::Nightly => format!(
                "https://github.com/alchitry/Alchitry-Labs-V2-Nightly/releases/download/{version}/alchitry-labs-nightly-{version}-linux-amd64.tar.gz"
            ),
        }
    }
}

fn conveyor(args: Vec<String>) -> Result<(), Box<dyn Error>> {
    let mut task = None;
    let mut channel = Channel::Stable;
    let mut conveyor_bin = None;
    let mut extra_args = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--beta" => channel = Channel::Beta,
            "--nightly" => channel = Channel::Nightly,
            "--stable" => channel = Channel::Stable,
            "--conveyor" => {
                index += 1;
                conveyor_bin = Some(PathBuf::from(
                    args.get(index)
                        .ok_or("--conveyor needs a path to the conveyor executable")?,
                ));
            }
            "--" => {
                extra_args.extend(args[index + 1..].iter().cloned());
                break;
            }
            arg if arg.starts_with('-') => {
                extra_args.push(arg.to_owned());
            }
            arg => {
                if task.is_none() {
                    task = Some(arg.to_owned());
                } else {
                    extra_args.push(arg.to_owned());
                }
            }
        }
        index += 1;
    }

    let task = task.ok_or(
        "usage: cargo xtask conveyor <version|app|site|copied-site|windows-msix|windows-app|ms-store-release|mac-app|debian-package|...> [--beta|--nightly] [-- <extra-args...>]",
    )?;
    if channel == Channel::Nightly && task == "ms-store-release" {
        return Err(
            "nightly channel cannot publish to the Microsoft Store; use `site` or `copied-site`"
                .into(),
        );
    }
    run_conveyor(
        &workspace_root(),
        &task,
        channel,
        conveyor_bin.as_deref(),
        &extra_args,
    )
}

fn run_conveyor(
    root: &Path,
    task: &str,
    channel: Channel,
    explicit_bin: Option<&Path>,
    extra_args: &[String],
) -> Result<(), Box<dyn Error>> {
    let binary = find_conveyor_binary(explicit_bin)?;
    let mut command = Command::new(&binary);
    command.current_dir(root);

    if task == "version" {
        command.arg("--version");
    } else {
        command.args(["-f", channel.config_file()]);
        if let Some(root_key) =
            read_secret_property(&root.join("secrets.properties"), "conveyorRootKey")?
        {
            command.arg(format!("--passphrase={root_key}"));
        } else if let Ok(signing_key) = env::var("CONVEYOR_SIGNING_KEY")
            && !signing_key.is_empty()
        {
            command.arg(format!("-Kapp.signing-key={signing_key}"));
        }
        if task == "mac-app"
            && !extra_args
                .iter()
                .any(|arg| arg.starts_with("-Kapp.machines="))
        {
            command.arg("-Kapp.machines=mac.aarch64");
        }
        command.args(extra_args);
        command.args(["make", task]);
    }

    let status = command.status()?;
    if !status.success() {
        return Err(format!("conveyor `{task}` failed with status {status}").into());
    }
    Ok(())
}

fn find_conveyor_binary(explicit: Option<&Path>) -> Result<PathBuf, Box<dyn Error>> {
    Ok(find_conveyor_binary_with(
        explicit,
        env::var_os("CONVEYOR_BIN").as_deref(),
        dirs::home_dir().as_deref(),
    ))
}

fn find_conveyor_binary_with(
    explicit: Option<&Path>,
    env_bin: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
) -> PathBuf {
    if let Some(path) = explicit {
        return path.to_path_buf();
    }
    if let Some(path) = env_bin
        && !path.is_empty()
    {
        return PathBuf::from(path);
    }
    if let Some(home) = home {
        let npm_global = home.join(".npm-global").join("bin").join("conveyor");
        if npm_global.is_file() {
            return npm_global;
        }
    }
    PathBuf::from("conveyor")
}

fn read_secret_property(path: &Path, key: &str) -> Result<Option<String>, Box<dyn Error>> {
    if !path.is_file() {
        return Ok(None);
    }
    let contents = fs::read_to_string(path)?;
    Ok(parse_properties_value(&contents, key))
}

fn parse_properties_value(contents: &str, key: &str) -> Option<String> {
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=')
            && k.trim() == key
        {
            let value = v.trim();
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

fn update_aur(args: Vec<String>) -> Result<(), Box<dyn Error>> {
    let mut channel = Channel::Stable;
    let mut version = env!("CARGO_PKG_VERSION").to_owned();
    let mut aur_dir = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--beta" => channel = Channel::Beta,
            "--nightly" => channel = Channel::Nightly,
            "--stable" => channel = Channel::Stable,
            "--version" => {
                index += 1;
                version = args.get(index).ok_or("--version needs a value")?.clone();
            }
            "--aur-dir" => {
                index += 1;
                aur_dir = Some(PathBuf::from(
                    args.get(index).ok_or("--aur-dir needs a directory")?,
                ));
            }
            option => return Err(format!("unknown update-aur option `{option}`").into()),
        }
        index += 1;
    }

    run_update_aur(channel, &version, aur_dir.as_deref())
}

fn run_update_aur(
    channel: Channel,
    version: &str,
    explicit_aur_dir: Option<&Path>,
) -> Result<(), Box<dyn Error>> {
    let aur_package = channel.aur_package();
    let download_url = channel.linux_tarball_url(version);
    let aur_dir = match explicit_aur_dir {
        Some(dir) => dir.to_path_buf(),
        None => dirs::home_dir()
            .ok_or("could not determine home directory for ~/AUR")?
            .join("AUR")
            .join(aur_package),
    };
    let pkgbuild_path = aur_dir.join("PKGBUILD");
    if !pkgbuild_path.is_file() {
        return Err(format!("PKGBUILD not found at {}", pkgbuild_path.display()).into());
    }

    println!("Downloading {download_url} to calculate SHA256...");
    let sha256sum = download_sha256(&download_url)?;
    println!("New SHA256: {sha256sum}");

    let original = fs::read_to_string(&pkgbuild_path)?;
    let updated = update_pkgbuild_contents(&original, version, &sha256sum)?;
    fs::write(&pkgbuild_path, updated)?;

    let srcinfo = Command::new("makepkg")
        .current_dir(&aur_dir)
        .arg("--printsrcinfo")
        .output()?;
    if !srcinfo.status.success() {
        return Err(format!(
            "makepkg --printsrcinfo failed: {}",
            String::from_utf8_lossy(&srcinfo.stderr)
        )
        .into());
    }
    fs::write(aur_dir.join(".SRCINFO"), &srcinfo.stdout)?;

    for git_args in [
        vec!["add", "PKGBUILD", ".SRCINFO"],
        vec!["commit", "-m", &format!("Updated to {version}")],
        vec!["push"],
    ] {
        println!("Executing: git {}", git_args.join(" "));
        let status = Command::new("git")
            .current_dir(&aur_dir)
            .args(&git_args)
            .status()?;
        if !status.success() {
            return Err(format!("git {} failed with status {status}", git_args.join(" ")).into());
        }
    }

    Ok(())
}

fn download_sha256(url: &str) -> Result<String, Box<dyn Error>> {
    let response = ureq::get(url).call()?;
    let mut reader = response.into_body().into_reader();
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 8192];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

fn update_pkgbuild_contents(
    contents: &str,
    version: &str,
    sha256sum: &str,
) -> Result<String, Box<dyn Error>> {
    let mut saw_pkgver = false;
    let mut saw_pkgrel = false;
    let mut saw_sha256 = false;
    let mut out = String::with_capacity(contents.len());

    for line in contents.split_inclusive('\n') {
        let (body, ending) = match line.strip_suffix('\n') {
            Some(stripped) => (stripped, "\n"),
            None => (line, ""),
        };
        if body.starts_with("pkgver=") {
            saw_pkgver = true;
            out.push_str("pkgver=");
            out.push_str(version);
            out.push_str(ending);
        } else if body.starts_with("pkgrel=") {
            saw_pkgrel = true;
            out.push_str("pkgrel=1");
            out.push_str(ending);
        } else if body.starts_with("sha256sums=(") {
            saw_sha256 = true;
            out.push_str("sha256sums=(\"");
            out.push_str(sha256sum);
            out.push_str("\")");
            out.push_str(ending);
        } else {
            out.push_str(line);
        }
    }

    if !saw_pkgver || !saw_pkgrel || !saw_sha256 {
        return Err("PKGBUILD is missing one of pkgver=, pkgrel=, or sha256sums=(".into());
    }
    Ok(out)
}

/// Mirrors `publish` / `publish-beta` from the main branch:
/// 1. `conveyor make copied-site`
/// 2. `conveyor make ms-store-release`
/// 3. `update-aur`
fn publish(args: Vec<String>) -> Result<(), Box<dyn Error>> {
    let mut channel = Channel::Stable;
    let mut version = env!("CARGO_PKG_VERSION").to_owned();
    let mut conveyor_bin = None;
    let mut skip_ms_store = false;
    let mut skip_aur = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--beta" => channel = Channel::Beta,
            "--nightly" => {
                return Err(
                    "nightly channel never publishes to Microsoft Store; use `cargo xtask conveyor copied-site --nightly` and `cargo xtask update-aur --nightly --version <ver>`"
                        .into(),
                );
            }
            "--stable" => channel = Channel::Stable,
            "--version" => {
                index += 1;
                version = args.get(index).ok_or("--version needs a value")?.clone();
            }
            "--conveyor" => {
                index += 1;
                conveyor_bin = Some(PathBuf::from(
                    args.get(index)
                        .ok_or("--conveyor needs a path to the conveyor executable")?,
                ));
            }
            "--skip-ms-store" => skip_ms_store = true,
            "--skip-aur" => skip_aur = true,
            option => return Err(format!("unknown publish option `{option}`").into()),
        }
        index += 1;
    }

    let root = workspace_root();
    let version_flag = vec![format!("-Kapp.version={version}")];
    run_conveyor(
        &root,
        "copied-site",
        channel,
        conveyor_bin.as_deref(),
        &version_flag,
    )?;
    if !skip_ms_store {
        run_conveyor(
            &root,
            "ms-store-release",
            channel,
            conveyor_bin.as_deref(),
            &version_flag,
        )?;
    }
    if !skip_aur {
        run_update_aur(channel, &version, None)?;
    }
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

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        ffi::OsStr,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = env::temp_dir().join(format!(
                "alchitry-xtask-{label}-{}-{id}",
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
    fn parses_secret_properties_ignoring_comments() {
        let props = "# comment\n! alt comment\nconveyorRootKey = my secret words \nother=1\n";
        assert_eq!(
            parse_properties_value(props, "conveyorRootKey").as_deref(),
            Some("my secret words")
        );
        assert_eq!(parse_properties_value(props, "missing"), None);
    }

    #[test]
    fn parses_properties_with_equals_and_ignores_empty_values() {
        let props = "token = abc=def==\nempty =   \nblank=\n";
        assert_eq!(
            parse_properties_value(props, "token").as_deref(),
            Some("abc=def==")
        );
        assert_eq!(parse_properties_value(props, "empty"), None);
        assert_eq!(parse_properties_value(props, "blank"), None);
    }

    #[test]
    fn read_secret_property_handles_missing_and_existing_files() {
        let temp = TempDir::new("secret-prop");
        let missing = temp.path().join("secrets.properties");
        assert_eq!(read_secret_property(&missing, "key").unwrap(), None);

        fs::write(&missing, "conveyorRootKey = pass=word\nempty =\n").unwrap();
        assert_eq!(
            read_secret_property(&missing, "conveyorRootKey")
                .unwrap()
                .as_deref(),
            Some("pass=word")
        );
        assert_eq!(read_secret_property(&missing, "empty").unwrap(), None);
    }

    #[test]
    fn parse_profiles_parses_deduplicates_and_rejects_invalid() {
        assert_eq!(parse_profiles("sim").unwrap(), vec![Profile::Sim]);
        assert_eq!(
            parse_profiles("sim,ice40,artix7,sim,,ice40,").unwrap(),
            vec![Profile::Sim, Profile::Ice40, Profile::Artix7]
        );
        assert!(parse_profiles("").is_err());
        assert!(parse_profiles(",,,").is_err());
        assert!(parse_profiles("sim,unknown").is_err());
    }

    #[test]
    fn updates_pkgbuild_version_and_sha256() {
        let input = "pkgname=alchitry-labs-bin\npkgver=2.0.64\npkgrel=3\nsha256sums=(\"old\")\n";
        let updated = update_pkgbuild_contents(input, "2.1.0", "deadbeef").unwrap();
        assert_eq!(
            updated,
            "pkgname=alchitry-labs-bin\npkgver=2.1.0\npkgrel=1\nsha256sums=(\"deadbeef\")\n"
        );
    }

    #[test]
    fn update_pkgbuild_preserves_missing_trailing_newline() {
        let input = "pkgver=1.0.0\npkgrel=2\nsha256sums=(\"old\")";
        let updated = update_pkgbuild_contents(input, "1.1.0", "cafe").unwrap();
        assert_eq!(updated, "pkgver=1.1.0\npkgrel=1\nsha256sums=(\"cafe\")");
    }

    #[test]
    fn update_pkgbuild_rejects_missing_required_fields() {
        assert!(update_pkgbuild_contents("pkgrel=1\nsha256sums=(\"x\")\n", "1.0", "a").is_err());
        assert!(update_pkgbuild_contents("pkgver=1.0\nsha256sums=(\"x\")\n", "1.0", "a").is_err());
        assert!(update_pkgbuild_contents("pkgver=1.0\npkgrel=1\n", "1.0", "a").is_err());
    }

    #[test]
    fn parses_stage_options_and_validates_platform() {
        let root = Path::new("/repo");
        let parsed = parse_stage_args(
            &[
                "--platform".to_owned(),
                "darwin-arm64".to_owned(),
                "--target".to_owned(),
                "aarch64-apple-darwin".to_owned(),
                "--output".to_owned(),
                "/tmp/stage".to_owned(),
            ],
            root,
        )
        .unwrap();
        assert_eq!(
            parsed,
            StageOptions {
                platform: "darwin-arm64".to_owned(),
                target: Some("aarch64-apple-darwin".to_owned()),
                output_dir: PathBuf::from("/tmp/stage"),
            }
        );
        assert!(
            parse_stage_args(&["--platform".to_owned(), "freebsd-x64".to_owned()], root).is_err()
        );
    }

    #[test]
    fn parse_stage_args_uses_defaults_and_rejects_bad_flags() {
        let root = Path::new("/repo");
        let parsed = parse_stage_args(&[], root).unwrap();
        assert_eq!(parsed.platform, host_platform_key().unwrap());
        assert_eq!(parsed.target, None);
        assert_eq!(parsed.output_dir, root.join("dist").join("stage"));

        assert!(parse_stage_args(&["--platform".to_owned()], root).is_err());
        assert!(parse_stage_args(&["--target".to_owned()], root).is_err());
        assert!(parse_stage_args(&["--output".to_owned()], root).is_err());
        assert!(parse_stage_args(&["--bogus".to_owned()], root).is_err());
    }

    #[test]
    fn channel_urls_configs_and_aur_packages_match_main_branch() {
        assert_eq!(Channel::Stable.config_file(), "stable.conf");
        assert_eq!(Channel::Beta.config_file(), "beta.conf");
        assert_eq!(Channel::Nightly.config_file(), "nightly.conf");
        assert_eq!(Channel::Stable.aur_package(), "alchitry-labs-bin");
        assert_eq!(Channel::Beta.aur_package(), "alchitry-labs-beta-bin");
        assert_eq!(Channel::Nightly.aur_package(), "alchitry-labs-nightly-bin");
        assert_eq!(
            Channel::Stable.linux_tarball_url("2.1.0"),
            "https://github.com/alchitry/Alchitry-Labs-V2/releases/download/2.1.0/alchitry-labs-2.1.0-linux-amd64.tar.gz"
        );
        assert_eq!(
            Channel::Beta.linux_tarball_url("2.1.0"),
            "https://github.com/alchitry/Alchitry-Labs-V2-Beta/releases/download/2.1.0/alchitry-labs-beta-2.1.0-linux-amd64.tar.gz"
        );
        assert_eq!(
            Channel::Nightly.linux_tarball_url("2.1.0.4"),
            "https://github.com/alchitry/Alchitry-Labs-V2-Nightly/releases/download/2.1.0.4/alchitry-labs-nightly-2.1.0.4-linux-amd64.tar.gz"
        );
    }

    #[test]
    fn write_tar_gz_round_trips_nested_files() {
        let temp = TempDir::new("targz");
        let src = temp.path().join("pkg-1.0");
        fs::create_dir_all(src.join("nested/sub")).unwrap();
        fs::write(src.join("top.txt"), b"hello").unwrap();
        fs::write(src.join("nested/sub/deep.bin"), [0u8, 1, 2, 255]).unwrap();

        let archive_path = temp.path().join("pkg-1.0.tar.gz");
        write_tar_gz(&src, &archive_path).unwrap();

        let file = fs::File::open(&archive_path).unwrap();
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
        let mut files = BTreeMap::new();
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            if entry.header().entry_type().is_file() {
                let path = entry.path().unwrap().to_string_lossy().replace('\\', "/");
                let mut data = Vec::new();
                entry.read_to_end(&mut data).unwrap();
                files.insert(path, data);
            }
        }
        assert_eq!(
            files,
            BTreeMap::from([
                ("pkg-1.0/nested/sub/deep.bin".to_owned(), vec![0, 1, 2, 255]),
                ("pkg-1.0/top.txt".to_owned(), b"hello".to_vec()),
            ])
        );
    }

    #[test]
    fn write_zip_round_trips_nested_files() {
        let temp = TempDir::new("zip");
        let src = temp.path().join("pkg-1.0");
        fs::create_dir_all(src.join("nested/sub")).unwrap();
        fs::write(src.join("top.txt"), b"hello").unwrap();
        fs::write(src.join("nested/sub/deep.bin"), [0u8, 1, 2, 255]).unwrap();

        let archive_path = temp.path().join("pkg-1.0.zip");
        write_zip(&src, &archive_path).unwrap();

        let file = fs::File::open(&archive_path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut files = BTreeMap::new();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).unwrap();
            let mut data = Vec::new();
            entry.read_to_end(&mut data).unwrap();
            files.insert(entry.name().unwrap().into_owned(), data);
        }
        assert_eq!(
            files,
            BTreeMap::from([
                ("pkg-1.0/nested/sub/deep.bin".to_owned(), vec![0, 1, 2, 255]),
                ("pkg-1.0/top.txt".to_owned(), b"hello".to_vec()),
            ])
        );
    }

    #[test]
    fn find_conveyor_binary_respects_precedence() {
        let temp = TempDir::new("conveyor-bin");
        let npm_bin = temp.path().join(".npm-global/bin/conveyor");
        fs::create_dir_all(npm_bin.parent().unwrap()).unwrap();
        fs::write(&npm_bin, b"shim").unwrap();

        let explicit = Path::new("/explicit/conveyor");
        let env_bin = OsStr::new("/env/conveyor");

        assert_eq!(
            find_conveyor_binary_with(Some(explicit), Some(env_bin), Some(temp.path())),
            explicit
        );
        assert_eq!(
            find_conveyor_binary_with(None, Some(env_bin), Some(temp.path())),
            PathBuf::from("/env/conveyor")
        );
        assert_eq!(
            find_conveyor_binary_with(None, Some(OsStr::new("")), Some(temp.path())),
            npm_bin
        );
        assert_eq!(
            find_conveyor_binary_with(None, None, Some(temp.path())),
            npm_bin
        );
        assert_eq!(
            find_conveyor_binary_with(None, None, None),
            PathBuf::from("conveyor")
        );
    }
}
