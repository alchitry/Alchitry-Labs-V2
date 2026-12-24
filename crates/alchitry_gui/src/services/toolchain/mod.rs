mod actions;
mod snapshot;

use std::thread;

use alchitry_toolchain::{
    CancelToken, GitStore, OpenXc7Store, Release, Store, Toolchain, TyStore, locate_openxc7,
};
use gpui_kit::BackgroundExecutor;

use actions::run_action;
use snapshot::snapshot_for_stores;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PackageId {
    OssCad,
    OpenXc7,
    Ty,
    Git,
}

impl PackageId {
    pub(crate) const ALL: [Self; 4] = [Self::OssCad, Self::OpenXc7, Self::Ty, Self::Git];

    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::OssCad => "oss-cad",
            Self::OpenXc7 => "openxc7",
            Self::Ty => "ty",
            Self::Git => "git",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DownloadSource {
    User,
    Dev,
    Env,
    Path,
}

impl DownloadSource {
    pub(crate) const fn label(self, package: PackageId) -> &'static str {
        match self {
            Self::User => "User",
            Self::Dev => "Dev (target)",
            Self::Env => match package {
                PackageId::OssCad => "Env: ALCHITRY_TOOLCHAIN",
                PackageId::OpenXc7 => "Env: ALCHITRY_OPENXC7",
                PackageId::Ty => "Env: ALCHITRY_TY",
                PackageId::Git => "Env: ALCHITRY_GIT",
            },
            Self::Path => "System PATH",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DownloadedVersion {
    pub id: String,
    pub version: String,
    pub source: DownloadSource,
    pub size_bytes: u64,
    pub detail: Option<String>,
    pub active: bool,
    pub can_activate: bool,
    pub can_remove: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PackageSnapshot {
    pub supported: bool,
    pub pinned_version: Option<String>,
    pub update_available: Option<String>,
    pub active_version: Option<String>,
    pub active_source: Option<DownloadSource>,
    pub active_detail: Option<String>,
    pub downloads: Vec<DownloadedVersion>,
}

impl PackageSnapshot {
    pub(crate) fn is_installed(&self) -> bool {
        self.active_version.is_some() || !self.downloads.is_empty()
    }

    pub(crate) fn is_externally_active(&self) -> bool {
        matches!(
            self.active_source,
            Some(DownloadSource::Env | DownloadSource::Path)
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ToolchainSnapshot {
    pub oss_cad: PackageSnapshot,
    pub openxc7: PackageSnapshot,
    pub ty: PackageSnapshot,
    pub git: PackageSnapshot,
}

impl ToolchainSnapshot {
    pub(crate) fn package(&self, id: PackageId) -> &PackageSnapshot {
        match id {
            PackageId::OssCad => &self.oss_cad,
            PackageId::OpenXc7 => &self.openxc7,
            PackageId::Ty => &self.ty,
            PackageId::Git => &self.git,
        }
    }

    pub(crate) fn has_missing_supported(&self) -> bool {
        PackageId::ALL.iter().any(|&id| {
            let pkg = self.package(id);
            pkg.supported && !pkg.is_installed()
        })
    }

    pub(crate) fn has_any_update(&self) -> bool {
        PackageId::ALL.iter().any(|&id| {
            let pkg = self.package(id);
            pkg.supported && pkg.update_available.is_some()
        })
    }

    pub(crate) fn cu_backend_disabled_reason(&self) -> Option<&'static str> {
        if !self.oss_cad.supported {
            Some("OSS CAD Suite is not supported on this platform.")
        } else if !self.oss_cad.is_installed() {
            Some("Requires OSS CAD Suite to be downloaded.")
        } else {
            None
        }
    }

    pub(crate) fn au_pt_backend_disabled_reason(&self) -> Option<&'static str> {
        if !self.openxc7.supported {
            Some("openXC7 is not supported on this platform.")
        } else if !self.oss_cad.is_installed() && !self.openxc7.is_installed() {
            Some("Requires OSS CAD Suite and openXC7 to be downloaded.")
        } else if !self.oss_cad.is_installed() {
            Some("Requires OSS CAD Suite to be downloaded.")
        } else if !self.openxc7.is_installed() {
            Some("Requires openXC7 to be downloaded.")
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ToolchainAction {
    Install(PackageId),
    Update(PackageId),
    Use { package: PackageId, id: String },
    Remove { package: PackageId, id: String },
    CheckAll,
    InstallMissing,
    UpdateAll,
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

#[derive(Clone)]
pub(crate) struct Stores {
    pub(crate) oss_cad_user: Store,
    pub(crate) oss_cad_dev: Store,
    pub(crate) openxc7_user: OpenXc7Store,
    pub(crate) openxc7_dev: OpenXc7Store,
    pub(crate) ty_user: TyStore,
    pub(crate) git_user: GitStore,
    /// When false (unit/UI tests), snapshot resolves active tools strictly from the
    /// injected stores rather than probing the host environment or PATH.
    pub(crate) use_host_env: bool,
}

impl Stores {
    pub(crate) fn system() -> Self {
        Self {
            oss_cad_user: Store::user(),
            oss_cad_dev: Store::dev(),
            openxc7_user: OpenXc7Store::user(),
            openxc7_dev: OpenXc7Store::dev(),
            ty_user: TyStore::user(),
            git_user: GitStore::user(),
            use_host_env: true,
        }
    }
}

pub(super) struct Request {
    pub(super) action: ToolchainAction,
    pub(super) cancel: CancelToken,
}

pub(crate) struct ToolchainManager {
    stores: Stores,
    requests: async_channel::Sender<Request>,
    request_receiver: async_channel::Receiver<Request>,
    event_sender: async_channel::Sender<ToolchainEvent>,
    events: async_channel::Receiver<ToolchainEvent>,
    cancel: Option<CancelToken>,
    executor: Option<BackgroundExecutor>,
    worker_started: bool,
    worker_thread: Option<thread::JoinHandle<()>>,
}

impl ToolchainManager {
    pub fn new() -> Self {
        Self::with_stores(Stores::system())
    }

    pub(crate) fn with_stores(stores: Stores) -> Self {
        let (request_sender, request_receiver) = async_channel::unbounded::<Request>();
        let (event_sender, events) = async_channel::unbounded();
        Self {
            stores,
            requests: request_sender,
            request_receiver,
            event_sender,
            events,
            cancel: None,
            executor: None,
            worker_started: false,
            worker_thread: None,
        }
    }

    /// Attaches a GPUI [`BackgroundExecutor`] so toolchain operations run on
    /// GPUI's `spawn_dedicated` scheduler session (a dedicated OS thread in
    /// production, deterministic same-thread execution under `TestScheduler`).
    pub fn attach_executor(&mut self, executor: BackgroundExecutor) {
        self.executor = Some(executor);
    }

    pub fn snapshot(&self) -> ToolchainSnapshot {
        build_snapshot(&self.stores, None)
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
        if self.worker_started {
            return Ok(());
        }
        let request_receiver = self.request_receiver.clone();
        let stores = self.stores.clone();
        let event_sender = self.event_sender.clone();
        if let Some(executor) = &self.executor {
            executor
                .scheduler_executor()
                .spawn_dedicated(move |_| async move {
                    let mut last_oss_cad_candidate: Option<Release> = None;
                    while let Ok(request) = request_receiver.recv().await {
                        handle_toolchain_request(
                            &stores,
                            &request,
                            &event_sender,
                            &mut last_oss_cad_candidate,
                        );
                    }
                })
                .detach();
            self.worker_started = true;
            return Ok(());
        }
        self.worker_thread = Some(
            thread::Builder::new()
                .name("alchitry-toolchain-manager".to_owned())
                .spawn(move || {
                    let mut last_oss_cad_candidate: Option<Release> = None;
                    while let Ok(request) = request_receiver.recv_blocking() {
                        handle_toolchain_request(
                            &stores,
                            &request,
                            &event_sender,
                            &mut last_oss_cad_candidate,
                        );
                    }
                })
                .map_err(|error| error.to_string())?,
        );
        self.worker_started = true;
        Ok(())
    }
}

fn handle_toolchain_request(
    stores: &Stores,
    request: &Request,
    event_sender: &async_channel::Sender<ToolchainEvent>,
    last_oss_cad_candidate: &mut Option<Release>,
) {
    let result = run_action(stores, request, event_sender, last_oss_cad_candidate);
    let snapshot = build_snapshot(stores, last_oss_cad_candidate.as_ref());
    let event = match result {
        Ok(message) => ToolchainEvent::Completed { message, snapshot },
        Err(error) => ToolchainEvent::Failed {
            message: error,
            snapshot,
        },
    };
    let _ = event_sender.try_send(event);
}

fn build_snapshot(stores: &Stores, oss_cad_candidate: Option<&Release>) -> ToolchainSnapshot {
    let (located_oss_cad, located_openxc7) = if stores.use_host_env {
        let oss_cad = Toolchain::locate()
            .ok()
            .map(|toolchain| toolchain.installed);
        let openxc7 = locate_openxc7();
        (oss_cad, openxc7)
    } else {
        (
            actions::active_oss_cad(stores),
            actions::active_openxc7(stores),
        )
    };
    snapshot_for_stores(stores, located_oss_cad, located_openxc7, oss_cad_candidate)
}

impl Drop for ToolchainManager {
    fn drop(&mut self) {
        self.cancel();
        self.requests.close();
        if let Some(worker) = self.worker_thread.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use alchitry_toolchain::{
        GitStore, InstallKind, Installed, InstalledOpenXc7, OpenXc7Store, Platform, Profile,
        Release, SmokeReport, Store, TyStore, supported_profiles,
    };

    use super::{
        DownloadSource, PackageId, Stores, ToolchainAction, ToolchainEvent, ToolchainManager,
        build_snapshot,
    };

    fn test_stores(name: &str) -> (PathBuf, Stores) {
        let root = std::env::temp_dir().join(format!(
            "alchitry-gui-toolchain-{name}-{}",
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

    fn seed_oss_cad(store: &Store, id: &str, date: &str) {
        let root = store.root().join(id);
        fs::create_dir_all(&root).unwrap();
        let installed = Installed {
            id: id.to_owned(),
            root: root.clone(),
            kind: store.kind(),
            release: Release {
                id: id.to_owned(),
                date: date.to_owned(),
                platform: Platform::host().unwrap().key().to_owned(),
                url: String::new(),
                sha256: String::new(),
                size: 0,
            },
            profiles: vec![Profile::Sim, Profile::Ice40],
            size_bytes: 100 * 1024 * 1024,
            smoke: SmokeReport::default(),
            installed_at: "0".to_owned(),
        };
        fs::write(
            root.join("toolchain.json"),
            serde_json::to_vec(&installed).unwrap(),
        )
        .unwrap();
    }

    fn seed_openxc7(store: &OpenXc7Store, version: &str) {
        let root = store.root().join(version);
        fs::create_dir_all(&root).unwrap();
        let installed = InstalledOpenXc7 {
            version: version.to_owned(),
            root: root.clone(),
            kind: store.kind(),
            platform: Platform::host().unwrap().key().to_owned(),
            size_bytes: 50 * 1024 * 1024,
            installed_at: "0".to_owned(),
        };
        store.write_install(&installed).unwrap();
    }

    fn seed_ty(store: &TyStore, version: &str) {
        let dir = store.root().join(version);
        fs::create_dir_all(&dir).unwrap();
        let binary = if cfg!(windows) { "ty.exe" } else { "ty" };
        fs::write(dir.join(binary), b"ty").unwrap();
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
    fn snapshot_lists_each_package_individually_with_active_and_update_status() {
        let (root, stores) = test_stores("snapshot");
        seed_oss_cad(&stores.oss_cad_user, "oss-old", "2026-01-01");
        seed_oss_cad(&stores.oss_cad_user, "oss-current", "2026-12-21");
        stores.oss_cad_user.set_active("oss-current").unwrap();

        seed_openxc7(&stores.openxc7_user, "1900-01-01");
        stores.openxc7_user.set_active("1900-01-01").unwrap();

        seed_ty(&stores.ty_user, "1.0.0");
        stores.ty_user.set_active("1.0.0").unwrap();

        let snapshot = build_snapshot(&stores, None);
        assert_eq!(
            snapshot.oss_cad.active_version.as_deref(),
            Some("2026-12-21")
        );
        assert_eq!(snapshot.oss_cad.active_source, Some(DownloadSource::User));
        assert_eq!(snapshot.oss_cad.downloads.len(), 2);
        assert!(snapshot.oss_cad.downloads[0].active);
        assert!(snapshot.oss_cad.downloads[0].can_remove);
        assert!(snapshot.oss_cad.downloads[1].can_activate);
        assert!(snapshot.oss_cad.downloads[1].can_remove);
        assert!(snapshot.oss_cad.update_available.is_none());

        let platform = Platform::host().unwrap();
        if supported_profiles(platform)
            .unwrap()
            .contains(&Profile::Artix7)
        {
            assert_eq!(
                snapshot.openxc7.active_version.as_deref(),
                Some("1900-01-01")
            );
            assert!(snapshot.openxc7.update_available.is_some());
            assert_eq!(snapshot.openxc7.downloads.len(), 1);
            assert!(snapshot.openxc7.downloads[0].active);
            assert!(snapshot.openxc7.downloads[0].can_remove);
        }

        assert_eq!(snapshot.ty.active_version.as_deref(), Some("1.0.0"));
        assert!(snapshot.ty.update_available.is_some());
        assert_eq!(snapshot.ty.downloads.len(), 1);
        assert!(snapshot.ty.downloads[0].active);
        assert!(snapshot.ty.downloads[0].can_remove);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn manager_switches_and_removes_oss_cad() {
        let (root, stores) = test_stores("operations-oss-cad");
        seed_oss_cad(&stores.oss_cad_user, "first", "2026-01-01");
        seed_oss_cad(&stores.oss_cad_user, "second", "2026-12-08");
        stores.oss_cad_user.set_active("first").unwrap();
        seed_openxc7(&stores.openxc7_user, "2026-10-01");
        stores.openxc7_user.set_active("2026-10-01").unwrap();

        let mut manager = ToolchainManager::with_stores(stores.clone());
        manager
            .start(ToolchainAction::Use {
                package: PackageId::OssCad,
                id: "second".to_owned(),
            })
            .unwrap();
        assert!(matches!(
            wait_for_result(&manager),
            ToolchainEvent::Completed { .. }
        ));
        manager.finish_operation();
        assert_eq!(stores.oss_cad_user.active().unwrap().id, "second");

        manager
            .start(ToolchainAction::Remove {
                package: PackageId::OssCad,
                id: "first".to_owned(),
            })
            .unwrap();
        assert!(matches!(
            wait_for_result(&manager),
            ToolchainEvent::Completed { .. }
        ));
        manager.finish_operation();
        assert_eq!(stores.oss_cad_user.list().len(), 1);
        assert_eq!(stores.openxc7_user.active().unwrap().version, "2026-10-01");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn manager_switches_and_removes_openxc7() {
        let (root, stores) = test_stores("operations-openxc7");
        seed_oss_cad(&stores.oss_cad_user, "first", "2026-01-01");
        stores.oss_cad_user.set_active("first").unwrap();
        seed_openxc7(&stores.openxc7_user, "2026-10-01");
        seed_openxc7(&stores.openxc7_user, "2026-12-15");
        stores.openxc7_user.set_active("2026-10-01").unwrap();

        let mut manager = ToolchainManager::with_stores(stores.clone());
        manager
            .start(ToolchainAction::Use {
                package: PackageId::OpenXc7,
                id: "2026-12-15".to_owned(),
            })
            .unwrap();
        assert!(matches!(
            wait_for_result(&manager),
            ToolchainEvent::Completed { .. }
        ));
        manager.finish_operation();
        assert_eq!(stores.openxc7_user.active().unwrap().version, "2026-12-15");

        manager
            .start(ToolchainAction::Remove {
                package: PackageId::OpenXc7,
                id: "2026-10-01".to_owned(),
            })
            .unwrap();
        assert!(matches!(
            wait_for_result(&manager),
            ToolchainEvent::Completed { .. }
        ));
        manager.finish_operation();
        assert_eq!(stores.openxc7_user.list().len(), 1);
        assert_eq!(stores.oss_cad_user.active().unwrap().id, "first");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn manager_switches_and_removes_ty() {
        let (root, stores) = test_stores("operations-ty");
        seed_ty(&stores.ty_user, "1.4.0");
        seed_ty(&stores.ty_user, "1.5.0");
        stores.ty_user.set_active("1.4.0").unwrap();

        let mut manager = ToolchainManager::with_stores(stores.clone());
        manager
            .start(ToolchainAction::Use {
                package: PackageId::Ty,
                id: "1.5.0".to_owned(),
            })
            .unwrap();
        assert!(matches!(
            wait_for_result(&manager),
            ToolchainEvent::Completed { .. }
        ));
        manager.finish_operation();
        assert_eq!(stores.ty_user.active().unwrap().version, "1.5.0");

        manager
            .start(ToolchainAction::Remove {
                package: PackageId::Ty,
                id: "1.4.0".to_owned(),
            })
            .unwrap();
        assert!(matches!(
            wait_for_result(&manager),
            ToolchainEvent::Completed { .. }
        ));
        manager.finish_operation();
        assert_eq!(stores.ty_user.list().len(), 1);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn removing_active_and_last_oss_cad_install_succeeds_and_dev_install_cannot_be_removed() {
        let (root, stores) = test_stores("active-remove");
        seed_oss_cad(&stores.oss_cad_user, "active", "2026-12-08");
        stores.oss_cad_user.set_active("active").unwrap();
        seed_oss_cad(&stores.oss_cad_dev, "dev-oss", "2026-12-08");

        let snapshot = build_snapshot(&stores, None);
        let user_row = snapshot
            .oss_cad
            .downloads
            .iter()
            .find(|download| download.id == "active")
            .unwrap();
        assert!(user_row.active);
        assert!(user_row.can_remove);
        assert_eq!(user_row.source, DownloadSource::User);

        let dev_row = snapshot
            .oss_cad
            .downloads
            .iter()
            .find(|download| download.id == "dev-oss")
            .unwrap();
        assert!(!dev_row.active);
        assert!(!dev_row.can_remove);
        assert_eq!(dev_row.source, DownloadSource::Dev);

        let mut manager = ToolchainManager::with_stores(stores.clone());
        manager
            .start(ToolchainAction::Remove {
                package: PackageId::OssCad,
                id: "active".to_owned(),
            })
            .unwrap();
        assert!(matches!(
            wait_for_result(&manager),
            ToolchainEvent::Completed { .. }
        ));
        manager.finish_operation();
        assert!(stores.oss_cad_user.list().is_empty());
        assert!(stores.oss_cad_user.active().is_none());

        // Attempting to remove a missing/non-user install fails cleanly and releases busy state.
        manager
            .start(ToolchainAction::Remove {
                package: PackageId::OssCad,
                id: "dev-oss".to_owned(),
            })
            .unwrap();
        assert!(matches!(
            wait_for_result(&manager),
            ToolchainEvent::Failed { .. }
        ));
        manager.finish_operation();

        let _ = fs::remove_dir_all(root);
    }
}
