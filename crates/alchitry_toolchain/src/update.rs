use crate::{Release, ReleaseSource, ToolchainError, store::Store};

/// Returns the source's newest release when it is newer than everything installed in `store`
/// (or when nothing is installed yet).
pub fn check_updates(
    source: &dyn ReleaseSource,
    store: &Store,
) -> Result<Option<Release>, ToolchainError> {
    let latest = source.latest()?;
    let current = store
        .list()
        .into_iter()
        .map(|install| install.release.date)
        .max();
    Ok(match current {
        Some(current) if current.as_str() >= latest.date.as_str() => None,
        _ => Some(latest),
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::check_updates;
    use crate::{
        InstallKind, Installed, Profile, Release, ReleaseSource, SmokeReport, Store, ToolchainError,
    };

    pub(crate) struct Fixture(pub &'static str);

    impl ReleaseSource for Fixture {
        fn latest(&self) -> Result<Release, ToolchainError> {
            self.get(self.0)
        }

        fn get(&self, date: &str) -> Result<Release, ToolchainError> {
            Ok(release(date))
        }
    }

    fn release(date: &str) -> Release {
        Release {
            id: format!("oss-cad-{date}"),
            date: date.to_owned(),
            platform: "linux-x64".to_owned(),
            url: String::new(),
            sha256: String::new(),
            size: 0,
        }
    }

    pub(crate) fn install(store: &Store, id: &str, date: &str) {
        let root = store.install_dir(id);
        fs::create_dir_all(&root).unwrap();
        store
            .write_install(&Installed {
                id: id.to_owned(),
                root,
                kind: InstallKind::User,
                release: release(date),
                profiles: vec![Profile::Sim],
                openxc7: None,
                size_bytes: 0,
                smoke: SmokeReport::default(),
                installed_at: "0".to_owned(),
            })
            .unwrap();
    }

    fn temp_store(name: &str) -> Store {
        let root = std::env::temp_dir().join(format!("alchitry-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        Store::at(root, InstallKind::User)
    }

    #[test]
    fn reports_newer_releases_and_nothing_when_up_to_date() {
        let store = temp_store("update-check");
        assert_eq!(
            check_updates(&Fixture("2026-12-08"), &store)
                .unwrap()
                .unwrap()
                .date,
            "2026-12-08",
            "an empty store always has an update"
        );
        install(&store, "oss-20261208-aaaa", "2026-12-08");
        assert!(
            check_updates(&Fixture("2026-12-08"), &store)
                .unwrap()
                .is_none()
        );
        assert!(
            check_updates(&Fixture("2026-01-01"), &store)
                .unwrap()
                .is_none()
        );
        let newer = check_updates(&Fixture("2027-01-15"), &store)
            .unwrap()
            .unwrap();
        assert_eq!(newer.date, "2027-01-15");
        let _ = fs::remove_dir_all(store.root());
    }

    #[test]
    fn use_switches_back_and_remove_protects_the_active_install() {
        let store = temp_store("switch");
        install(&store, "first", "2026-12-08");
        install(&store, "second", "2027-01-15");
        store.set_active("second").unwrap();
        assert_eq!(store.active().unwrap().id, "second");
        store.set_active("first").unwrap();
        assert_eq!(
            store.active().unwrap().id,
            "first",
            "rollback is a single `use`"
        );
        assert!(store.set_active("missing").is_err());

        assert!(
            store.remove("first").is_err(),
            "the active install is protected"
        );
        store.remove("second").unwrap();
        assert_eq!(
            store
                .list()
                .into_iter()
                .map(|install| install.id)
                .collect::<Vec<_>>(),
            ["first"]
        );
        assert!(store.remove("second").is_err());
        let _ = fs::remove_dir_all(store.root());
    }

    #[test]
    fn bundled_store_is_read_only() {
        let root = std::env::temp_dir().join(format!("alchitry-bundled-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let writable = Store::at(&root, InstallKind::User);
        install(&writable, "bundled", "2026-12-08");
        let bundled = Store::at(&root, InstallKind::Bundled);
        assert!(bundled.is_read_only());
        assert_eq!(bundled.list().len(), 1);
        assert!(bundled.set_active("bundled").is_err());
        assert!(bundled.remove("bundled").is_err());
        assert!(bundled.lock().is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_second_installer_sees_the_store_as_busy() {
        let store = temp_store("busy");
        let held = store.lock().unwrap();
        assert!(matches!(store.try_lock(), Err(ToolchainError::Busy)));
        drop(held);
        assert!(store.try_lock().is_ok());
        let _ = fs::remove_dir_all(store.root());
    }
}
