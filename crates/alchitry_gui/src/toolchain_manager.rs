use std::{path::PathBuf, thread};

use alchitry_toolchain::{
    CancelToken, InstallKind, InstallStage, Installed, Installer, OssCadLatest, Pinned, Platform,
    Profile, Progress, ReleaseSource, Store, Toolchain, check_updates, supported_profiles,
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InstallRelease {
    Pinned,
    Latest,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ToolchainAction {
    Install(InstallRelease),
    CheckUpdates,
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
        snapshot()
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
                    while let Ok(request) = request_receiver.recv_blocking() {
                        let result = run_action(&stores, &request, &event_sender);
                        let snapshot = snapshot();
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
) -> Result<String, String> {
    let progress = EventProgress(events.clone());
    match &request.action {
        ToolchainAction::Install(source) => {
            let release = match source {
                InstallRelease::Pinned => Pinned.latest(),
                InstallRelease::Latest => OssCadLatest::default().latest(),
            }
            .map_err(|error| error.to_string())?;
            drop(stores.user.try_lock().map_err(|error| error.to_string())?);
            let installer = Installer {
                store: &stores.user,
                activate: true,
                force: false,
            };
            let installed = installer
                .install(&release, &managed_profiles()?, &progress, &request.cancel)
                .map_err(|error| error.to_string())?;
            Ok(format!(
                "Installed and activated {} ({})",
                installed.id, installed.release.date
            ))
        }
        ToolchainAction::CheckUpdates => {
            let mut candidate =
                check_updates(&Pinned, &stores.user).map_err(|error| error.to_string())?;
            match check_updates(&OssCadLatest::default(), &stores.user) {
                Ok(Some(latest))
                    if candidate
                        .as_ref()
                        .is_none_or(|pinned| latest.date > pinned.date) =>
                {
                    candidate = Some(latest);
                }
                Ok(_) => {}
                Err(error) => {
                    progress.log(&format!("Could not check OSS CAD Suite releases: {error}"))
                }
            }
            let newest_installed = all_installs(stores)
                .into_iter()
                .map(|install| install.release.date)
                .max();
            let candidate = candidate.filter(|release| {
                newest_installed
                    .as_ref()
                    .is_none_or(|installed| release.date > *installed)
            });
            Ok(candidate.map_or_else(
                || "The open source toolchain is up to date.".to_owned(),
                |release| {
                    format!(
                        "Update available: open source toolchain {}. Use Install latest to install it.",
                        release.date
                    )
                },
            ))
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

fn snapshot() -> ToolchainSnapshot {
    let stores = Stores {
        user: Store::user(),
        bundled: Store::bundled(),
        dev: Store::dev(),
    };
    snapshot_for_stores(
        &stores,
        Toolchain::locate()
            .ok()
            .map(|toolchain| toolchain.installed),
    )
}

fn snapshot_for_stores(stores: &Stores, located: Option<Installed>) -> ToolchainSnapshot {
    let active = located.map(|installed| installed_info(&installed, true));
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
    ToolchainSnapshot { active, installs }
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

fn managed_profiles() -> Result<Vec<Profile>, String> {
    let mut profiles = vec![Profile::Ice40];
    let platform = Platform::host().map_err(|error| error.to_string())?;
    if supported_profiles(platform)
        .map_err(|error| error.to_string())?
        .contains(&Profile::Artix7)
    {
        profiles.push(Profile::Artix7);
    }
    Ok(profiles)
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use alchitry_toolchain::{InstallKind, Profile, Release, SmokeReport, Store};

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
            profiles: vec![Profile::Ice40],
            openxc7: None,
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
