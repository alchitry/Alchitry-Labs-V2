use alchitry_toolchain::{
    CancelToken, InstallKind, InstallStage, Installed, Installer, OssCadLatest, Pinned, Profile,
    Progress, Release, ReleaseSource, Toolchain, check_updates, install_ty, locate_ty,
};

use super::{
    Component, Request, Stores, ToolchainAction, ToolchainEvent, ToolchainProgress,
    snapshot::{all_installs, artix7_info, ty_info},
};

pub(super) fn run_action(
    stores: &Stores,
    request: &Request,
    events: &async_channel::Sender<ToolchainEvent>,
    last_base_candidate: &mut Option<Release>,
) -> Result<String, String> {
    let progress = EventProgress(events.clone());
    match &request.action {
        ToolchainAction::Install(Component::Base) => {
            let release = Pinned.latest().map_err(|error| error.to_string())?;
            let installed = install_release(
                stores,
                &release,
                &base_profiles(stores),
                &progress,
                &request.cancel,
            )?;
            *last_base_candidate = None;
            Ok(format!(
                "Installed and activated {} ({})",
                installed.id, installed.release.date
            ))
        }
        ToolchainAction::Install(Component::Artix7) => {
            install_artix7(stores, &progress, &request.cancel)
        }
        ToolchainAction::Install(Component::Ty) => {
            install_ty(&progress, &request.cancel).map_err(|error| error.to_string())?;
            Ok("Installed Ty. Open projects will use it on the next Python edit.".to_owned())
        }
        ToolchainAction::CheckUpdates(Component::Base) => {
            check_base_updates(stores, last_base_candidate, &progress)
        }
        ToolchainAction::CheckUpdates(Component::Artix7) => Ok(check_artix7_updates(stores)),
        ToolchainAction::CheckUpdates(Component::Ty) => Ok(check_ty_updates()),
        ToolchainAction::Update(Component::Base) => {
            if last_base_candidate.is_none() {
                check_base_updates(stores, last_base_candidate, &progress)?;
            }
            let Some(release) = last_base_candidate.clone() else {
                return Ok("The base open source toolchain is up to date.".to_owned());
            };
            let installed = install_release(
                stores,
                &release,
                &base_profiles(stores),
                &progress,
                &request.cancel,
            )?;
            *last_base_candidate = None;
            Ok(format!(
                "Updated and activated {} ({}).",
                installed.id, installed.release.date
            ))
        }
        ToolchainAction::Update(Component::Artix7) => {
            if !artix7_info(stores).update_available {
                return Ok("The Artix-7 open source tools are up to date.".to_owned());
            }
            install_artix7(stores, &progress, &request.cancel)
        }
        ToolchainAction::Update(Component::Ty) => {
            if !ty_info().update_available {
                return Ok("Ty is up to date or externally managed.".to_owned());
            }
            install_ty(&progress, &request.cancel).map_err(|error| error.to_string())?;
            Ok("Updated Ty. Open projects will use it on the next Python edit.".to_owned())
        }
        ToolchainAction::InstallLatest => {
            let release = OssCadLatest::default()
                .latest()
                .map_err(|error| error.to_string())?;
            let installed = install_release(
                stores,
                &release,
                &base_profiles(stores),
                &progress,
                &request.cancel,
            )?;
            *last_base_candidate = None;
            Ok(format!(
                "Installed and activated latest {} ({})",
                installed.id, installed.release.date
            ))
        }
        ToolchainAction::InstallAll => {
            let mut messages = Vec::new();
            if active_for_stores(stores).is_none() {
                let release = Pinned.latest().map_err(|error| error.to_string())?;
                let installed = install_release(
                    stores,
                    &release,
                    &[Profile::Ice40],
                    &progress,
                    &request.cancel,
                )?;
                messages.push(format!("base {}", installed.release.date));
            }
            let artix = artix7_info(stores);
            if artix.supported && artix.installed.is_none() {
                messages.push(install_artix7(stores, &progress, &request.cancel)?);
            }
            if locate_ty().is_none() {
                install_ty(&progress, &request.cancel).map_err(|error| error.to_string())?;
                messages.push("Ty".to_owned());
            }
            if messages.is_empty() {
                Ok(
                    "All supported open source toolchain components are already installed."
                        .to_owned(),
                )
            } else {
                Ok(format!("Installed {}.", messages.join(", ")))
            }
        }
        ToolchainAction::CheckAll => {
            let base = check_base_updates(stores, last_base_candidate, &progress)?;
            let artix = check_artix7_updates(stores);
            let ty = check_ty_updates();
            Ok(format!("{base} {artix} {ty}"))
        }
        ToolchainAction::UpdateAll => {
            let mut messages = Vec::new();
            if let Some(release) = last_base_candidate.clone() {
                let installed = install_release(
                    stores,
                    &release,
                    &base_profiles(stores),
                    &progress,
                    &request.cancel,
                )?;
                messages.push(format!("base {}", installed.release.date));
                *last_base_candidate = None;
            } else if artix7_info(stores).update_available {
                messages.push(install_artix7(stores, &progress, &request.cancel)?);
            }
            if ty_info().update_available {
                install_ty(&progress, &request.cancel).map_err(|error| error.to_string())?;
                messages.push("Ty".to_owned());
            }
            if messages.is_empty() {
                Ok("No component updates are available.".to_owned())
            } else {
                Ok(format!("Updated {}.", messages.join(", ")))
            }
        }
        ToolchainAction::Use(id) => {
            stores
                .user
                .set_active(id)
                .map_err(|error| error.to_string())?;
            Ok(format!("Activated toolchain {id}."))
        }
        ToolchainAction::Remove(id) => {
            stores.user.remove(id).map_err(|error| error.to_string())?;
            Ok(format!("Removed toolchain {id}."))
        }
    }
}

fn install_release(
    stores: &Stores,
    release: &Release,
    profiles: &[Profile],
    progress: &dyn Progress,
    cancel: &CancelToken,
) -> Result<Installed, String> {
    drop(stores.user.try_lock().map_err(|error| error.to_string())?);
    Installer {
        store: &stores.user,
        activate: true,
        force: false,
    }
    .install(release, profiles, progress, cancel)
    .map_err(|error| error.to_string())
}

fn base_profiles(stores: &Stores) -> Vec<Profile> {
    active_for_stores(stores)
        .map(|installed| installed.profiles)
        .unwrap_or_else(|| vec![Profile::Ice40])
}

pub(super) fn active_for_stores(stores: &Stores) -> Option<Installed> {
    if std::env::var_os("ALCHITRY_TOOLCHAIN").is_some() {
        return Toolchain::locate()
            .ok()
            .map(|toolchain| toolchain.installed);
    }
    stores
        .user
        .active()
        .or_else(|| {
            stores
                .bundled
                .as_ref()
                .and_then(|store| store.list().into_iter().next())
        })
        .or_else(|| stores.dev.list().into_iter().next())
}

fn install_artix7(
    stores: &Stores,
    progress: &dyn Progress,
    cancel: &CancelToken,
) -> Result<String, String> {
    let active = active_for_stores(stores);
    let release = active
        .as_ref()
        .filter(|installed| matches!(installed.kind, InstallKind::User | InstallKind::Bundled))
        .map(|installed| Ok(installed.release.clone()))
        .unwrap_or_else(|| Pinned.latest())
        .map_err(|error| error.to_string())?;
    let mut profiles = active
        .map(|installed| installed.profiles)
        .unwrap_or_else(|| vec![Profile::Ice40]);
    if !profiles.contains(&Profile::Artix7) {
        profiles.push(Profile::Artix7);
    }
    let installed = install_release(stores, &release, &profiles, progress, cancel)?;
    Ok(format!(
        "Artix-7 tools installed with {} ({})",
        installed.id, installed.release.date
    ))
}

fn check_base_updates(
    stores: &Stores,
    last_base_candidate: &mut Option<Release>,
    progress: &dyn Progress,
) -> Result<String, String> {
    let mut candidate = check_updates(&Pinned, &stores.user).map_err(|error| error.to_string())?;
    match check_updates(&OssCadLatest::default(), &stores.user) {
        Ok(Some(latest))
            if candidate
                .as_ref()
                .is_none_or(|pinned| latest.date > pinned.date) =>
        {
            candidate = Some(latest);
        }
        Ok(_) => {}
        Err(error) => progress.log(&format!("Could not check OSS CAD Suite releases: {error}")),
    }
    let newest_installed = all_installs(stores)
        .into_iter()
        .map(|install| install.release.date)
        .max();
    *last_base_candidate = candidate.filter(|release| {
        newest_installed
            .as_ref()
            .is_none_or(|installed| release.date > *installed)
    });
    Ok(last_base_candidate.as_ref().map_or_else(
        || "The base open source tools are up to date.".to_owned(),
        |release| format!("Base open source tools update available: {}.", release.date),
    ))
}

fn check_artix7_updates(stores: &Stores) -> String {
    let info = artix7_info(stores);
    if !info.supported {
        "Artix-7 tools are not supported on this platform.".to_owned()
    } else if info.update_available {
        format!(
            "Artix-7 tools update available: {}.",
            info.pinned.unwrap_or_default()
        )
    } else if info.installed.is_none() {
        "Artix-7 tools are not installed.".to_owned()
    } else {
        "Artix-7 tools are up to date.".to_owned()
    }
}

fn check_ty_updates() -> String {
    let info = ty_info();
    if info.update_available {
        format!("Ty update available: {}.", info.pinned.unwrap_or_default())
    } else if info.path.is_none() {
        "Ty is not installed.".to_owned()
    } else if info.managed {
        "Ty is up to date.".to_owned()
    } else {
        "Ty is externally managed and cannot be updated here.".to_owned()
    }
}

struct EventProgress(async_channel::Sender<ToolchainEvent>);

impl EventProgress {
    fn send(&self, progress: ToolchainProgress) {
        let _ = self.0.try_send(ToolchainEvent::Progress(progress));
    }
}

impl Progress for EventProgress {
    fn stage(&self, stage: InstallStage) {
        self.send(ToolchainProgress {
            stage: Some(
                match stage {
                    InstallStage::Download => "Downloading",
                    InstallStage::Verify => "Verifying download",
                    InstallStage::Extract => "Extracting",
                    InstallStage::Trim => "Preparing tools",
                    InstallStage::Smoke => "Checking tools",
                    InstallStage::Activate => "Activating",
                }
                .to_owned(),
            ),
            bytes_done: None,
            bytes_total: None,
            log: None,
        });
    }

    fn bytes(&self, done: u64, total: Option<u64>) {
        self.send(ToolchainProgress {
            stage: None,
            bytes_done: Some(done),
            bytes_total: total,
            log: None,
        });
    }

    fn log(&self, line: &str) {
        self.send(ToolchainProgress {
            stage: None,
            bytes_done: None,
            bytes_total: None,
            log: Some(line.to_owned()),
        });
    }
}
