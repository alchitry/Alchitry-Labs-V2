use alchitry_toolchain::{
    CancelToken, InstallStage, Installed, InstalledOpenXc7, Installer, OssCadLatest, Pinned,
    Profile, Progress, Release, ReleaseSource, Toolchain, check_updates, default_profiles_for_host,
    install_git_to, install_openxc7_to, install_ty_to, locate_openxc7_in,
};

use super::{
    PackageId, Request, Stores, ToolchainAction, ToolchainEvent, ToolchainProgress,
    snapshot::{all_oss_cad_installs, git_snapshot, openxc7_snapshot, ty_snapshot},
};

pub(super) fn run_action(
    stores: &Stores,
    request: &Request,
    events: &async_channel::Sender<ToolchainEvent>,
    last_oss_cad_candidate: &mut Option<Release>,
) -> Result<String, String> {
    let progress = EventProgress(events.clone());
    match &request.action {
        ToolchainAction::Install(PackageId::OssCad) => {
            let release = Pinned.latest().map_err(|error| error.to_string())?;
            let installed = install_oss_cad(stores, &release, &progress, &request.cancel)?;
            *last_oss_cad_candidate = None;
            Ok(format!(
                "Downloaded and activated OSS CAD Suite {}.",
                installed.release.date
            ))
        }
        ToolchainAction::Install(PackageId::OpenXc7) => {
            let installed = install_openxc7_to(&stores.openxc7_user, &progress, &request.cancel)
                .map_err(|error| error.to_string())?;
            Ok(format!(
                "Downloaded and activated openXC7 {}.",
                installed.version
            ))
        }
        ToolchainAction::Install(PackageId::Ty) => {
            install_ty_to(&stores.ty_user, &progress, &request.cancel)
                .map_err(|error| error.to_string())?;
            Ok("Downloaded and activated Ty.".to_owned())
        }
        ToolchainAction::Install(PackageId::Git) => {
            install_git_to(&stores.git_user, &progress, &request.cancel)
                .map_err(|error| error.to_string())?;
            Ok("Downloaded and activated Git.".to_owned())
        }
        ToolchainAction::Update(PackageId::OssCad) => {
            if last_oss_cad_candidate.is_none() {
                check_oss_cad_updates(stores, last_oss_cad_candidate, &progress)?;
            }
            let Some(release) = last_oss_cad_candidate.clone() else {
                return Ok("OSS CAD Suite is already up to date.".to_owned());
            };
            let installed = install_oss_cad(stores, &release, &progress, &request.cancel)?;
            *last_oss_cad_candidate = None;
            Ok(format!(
                "Updated and activated OSS CAD Suite {}.",
                installed.release.date
            ))
        }
        ToolchainAction::Update(PackageId::OpenXc7) => {
            let info = openxc7_snapshot(stores, active_openxc7(stores).as_ref());
            if info.update_available.is_none() {
                return Ok("openXC7 is already up to date.".to_owned());
            }
            let installed = install_openxc7_to(&stores.openxc7_user, &progress, &request.cancel)
                .map_err(|error| error.to_string())?;
            Ok(format!(
                "Updated and activated openXC7 {}.",
                installed.version
            ))
        }
        ToolchainAction::Update(PackageId::Ty) => {
            let info = ty_snapshot(stores);
            if info.update_available.is_none() {
                return Ok("Ty is up to date or externally managed.".to_owned());
            }
            install_ty_to(&stores.ty_user, &progress, &request.cancel)
                .map_err(|error| error.to_string())?;
            Ok("Updated and activated Ty.".to_owned())
        }
        ToolchainAction::Update(PackageId::Git) => {
            let info = git_snapshot(stores);
            if info.update_available.is_none() {
                return Ok("Git is up to date or externally managed.".to_owned());
            }
            install_git_to(&stores.git_user, &progress, &request.cancel)
                .map_err(|error| error.to_string())?;
            Ok("Updated and activated Git.".to_owned())
        }
        ToolchainAction::Use { package, id } => activate_package(stores, *package, id),
        ToolchainAction::Remove { package, id } => remove_package(stores, *package, id),
        ToolchainAction::CheckAll => {
            let mut updates = Vec::new();
            if let Some(date) = check_oss_cad_updates(stores, last_oss_cad_candidate, &progress)? {
                updates.push(format!("OSS CAD Suite {date}"));
            }
            if let Some(version) =
                openxc7_snapshot(stores, active_openxc7(stores).as_ref()).update_available
            {
                updates.push(format!("openXC7 {version}"));
            }
            if let Some(version) = ty_snapshot(stores).update_available {
                updates.push(format!("Ty {version}"));
            }
            if let Some(version) = git_snapshot(stores).update_available {
                updates.push(format!("Git {version}"));
            }
            if updates.is_empty() {
                Ok("All downloaded packages are up to date.".to_owned())
            } else {
                Ok(format!("Updates available: {}.", updates.join(", ")))
            }
        }
        ToolchainAction::InstallMissing => {
            let mut installed_names = Vec::new();
            if active_oss_cad(stores).is_none() {
                let release = Pinned.latest().map_err(|error| error.to_string())?;
                let installed = install_oss_cad(stores, &release, &progress, &request.cancel)?;
                *last_oss_cad_candidate = None;
                installed_names.push(format!("OSS CAD Suite {}", installed.release.date));
            }
            let openxc7 = openxc7_snapshot(stores, active_openxc7(stores).as_ref());
            if openxc7.supported && !openxc7.is_installed() {
                let installed =
                    install_openxc7_to(&stores.openxc7_user, &progress, &request.cancel)
                        .map_err(|error| error.to_string())?;
                installed_names.push(format!("openXC7 {}", installed.version));
            }
            let ty = ty_snapshot(stores);
            if ty.supported && !ty.is_installed() {
                install_ty_to(&stores.ty_user, &progress, &request.cancel)
                    .map_err(|error| error.to_string())?;
                installed_names.push("Ty".to_owned());
            }
            let git = git_snapshot(stores);
            if git.supported && !git.is_installed() {
                install_git_to(&stores.git_user, &progress, &request.cancel)
                    .map_err(|error| error.to_string())?;
                installed_names.push("Git".to_owned());
            }
            if installed_names.is_empty() {
                Ok("All supported packages are already downloaded.".to_owned())
            } else {
                Ok(format!("Downloaded {}.", installed_names.join(", ")))
            }
        }
        ToolchainAction::UpdateAll => {
            let mut updated = Vec::new();
            let oss_candidate = last_oss_cad_candidate.clone().or_else(|| {
                let pinned = Pinned.latest().ok()?;
                let newest = all_oss_cad_installs(stores)
                    .into_iter()
                    .map(|install| install.release.date)
                    .max();
                newest
                    .is_some_and(|newest| pinned.date > newest)
                    .then_some(pinned)
            });
            if let Some(release) = oss_candidate {
                let installed = install_oss_cad(stores, &release, &progress, &request.cancel)?;
                *last_oss_cad_candidate = None;
                updated.push(format!("OSS CAD Suite {}", installed.release.date));
            }
            if openxc7_snapshot(stores, active_openxc7(stores).as_ref())
                .update_available
                .is_some()
            {
                let installed =
                    install_openxc7_to(&stores.openxc7_user, &progress, &request.cancel)
                        .map_err(|error| error.to_string())?;
                updated.push(format!("openXC7 {}", installed.version));
            }
            if ty_snapshot(stores).update_available.is_some() {
                install_ty_to(&stores.ty_user, &progress, &request.cancel)
                    .map_err(|error| error.to_string())?;
                updated.push("Ty".to_owned());
            }
            if git_snapshot(stores).update_available.is_some() {
                install_git_to(&stores.git_user, &progress, &request.cancel)
                    .map_err(|error| error.to_string())?;
                updated.push("Git".to_owned());
            }
            if updated.is_empty() {
                Ok("No package updates are available.".to_owned())
            } else {
                Ok(format!("Updated {}.", updated.join(", ")))
            }
        }
    }
}

fn activate_package(stores: &Stores, package: PackageId, id: &str) -> Result<String, String> {
    match package {
        PackageId::OssCad => {
            if stores
                .oss_cad_user
                .list()
                .iter()
                .any(|install| install.id == id)
            {
                stores
                    .oss_cad_user
                    .set_active(id)
                    .map_err(|error| error.to_string())?;
            } else {
                stores
                    .oss_cad_user
                    .clear_active()
                    .map_err(|error| error.to_string())?;
            }
            Ok("Switched active OSS CAD Suite version.".to_owned())
        }
        PackageId::OpenXc7 => {
            if stores
                .openxc7_user
                .list()
                .iter()
                .any(|install| install.version == id)
            {
                stores
                    .openxc7_user
                    .set_active(id)
                    .map_err(|error| error.to_string())?;
            } else {
                stores
                    .openxc7_user
                    .clear_active()
                    .map_err(|error| error.to_string())?;
            }
            Ok(format!("Activated openXC7 {id}."))
        }
        PackageId::Ty => {
            stores
                .ty_user
                .set_active(id)
                .map_err(|error| error.to_string())?;
            Ok(format!("Activated Ty {id}."))
        }
        PackageId::Git => {
            stores
                .git_user
                .set_active(id)
                .map_err(|error| error.to_string())?;
            Ok(format!("Activated Git {id}."))
        }
    }
}

fn remove_package(stores: &Stores, package: PackageId, id: &str) -> Result<String, String> {
    match package {
        PackageId::OssCad => {
            stores
                .oss_cad_user
                .remove(id)
                .map_err(|error| error.to_string())?;
            Ok("Removed OSS CAD Suite download.".to_owned())
        }
        PackageId::OpenXc7 => {
            stores
                .openxc7_user
                .remove(id)
                .map_err(|error| error.to_string())?;
            Ok(format!("Removed openXC7 {id}."))
        }
        PackageId::Ty => {
            stores
                .ty_user
                .remove(id)
                .map_err(|error| error.to_string())?;
            Ok(format!("Removed Ty {id}."))
        }
        PackageId::Git => {
            stores
                .git_user
                .remove(id)
                .map_err(|error| error.to_string())?;
            Ok(format!("Removed Git {id}."))
        }
    }
}

fn install_oss_cad(
    stores: &Stores,
    release: &Release,
    progress: &dyn Progress,
    cancel: &CancelToken,
) -> Result<Installed, String> {
    let profiles =
        default_profiles_for_host().unwrap_or_else(|_| vec![Profile::Sim, Profile::Ice40]);
    drop(
        stores
            .oss_cad_user
            .try_lock()
            .map_err(|error| error.to_string())?,
    );
    Installer {
        store: &stores.oss_cad_user,
        activate: true,
        force: false,
    }
    .install(release, &profiles, progress, cancel)
    .map_err(|error| error.to_string())
}

pub(super) fn active_oss_cad(stores: &Stores) -> Option<Installed> {
    if stores.use_host_env && std::env::var_os("ALCHITRY_TOOLCHAIN").is_some() {
        return Toolchain::locate()
            .ok()
            .map(|toolchain| toolchain.installed);
    }
    stores.oss_cad_user.active().or_else(|| {
        stores
            .oss_cad_dev
            .active()
            .or_else(|| stores.oss_cad_dev.list().into_iter().next())
    })
}

pub(super) fn active_openxc7(stores: &Stores) -> Option<InstalledOpenXc7> {
    let env_override = stores
        .use_host_env
        .then(|| std::env::var_os("ALCHITRY_OPENXC7").map(std::path::PathBuf::from))
        .flatten();
    locate_openxc7_in(env_override, &stores.openxc7_user, &stores.openxc7_dev)
}

fn check_oss_cad_updates(
    stores: &Stores,
    last_candidate: &mut Option<Release>,
    progress: &dyn Progress,
) -> Result<Option<String>, String> {
    let mut candidate =
        check_updates(&Pinned, &stores.oss_cad_user).map_err(|error| error.to_string())?;
    match check_updates(&OssCadLatest::default(), &stores.oss_cad_user) {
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
    let newest_installed = all_oss_cad_installs(stores)
        .into_iter()
        .map(|install| install.release.date)
        .max();
    *last_candidate = candidate.filter(|release| {
        newest_installed
            .as_ref()
            .is_none_or(|installed| release.date > *installed)
    });
    Ok(last_candidate.as_ref().map(|release| release.date.clone()))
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

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use alchitry_toolchain::{
        GitStore, InstallKind, Installed, InstalledOpenXc7, OpenXc7Store, Platform, Profile,
        Release, SmokeReport, Store, TyStore,
    };

    use super::activate_package;
    use crate::services::toolchain::{PackageId, Stores};

    fn isolated_stores(tag: &str) -> (PathBuf, Stores) {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "alchitry-toolchain-act-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let stores = Stores {
            oss_cad_user: Store::at(root.join("oss-cad"), InstallKind::User),
            oss_cad_dev: Store::at(root.join("oss-cad-dev"), InstallKind::Dev),
            openxc7_user: OpenXc7Store::at(root.join("openxc7"), InstallKind::User),
            openxc7_dev: OpenXc7Store::at(root.join("openxc7-dev"), InstallKind::Dev),
            ty_user: TyStore::at(root.join("ty")),
            git_user: GitStore::at(root.join("git")),
            use_host_env: false,
        };
        (root, stores)
    }

    #[test]
    fn activate_package_clears_user_active_when_selecting_dev_install() {
        let (root, stores) = isolated_stores("dev-activate");
        let oss_dir = stores.oss_cad_user.root().join("user-oss");
        fs::create_dir_all(&oss_dir).unwrap();
        let installed_oss = Installed {
            id: "user-oss".to_owned(),
            root: oss_dir.clone(),
            kind: InstallKind::User,
            release: Release {
                id: "user-oss".to_owned(),
                date: "2026-01-01".to_owned(),
                platform: Platform::host().unwrap().key().to_owned(),
                url: String::new(),
                sha256: String::new(),
                size: 0,
            },
            profiles: vec![Profile::Sim, Profile::Ice40],
            size_bytes: 1024,
            smoke: SmokeReport::default(),
            installed_at: "0".to_owned(),
        };
        fs::write(
            oss_dir.join("toolchain.json"),
            serde_json::to_vec(&installed_oss).unwrap(),
        )
        .unwrap();
        stores.oss_cad_user.set_active("user-oss").unwrap();
        assert!(stores.oss_cad_user.active().is_some());

        activate_package(&stores, PackageId::OssCad, "dev-oss").unwrap();
        assert!(stores.oss_cad_user.active().is_none());

        let ox_dir = stores.openxc7_user.root().join("2026-01-01");
        fs::create_dir_all(&ox_dir).unwrap();
        stores
            .openxc7_user
            .write_install(&InstalledOpenXc7 {
                version: "2026-01-01".to_owned(),
                root: ox_dir,
                kind: InstallKind::User,
                platform: Platform::host().unwrap().key().to_owned(),
                size_bytes: 1024,
                installed_at: "0".to_owned(),
            })
            .unwrap();
        stores.openxc7_user.set_active("2026-01-01").unwrap();
        assert!(stores.openxc7_user.active().is_some());

        activate_package(&stores, PackageId::OpenXc7, "dev-ox").unwrap();
        assert!(stores.openxc7_user.active().is_none());

        let _ = fs::remove_dir_all(root);
    }
}
