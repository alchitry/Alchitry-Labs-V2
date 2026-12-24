use std::{
    error::Error,
    ffi::OsString,
    io::{Error as IoError, ErrorKind, Write},
    sync::atomic::{AtomicU64, Ordering},
};

use alchitry_toolchain::{
    CancelToken, CxxStatus, GitSource, InstallStage, Installed, Installer, OpenXc7Store,
    OssCadLatest, Pinned, Platform, Profile, Progress, Release, ReleaseSource, Store, Toolchain,
    TySource, check_updates, default_profiles_for_host, detect_cxx, install_git, install_openxc7,
    install_ty, locate_git, locate_openxc7, locate_ty, supported_profiles,
};
use serde::Serialize;

use crate::cli::{next_arg_value, toolchain_usage_error};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct InstallArgs {
    pub(crate) release: Option<String>,
    pub(crate) profiles: Vec<Profile>,
    pub(crate) force: bool,
}

pub(crate) fn run(args: &[OsString]) -> Result<i32, Box<dyn Error>> {
    let args: Vec<String> = args
        .iter()
        .map(|arg| {
            arg.to_str()
                .map(str::to_owned)
                .ok_or_else(toolchain_usage_error)
        })
        .collect::<Result<_, _>>()?;
    match args.first().map(String::as_str) {
        Some("status") => status(&args[1..]),
        Some("install") => install(&args[1..]),
        Some("update") => update(&args[1..]),
        Some("use") => use_install(&args[1..]),
        Some("remove") => remove(&args[1..]),
        Some("ty") => ty(&args[1..]),
        Some("git") => git(&args[1..]),
        _ => Err(toolchain_usage_error().into()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolAction {
    Status,
    Install,
}

fn parse_tool_action(args: &[String]) -> Result<ToolAction, Box<dyn Error>> {
    match args {
        [action] if action == "status" => Ok(ToolAction::Status),
        [action] if action == "install" => Ok(ToolAction::Install),
        _ => Err(toolchain_usage_error().into()),
    }
}

fn ty(args: &[String]) -> Result<i32, Box<dyn Error>> {
    match parse_tool_action(args)? {
        ToolAction::Status => {
            match locate_ty() {
                Some(binary) => {
                    let source = match binary.source {
                        TySource::Env => "ALCHITRY_TY",
                        TySource::User => "PATH",
                        TySource::Managed => "managed store",
                    };
                    println!("ty found at {} ({source})", binary.path.display());
                }
                None => println!("ty is not installed; run `alchitry toolchain ty install`"),
            }
            Ok(0)
        }
        ToolAction::Install => {
            let cancel = CancelToken::default();
            let handler = cancel.clone();
            let _ = ctrlc::set_handler(move || handler.cancel());
            let progress = LineProgress::default();
            let result = install_ty(&progress, &cancel);
            progress.finish();
            let binary = result?;
            println!("Installed ty at {}", binary.path.display());
            Ok(0)
        }
    }
}

fn git(args: &[String]) -> Result<i32, Box<dyn Error>> {
    match parse_tool_action(args)? {
        ToolAction::Status => {
            match locate_git() {
                Some(binary) => {
                    let source = match binary.source {
                        GitSource::Env => "ALCHITRY_GIT",
                        GitSource::User => "PATH",
                        GitSource::Managed => "managed store",
                    };
                    let version = binary
                        .version()
                        .map(|ver| format!(" v{ver}"))
                        .unwrap_or_default();
                    println!("git{version} found at {} ({source})", binary.path.display());
                }
                None => println!("git is not installed; run `alchitry toolchain git install`"),
            }
            Ok(0)
        }
        ToolAction::Install => {
            let cancel = CancelToken::default();
            let handler = cancel.clone();
            let _ = ctrlc::set_handler(move || handler.cancel());
            let progress = LineProgress::default();
            let result = install_git(&progress, &cancel);
            progress.finish();
            let binary = result?;
            println!("Installed git at {}", binary.path.display());
            Ok(0)
        }
    }
}

pub(crate) fn parse_status_flag(args: &[String]) -> Result<bool, Box<dyn Error>> {
    match args {
        [] => Ok(false),
        [flag] if flag == "--json" => Ok(true),
        _ => Err(toolchain_usage_error().into()),
    }
}

pub(crate) fn parse_update_flag(args: &[String]) -> Result<bool, Box<dyn Error>> {
    match args {
        [] => Ok(false),
        [flag] if flag == "--check" => Ok(true),
        _ => Err(toolchain_usage_error().into()),
    }
}

pub(crate) fn parse_install_args(args: &[String]) -> Result<InstallArgs, Box<dyn Error>> {
    let mut release = None;
    let mut profiles = default_profiles_for_host()?;
    let mut force = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--release" => {
                release = Some(next_arg_value(args, &mut index, toolchain_usage_error)?.clone());
            }
            "--profile" => {
                profiles =
                    parse_profiles(next_arg_value(args, &mut index, toolchain_usage_error)?)?;
            }
            "--force" => force = true,
            _ => return Err(toolchain_usage_error().into()),
        }
        index += 1;
    }
    Ok(InstallArgs {
        release,
        profiles,
        force,
    })
}

#[derive(Serialize)]
struct StatusReport {
    platform: String,
    active: Option<String>,
    active_root: Option<String>,
    active_openxc7_version: Option<String>,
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
    let json = parse_status_flag(args)?;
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
    let active_openxc7_version = locate_openxc7().map(|o| o.version);
    let report = StatusReport {
        platform: platform.key().to_owned(),
        active: located
            .as_ref()
            .ok()
            .map(|toolchain| toolchain.installed.id.clone()),
        active_root: active_root.as_ref().map(|root| root.display().to_string()),
        active_openxc7_version,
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
    if let Some(version) = &report.active_openxc7_version {
        println!("OpenXC7:  {version}");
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
        active: active_root.is_some_and(|root| paths_match(root, &installed.root)),
        root: installed.root.display().to_string(),
    }
}

fn paths_match(left: &std::path::Path, right: &std::path::Path) -> bool {
    if left == right {
        return true;
    }
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Every store that may hold installs, in locate order (user, dev).
fn stores() -> Vec<Store> {
    let mut stores = vec![Store::user()];
    let dev = Store::dev();
    if dev.root().exists() {
        stores.push(dev);
    }
    stores
}

fn install(args: &[String]) -> Result<i32, Box<dyn Error>> {
    let parsed = parse_install_args(args)?;
    let release = resolve_release(parsed.release.as_deref())?;
    let cancel = CancelToken::default();
    let handler = cancel.clone();
    // Ctrl-C cancels the install; the previous active toolchain is left untouched.
    let _ = ctrlc::set_handler(move || handler.cancel());
    let installed = install_release_with_cancel(&release, &parsed.profiles, parsed.force, &cancel)?;
    println!(
        "Installed and activated {} ({})",
        installed.id, installed.release.date
    );
    if parsed.profiles.contains(&Profile::Artix7)
        && Platform::host()
            .ok()
            .and_then(|platform| supported_profiles(platform).ok())
            .is_some_and(|profiles| profiles.contains(&Profile::Artix7))
        && (parsed.force || OpenXc7Store::user().active().is_none())
    {
        let progress = LineProgress::default();
        let result = install_openxc7(&progress, &cancel);
        progress.finish();
        let openxc7 = result?;
        println!("Installed and activated openXC7 {}", openxc7.version);
    }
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
            "artix7" => Profile::Artix7,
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
    let cancel = CancelToken::default();
    let handler = cancel.clone();
    // Ctrl-C cancels the install; the previous active toolchain is left untouched.
    let _ = ctrlc::set_handler(move || handler.cancel());
    install_release_with_cancel(release, profiles, force, &cancel)
}

fn install_release_with_cancel(
    release: &Release,
    profiles: &[Profile],
    force: bool,
    cancel: &CancelToken,
) -> Result<Installed, Box<dyn Error>> {
    let store = Store::user();
    let progress = LineProgress::default();
    let installer = Installer {
        store: &store,
        activate: true,
        force,
    };
    let result = installer.install(release, profiles, &progress, cancel);
    progress.finish();
    Ok(result?)
}

fn update(args: &[String]) -> Result<i32, Box<dyn Error>> {
    let check_only = parse_update_flag(args)?;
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
    // A dev install that is at least as new also counts as up to date.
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
        .unwrap_or_else(|| {
            default_profiles_for_host().unwrap_or_else(|_| vec![Profile::Sim, Profile::Ice40])
        });
    let installed = install_release(&release, &profiles, false)?;
    println!(
        "Updated to {} ({}). The previous version is kept; roll back with `alchitry toolchain use <id>`.",
        installed.id, installed.release.date
    );
    Ok(0)
}

fn use_install(args: &[String]) -> Result<i32, Box<dyn Error>> {
    let [id] = args else {
        return Err(toolchain_usage_error().into());
    };
    let user = Store::user();
    if user.list().iter().any(|install| &install.id == id) {
        user.set_active(id)?;
        println!("Activated {id}");
        return Ok(0);
    }
    // Dev installs are used when no user install is active.
    for store in stores().into_iter().skip(1) {
        if store.list().iter().any(|install| &install.id == id) {
            store.set_active(id)?;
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
        return Err(toolchain_usage_error().into());
    };
    Store::user().remove(id)?;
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

#[cfg(test)]
mod tests {
    use alchitry_toolchain::Profile;

    #[cfg(unix)]
    use super::paths_match;
    use super::{ToolAction, parse_profiles, parse_tool_action};

    #[test]
    fn parse_profiles_deduplicates_trims_and_rejects_empty_or_unknown() {
        assert_eq!(
            parse_profiles(" sim , ice40, sim , artix7 ").unwrap(),
            vec![Profile::Sim, Profile::Ice40, Profile::Artix7]
        );
        assert_eq!(parse_profiles("ice40,").unwrap(), vec![Profile::Ice40]);
        assert!(parse_profiles("").is_err());
        assert!(parse_profiles(" , , ").is_err());
        assert!(parse_profiles("sim,bogus").is_err());
    }

    #[test]
    fn tool_command_accepts_only_status_and_install() {
        assert_eq!(
            parse_tool_action(&["status".to_owned()]).unwrap(),
            ToolAction::Status
        );
        assert_eq!(
            parse_tool_action(&["install".to_owned()]).unwrap(),
            ToolAction::Install
        );
        assert!(parse_tool_action(&[]).is_err());
        assert!(parse_tool_action(&["remove".to_owned()]).is_err());
        assert!(parse_tool_action(&["install".to_owned(), "--force".to_owned()]).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn paths_match_handles_symlinks() {
        let base =
            std::env::temp_dir().join(format!("alchitry-paths-match-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let real = base.join("real");
        let link = base.join("link");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let canonical = real.canonicalize().unwrap();
        assert!(paths_match(&canonical, &link));
        assert!(paths_match(&link, &canonical));
        let _ = std::fs::remove_dir_all(&base);
    }
}
