use std::{path::PathBuf, thread};

use alchitry_toolchain::{
    CancelToken, InstallKind, InstallStage, Installed, Installer, OssCadLatest, Pinned, Platform,
    Profile, Progress, Release, ReleaseSource, Store, Toolchain, TySource, check_updates,
    install_ty, locate_ty, openxc7_release, supported_profiles, ty_version, ty_version_of,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ToolchainInstall {
    pub id: String,
    pub date: String,
    pub openxc7: Option<String>,
    pub kind: InstallKind,
    pub root: PathBuf,
    pub profiles: Vec<Profile>,
    pub active: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ToolchainSnapshot {
    pub active: Option<ToolchainInstall>,
    pub installs: Vec<ToolchainInstall>,
    pub artix7: Artix7Info,
    pub ty: TyInfo,
    pub base_update: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Artix7Info {
    pub supported: bool,
    pub pinned: Option<String>,
    pub installed: Option<String>,
    pub update_available: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TyInfo {
    pub path: Option<PathBuf>,
    pub source: Option<String>,
    pub version: Option<String>,
    pub pinned: Option<String>,
    pub managed: bool,
    pub update_available: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Component {
    Base,
    Artix7,
    Ty,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ToolchainAction {
    Install(Component),
    CheckUpdates(Component),
    Update(Component),
    InstallLatest,
    InstallAll,
    CheckAll,
    UpdateAll,
    Use(String),
    Remove(String),
}

#[derive(Clone, Debug)]
pub(crate) struct ToolchainProgress {
    pub stage: Option<String>,
    pub bytes_done: Option<u64>,
    pub bytes_total: Option<u64>,
    pub log: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) enum ToolchainEvent {
    Progress(ToolchainProgress),
    Completed {
        message: String,
        snapshot: ToolchainSnapshot,
    },
    Failed {
        message: String,
        snapshot: ToolchainSnapshot,
    },
}

struct Stores {
    user: Store,
    bundled: Option<Store>,
    dev: Store,
}

struct Request {
    action: ToolchainAction,
    cancel: CancelToken,
}

pub(crate) struct ToolchainManager {
    stores: Stores,
    requests: async_channel::Sender<Request>,
    request_receiver: async_channel::Receiver<Request>,
    event_sender: async_channel::Sender<ToolchainEvent>,
    events: async_channel::Receiver<ToolchainEvent>,
    cancel: Option<CancelToken>,
    worker: Option<thread::JoinHandle<()>>,
}

impl ToolchainManager {
    pub fn new() -> Self {
        Self::with_stores(Store::user(), Store::bundled(), Store::dev())
    }

    fn with_stores(user: Store, bundled: Option<Store>, dev: Store) -> Self {
        let stores = Stores { user, bundled, dev };
        let (request_sender, request_receiver) = async_channel::unbounded::<Request>();
        let (event_sender, events) = async_channel::unbounded();
        Self {
            stores,
            requests: request_sender,
            request_receiver,
            event_sender,
            events,
            cancel: None,
            worker: None,
        }
    }

    pub fn snapshot(&self) -> ToolchainSnapshot {
        snapshot_for_stores(
            &self.stores,
            Toolchain::locate()
                .ok()
                .map(|toolchain| toolchain.installed),
        )
    }

    pub fn events(&self) -> async_channel::Receiver<ToolchainEvent> {
        self.events.clone()
    }

    pub fn start(&mut self, action: ToolchainAction) -> Result<(), String> {
        if self.cancel.is_some() {
            return Err("A toolchain operation is already in progress.".to_owned());
        }
        self.start_worker()?;
        let cancel = CancelToken::default();
        self.requests
            .try_send(Request {
                action,
                cancel: cancel.clone(),
            })
            .map_err(|error| error.to_string())?;
        self.cancel = Some(cancel);
        Ok(())
    }

    pub fn cancel(&self) {
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
    }

    pub fn finish_operation(&mut self) {
        self.cancel = None;
    }

    fn start_worker(&mut self) -> Result<(), String> {
        if self.worker.is_some() {
            return Ok(());
        }
        let request_receiver = self.request_receiver.clone();
        let stores = Stores {
            user: self.stores.user.clone(),
            bundled: self.stores.bundled.clone(),
            dev: self.stores.dev.clone(),
        };
        let event_sender = self.event_sender.clone();
        self.worker = Some(
            thread::Builder::new()
                .name("alchitry-toolchain-manager".to_owned())
                .spawn(move || {
                    let mut last_base_candidate = None;
                    while let Ok(request) = request_receiver.recv_blocking() {
                        let result =
                            run_action(&stores, &request, &event_sender, &mut last_base_candidate);
                        let mut snapshot = snapshot_for_stores(
                            &stores,
                            Toolchain::locate()
                                .ok()
                                .map(|toolchain| toolchain.installed),
                        );
                        snapshot.base_update = last_base_candidate
                            .as_ref()
                            .map(|release: &Release| release.date.clone());
                        let event = match result {
                            Ok(message) => ToolchainEvent::Completed { message, snapshot },
                            Err(error) => ToolchainEvent::Failed {
                                message: error,
                                snapshot,
                            },
                        };
                        let _ = event_sender.send_blocking(event);
                    }
                })
                .map_err(|error| error.to_string())?,
        );
        Ok(())
    }
}

impl Drop for ToolchainManager {
    fn drop(&mut self) {
        self.cancel();
        self.requests.close();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn run_action(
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

fn active_for_stores(stores: &Stores) -> Option<Installed> {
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

fn snapshot_for_stores(stores: &Stores, located: Option<Installed>) -> ToolchainSnapshot {
    let active = located
        .as_ref()
        .map(|installed| installed_info(installed, true));
    let active_key = active
        .as_ref()
        .map(|installed| (installed.kind, installed.root.clone()));
    let mut installs = all_installs(stores)
        .iter()
        .map(|installed| {
            let is_active = active_key
                .as_ref()
                .is_some_and(|(kind, root)| *kind == installed.kind && root == &installed.root);
            installed_info(installed, is_active)
        })
        .collect::<Vec<_>>();
    installs.sort_by(|left, right| {
        right
            .date
            .cmp(&left.date)
            .then_with(|| left.id.cmp(&right.id))
    });
    ToolchainSnapshot {
        active,
        installs,
        artix7: artix7_info_for_active(located.as_ref()),
        ty: ty_info(),
        base_update: None,
    }
}

fn all_installs(stores: &Stores) -> Vec<Installed> {
    let mut installs = stores.user.list();
    if let Some(bundled) = &stores.bundled {
        installs.extend(bundled.list());
    }
    installs.extend(stores.dev.list());
    installs
}

fn installed_info(installed: &Installed, active: bool) -> ToolchainInstall {
    ToolchainInstall {
        id: installed.id.clone(),
        date: installed.release.date.clone(),
        openxc7: installed.openxc7.clone(),
        kind: installed.kind,
        root: installed.root.clone(),
        profiles: installed.profiles.clone(),
        active,
    }
}

fn artix7_info(stores: &Stores) -> Artix7Info {
    artix7_info_for_active(active_for_stores(stores).as_ref())
}

fn artix7_info_for_active(active: Option<&Installed>) -> Artix7Info {
    let supported = Platform::host()
        .ok()
        .and_then(|platform| supported_profiles(platform).ok())
        .is_some_and(|profiles| profiles.contains(&Profile::Artix7));
    let pinned = supported.then(|| openxc7_release().ok()).flatten();
    let installed = active
        .filter(|toolchain| toolchain.profiles.contains(&Profile::Artix7))
        .and_then(|toolchain| toolchain.openxc7.clone());
    let update_available = installed
        .as_ref()
        .zip(pinned.as_ref())
        .is_some_and(|(installed, pinned)| installed != pinned);
    Artix7Info {
        supported,
        pinned,
        installed,
        update_available,
    }
}

fn ty_info() -> TyInfo {
    let pinned = ty_version().ok();
    let binary = locate_ty();
    let path = binary.as_ref().map(|binary| binary.path.clone());
    let managed = binary
        .as_ref()
        .is_some_and(|binary| binary.source == TySource::Managed);
    let source = binary.as_ref().map(|binary| {
        match binary.source {
            TySource::Env => "ALCHITRY_TY environment override",
            TySource::User => "PATH",
            TySource::Managed => "managed installation",
        }
        .to_owned()
    });
    let version = path.as_deref().and_then(ty_version_of);
    let update_available = managed
        && version
            .as_ref()
            .zip(pinned.as_ref())
            .is_some_and(|(version, pinned)| version_is_older(version, pinned));
    TyInfo {
        path,
        source,
        version,
        pinned,
        managed,
        update_available,
    }
}

fn version_is_older(version: &str, pinned: &str) -> bool {
    let parts = |version: &str| {
        version
            .split('.')
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect::<Vec<_>>()
    };
    parts(version) < parts(pinned)
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use alchitry_toolchain::{
        InstallKind, Platform, Profile, Release, SmokeReport, Store, supported_profiles,
    };

    use super::{Stores, ToolchainAction, ToolchainEvent, ToolchainManager, snapshot_for_stores};

    fn temp_store(name: &str) -> Store {
        let root = std::env::temp_dir().join(format!(
            "alchitry-gui-toolchain-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        Store::at(root, InstallKind::User)
    }

    fn install(store: &Store, id: &str, date: &str) {
        install_with_profiles(store, id, date, vec![Profile::Ice40], None);
    }

    fn install_with_profiles(
        store: &Store,
        id: &str,
        date: &str,
        profiles: Vec<Profile>,
        openxc7: Option<&str>,
    ) {
        let root = store.root().join(id);
        fs::create_dir_all(&root).unwrap();
        let installed = alchitry_toolchain::Installed {
            id: id.to_owned(),
            root: root.clone(),
            kind: store.kind(),
            release: Release {
                id: id.to_owned(),
                date: date.to_owned(),
                platform: "linux-x64".to_owned(),
                url: String::new(),
                sha256: String::new(),
                size: 0,
            },
            profiles,
            openxc7: openxc7.map(str::to_owned),
            size_bytes: 0,
            smoke: SmokeReport::default(),
            installed_at: "0".to_owned(),
        };
        fs::write(
            root.join("toolchain.json"),
            serde_json::to_vec(&installed).unwrap(),
        )
        .unwrap();
    }

    fn wait_for_result(manager: &ToolchainManager) -> ToolchainEvent {
        loop {
            let event = manager.events().recv_blocking().unwrap();
            if !matches!(event, ToolchainEvent::Progress(_)) {
                return event;
            }
        }
    }

    #[test]
    fn snapshot_lists_install_metadata_and_marks_located_install_active() {
        let user = temp_store("snapshot");
        install(&user, "older", "2026-01-01");
        install(&user, "current", "2026-12-01");
        user.set_active("current").unwrap();
        let installed = user.active().unwrap();
        let stores = Stores {
            user: user.clone(),
            bundled: None,
            dev: Store::at(PathBuf::from("/not-a-real-dev-store"), InstallKind::Dev),
        };

        let snapshot = snapshot_for_stores(&stores, Some(installed));
        assert_eq!(snapshot.active.as_ref().unwrap().id, "current");
        assert!(snapshot.active.as_ref().unwrap().active);
        assert_eq!(snapshot.installs.len(), 2);
        assert!(snapshot.installs[0].active);
        assert_eq!(snapshot.installs[0].profiles, [Profile::Ice40]);
        assert!(snapshot.artix7.installed.is_none());
        let _ = fs::remove_dir_all(user.root());
    }

    #[test]
    fn snapshot_reports_artix7_update_when_active_openxc7_is_old() {
        let platform = Platform::host().unwrap();
        if !supported_profiles(platform)
            .unwrap()
            .contains(&Profile::Artix7)
        {
            return;
        }
        let user = temp_store("artix7-snapshot");
        install_with_profiles(
            &user,
            "artix7",
            "2026-12-01",
            vec![Profile::Ice40, Profile::Artix7],
            Some("1900-01-01"),
        );
        user.set_active("artix7").unwrap();
        let stores = Stores {
            user: user.clone(),
            bundled: None,
            dev: Store::at("/not-a-real-dev-store", InstallKind::Dev),
        };

        let snapshot = snapshot_for_stores(&stores, user.active());
        assert_eq!(snapshot.artix7.installed.as_deref(), Some("1900-01-01"));
        assert!(snapshot.artix7.update_available);
        let _ = fs::remove_dir_all(user.root());
    }

    #[test]
    fn manager_switches_and_removes_user_installs() {
        let user = temp_store("operations");
        install(&user, "first", "2026-01-01");
        install(&user, "second", "2026-12-01");
        user.set_active("first").unwrap();
        let mut manager = ToolchainManager::with_stores(
            user.clone(),
            None,
            Store::at("/not-a-real-dev-store", InstallKind::Dev),
        );

        manager
            .start(ToolchainAction::Use("second".to_owned()))
            .unwrap();
        assert!(matches!(
            wait_for_result(&manager),
            ToolchainEvent::Completed { .. }
        ));
        manager.finish_operation();
        assert_eq!(user.active().unwrap().id, "second");

        manager
            .start(ToolchainAction::Remove("first".to_owned()))
            .unwrap();
        assert!(matches!(
            wait_for_result(&manager),
            ToolchainEvent::Completed { .. }
        ));
        manager.finish_operation();
        assert_eq!(user.list().len(), 1);
        assert_eq!(user.active().unwrap().id, "second");
        let _ = fs::remove_dir_all(user.root());
    }

    #[test]
    fn active_user_install_cannot_be_removed_and_manager_releases_busy_state() {
        let user = temp_store("active-remove");
        install(&user, "active", "2026-12-01");
        user.set_active("active").unwrap();
        let mut manager = ToolchainManager::with_stores(
            user.clone(),
            None,
            Store::at("/not-a-real-dev-store", InstallKind::Dev),
        );
        manager
            .start(ToolchainAction::Remove("active".to_owned()))
            .unwrap();
        assert!(matches!(
            wait_for_result(&manager),
            ToolchainEvent::Failed { .. }
        ));
        manager.finish_operation();
        manager
            .start(ToolchainAction::Use("active".to_owned()))
            .unwrap();
        assert!(matches!(
            wait_for_result(&manager),
            ToolchainEvent::Completed { .. }
        ));
        manager.finish_operation();
        let _ = fs::remove_dir_all(user.root());
    }
}
