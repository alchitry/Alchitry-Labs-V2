use std::{
    error::Error,
    ffi::OsString,
    io::{Error as IoError, ErrorKind, Write},
    sync::atomic::{AtomicU64, Ordering},
};

use alchitry_toolchain::{
    CancelToken, CxxStatus, InstallStage, Installed, Installer, OssCadLatest, Pinned, Platform,
    Profile, Progress, Release, ReleaseSource, Store, Toolchain, check_updates, detect_cxx,
};
use serde::Serialize;

const USAGE: &str = "usage: alchitry toolchain status [--json]\n       alchitry toolchain install [--release <date>|latest] [--profile sim,ice40] [--force]\n       alchitry toolchain update [--check]\n       alchitry toolchain use <id>\n       alchitry toolchain remove <id>";

pub fn run(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let args: Vec<String> = args
        .iter()
        .map(|arg| arg.to_str().map(str::to_owned).ok_or_else(usage))
        .collect::<Result<_, _>>()?;
    match args.first().map(String::as_str) {
        Some("status") => status(&args[1..]),
        Some("install") => install(&args[1..]),
        Some("update") => update(&args[1..]),
        Some("use") => use_install(&args[1..]),
        Some("remove") => remove(&args[1..]),
        _ => Err(usage().into()),
    }
}

fn usage() -> IoError {
    IoError::new(ErrorKind::InvalidInput, USAGE)
}

#[derive(Serialize)]
struct StatusReport {
    platform: String,
    active: Option<String>,
    active_root: Option<String>,
    installs: Vec<InstallSummary>,
    verilator: CompilerSummary,
    pinned_release: Option<String>,
    update_available: Option<String>,
    missing_hint: Option<String>,
}

#[derive(Serialize)]
struct InstallSummary {
    id: String,
    kind: String,
    release: String,
    profiles: Vec<String>,
    size_mib: f64,
    active: bool,
    root: String,
}

#[derive(Serialize)]
struct CompilerSummary {
    available: bool,
    cxx: Option<String>,
    make: Option<String>,
    detail: String,
}

fn status(args: &[String]) -> Result<i32, Box<dyn Error>> {
    let json = match args {
        [] => false,
        [flag] if flag == "--json" => true,
        _ => return Err(usage().into()),
    };
    let platform = Platform::host()?;
    let located = Toolchain::locate();
    let active_root = located
        .as_ref()
        .ok()
        .map(|toolchain| toolchain.installed.root.clone());
    let mut installs = Vec::new();
    for store in stores() {
        for installed in store.list() {
            installs.push(summary(&installed, active_root.as_deref()));
        }
    }
    let cxx = match located.as_ref() {
        Ok(toolchain) => toolchain.cxx.clone(),
        Err(_) => detect_cxx(),
    };
    let verilator = match cxx {
        CxxStatus::Available { cxx, make, version } => CompilerSummary {
            available: true,
            cxx: Some(cxx.display().to_string()),
            make: Some(make.display().to_string()),
            detail: version,
        },
        CxxStatus::Missing { reason } => CompilerSummary {
            available: false,
            cxx: None,
            make: None,
            detail: reason,
        },
    };
    let pinned = Pinned.latest().ok();
    let update_available = match (&located, &pinned) {
        (Ok(toolchain), Some(pinned)) if pinned.date > toolchain.installed.release.date => {
            Some(pinned.date.clone())
        }
        _ => None,
    };
    let report = StatusReport {
        platform: platform.key().to_owned(),
        active: located
            .as_ref()
            .ok()
            .map(|toolchain| toolchain.installed.id.clone()),
        active_root: active_root.as_ref().map(|root| root.display().to_string()),
        installs,
        verilator,
        pinned_release: pinned.map(|release| release.date),
        update_available,
        missing_hint: located.as_ref().err().map(|missing| missing.hint.clone()),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(0);
    }

    println!("Platform: {}", report.platform);
    match (&report.active, &report.active_root) {
        (Some(active), Some(root)) => println!("Active:   {active} ({root})"),
        _ => println!(
            "Active:   none. {}",
            report.missing_hint.as_deref().unwrap_or_default()
        ),
    }
    if report.installs.is_empty() {
        println!("Installed: none");
    } else {
        println!("Installed:");
        for install in &report.installs {
            println!(
                "  {} {:<24} {:<8} {}  [{}]  {:.1} MiB",
                if install.active { "*" } else { " " },
                install.id,
                install.kind,
                install.release,
                install.profiles.join(","),
                install.size_mib
            );
        }
    }
    if report.verilator.available {
        println!(
            "Verilator: available ({}; {})",
            report.verilator.cxx.as_deref().unwrap_or_default(),
            report.verilator.detail
        );
    } else {
        println!("Verilator: unavailable. {}", report.verilator.detail);
    }
    if let Some(update) = &report.update_available {
        println!("Update available: {update} (run `alchitry toolchain update`)");
    }
    Ok(0)
}

fn summary(installed: &Installed, active_root: Option<&std::path::Path>) -> InstallSummary {
    InstallSummary {
        id: installed.id.clone(),
        kind: format!("{:?}", installed.kind).to_ascii_lowercase(),
        release: installed.release.date.clone(),
        profiles: installed
            .profiles
            .iter()
            .map(|profile| profile.key().to_owned())
            .collect(),
        size_mib: installed.size_bytes as f64 / (1024.0 * 1024.0),
        active: active_root == Some(installed.root.as_path()),
        root: installed.root.display().to_string(),
    }
}

/// Every store that may hold installs, in locate order (user, bundled, dev).
fn stores() -> Vec<Store> {
    let mut stores = vec![Store::user()];
    stores.extend(Store::bundled());
    let dev = Store::dev();
    if dev.root().exists() {
        stores.push(dev);
    }
    stores
}

fn install(args: &[String]) -> Result<i32, Box<dyn Error>> {
    let mut release = None;
    let mut profiles = vec![Profile::Sim, Profile::Ice40];
    let mut force = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--release" => {
                index += 1;
                release = Some(args.get(index).ok_or_else(usage)?.clone());
            }
            "--profile" => {
                index += 1;
                profiles = parse_profiles(args.get(index).ok_or_else(usage)?)?;
            }
            "--force" => force = true,
            _ => return Err(usage().into()),
        }
        index += 1;
    }
    let release = resolve_release(release.as_deref())?;
    let installed = install_release(&release, &profiles, force)?;
    println!(
        "Installed and activated {} ({})",
        installed.id, installed.release.date
    );
    Ok(0)
}

fn resolve_release(requested: Option<&str>) -> Result<Release, Box<dyn Error>> {
    Ok(match requested {
        None => Pinned.latest()?,
        Some("latest") => OssCadLatest::default().latest()?,
        Some(date) if Pinned.latest().is_ok_and(|pinned| pinned.date == date) => {
            Pinned.get(date)?
        }
        Some(date) => OssCadLatest::default().get(date)?,
    })
}

fn parse_profiles(value: &str) -> Result<Vec<Profile>, Box<dyn Error>> {
    let mut profiles = Vec::new();
    for item in value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        let profile = match item {
            "sim" => Profile::Sim,
            "ice40" => Profile::Ice40,
            _ => {
                return Err(IoError::new(
                    ErrorKind::InvalidInput,
                    format!("unknown profile `{item}`"),
                )
                .into());
            }
        };
        if !profiles.contains(&profile) {
            profiles.push(profile);
        }
    }
    if profiles.is_empty() {
        return Err(IoError::new(ErrorKind::InvalidInput, "no profiles selected").into());
    }
    Ok(profiles)
}

fn install_release(
    release: &Release,
    profiles: &[Profile],
    force: bool,
) -> Result<Installed, Box<dyn Error>> {
    let store = Store::user();
    let cancel = CancelToken::default();
    let handler = cancel.clone();
    // Ctrl-C cancels the install; the previous active toolchain is left untouched.
    let _ = ctrlc::set_handler(move || handler.cancel());
    let progress = LineProgress::default();
    let installer = Installer {
        store: &store,
        activate: true,
        force,
    };
    let result = installer.install(release, profiles, &progress, &cancel);
    progress.finish();
    Ok(result?)
}

fn update(args: &[String]) -> Result<i32, Box<dyn Error>> {
    let check_only = match args {
        [] => false,
        [flag] if flag == "--check" => true,
        _ => return Err(usage().into()),
    };
    let store = Store::user();
    let mut candidate = check_updates(&Pinned, &store)?;
    match check_updates(&OssCadLatest::default(), &store) {
        Ok(Some(latest))
            if candidate
                .as_ref()
                .is_none_or(|pinned| latest.date > pinned.date) =>
        {
            candidate = Some(latest);
        }
        Ok(_) => {}
        Err(error) => eprintln!("warning: could not check OSS CAD Suite releases: {error}"),
    }
    // A bundled or dev install that is at least as new also counts as up to date.
    let newest_installed = stores()
        .iter()
        .flat_map(Store::list)
        .map(|install| install.release.date)
        .max();
    let candidate = candidate.filter(|release| {
        newest_installed
            .as_ref()
            .is_none_or(|installed| release.date > *installed)
    });
    let Some(release) = candidate else {
        println!("The toolchain is up to date.");
        return Ok(0);
    };
    if check_only {
        println!("Update available: OSS CAD Suite {}", release.date);
        return Ok(0);
    }
    let profiles = store
        .active()
        .map(|active| active.profiles)
        .unwrap_or_else(|| vec![Profile::Sim, Profile::Ice40]);
    let installed = install_release(&release, &profiles, false)?;
    println!(
        "Updated to {} ({}). The previous version is kept; roll back with `alchitry toolchain use <id>`.",
        installed.id, installed.release.date
    );
    Ok(0)
}

fn use_install(args: &[String]) -> Result<i32, Box<dyn Error>> {
    let [id] = args else {
        return Err(usage().into());
    };
    let user = Store::user();
    if user.list().iter().any(|install| &install.id == id) {
        user.set_active(id)?;
        println!("Activated {id}");
        return Ok(0);
    }
    // Bundled and dev installs are used when no user install is active.
    for store in stores().into_iter().skip(1) {
        if store.list().iter().any(|install| &install.id == id) {
            user.clear_active()?;
            println!("Activated {id} ({:?} install)", store.kind());
            return Ok(0);
        }
    }
    Err(IoError::new(
        ErrorKind::NotFound,
        format!("toolchain `{id}` is not installed"),
    )
    .into())
}

fn remove(args: &[String]) -> Result<i32, Box<dyn Error>> {
    let [id] = args else {
        return Err(usage().into());
    };
    let user = Store::user();
    if !user.list().iter().any(|install| &install.id == id)
        && stores().into_iter().skip(1).any(|store| {
            store.is_read_only() && store.list().iter().any(|install| &install.id == id)
        })
    {
        return Err(IoError::other(format!(
            "toolchain `{id}` is bundled with Alchitry and can't be removed"
        ))
        .into());
    }
    user.remove(id)?;
    println!("Removed {id}");
    Ok(0)
}

#[derive(Default)]
struct LineProgress {
    last_mib: AtomicU64,
}

impl LineProgress {
    fn finish(&self) {
        if self.last_mib.load(Ordering::Relaxed) != 0 {
            eprintln!();
        }
    }
}

impl Progress for LineProgress {
    fn stage(&self, stage: InstallStage) {
        if self.last_mib.swap(0, Ordering::Relaxed) != 0 {
            eprintln!();
        }
        let label = match stage {
            InstallStage::Download => "Downloading",
            InstallStage::Verify => "Verifying",
            InstallStage::Extract => "Extracting",
            InstallStage::Trim => "Trimming",
            InstallStage::Smoke => "Running smoke tests",
            InstallStage::Activate => "Activating",
        };
        eprintln!("{label}...");
    }

    fn bytes(&self, done: u64, total: Option<u64>) {
        let mib = done / (1024 * 1024);
        if self.last_mib.swap(mib.max(1), Ordering::Relaxed) == mib.max(1) {
            return;
        }
        match total {
            Some(total) => eprint!("\r  {mib} / {} MiB", total / (1024 * 1024)),
            None => eprint!("\r  {mib} MiB"),
        }
        let _ = std::io::stderr().flush();
    }

    fn log(&self, line: &str) {
        eprintln!("  {line}");
    }
}
