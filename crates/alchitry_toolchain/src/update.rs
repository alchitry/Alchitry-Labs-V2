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
    use std::{
        fs,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::check_updates;
    use crate::{
        InstallKind, Installed, Profile, Release, ReleaseSource, SmokeReport, Store, ToolchainError,
    };

    struct Fixture(Result<&'static str, &'static str>);

    impl ReleaseSource for Fixture {
        fn latest(&self) -> Result<Release, ToolchainError> {
            match self.0 {
                Ok(date) => self.get(date),
                Err(message) => Err(ToolchainError::Http(message.to_owned())),
            }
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

    fn install(store: &Store, id: &str, date: &str) {
        let root = store.install_dir(id);
        fs::create_dir_all(&root).unwrap();
        store
            .write_install(&Installed {
                id: id.to_owned(),
                root,
                kind: InstallKind::User,
                release: release(date),
                profiles: vec![Profile::Sim],
                size_bytes: 0,
                smoke: SmokeReport::default(),
                installed_at: "0".to_owned(),
            })
            .unwrap();
    }

    struct TempStore(Store);

    impl TempStore {
        fn new(name: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let root =
                std::env::temp_dir().join(format!("alchitry-{name}-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            Self(Store::at(root, InstallKind::User))
        }
    }

    impl Drop for TempStore {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.0.root());
        }
    }

    #[test]
    fn reports_newer_releases_and_nothing_when_up_to_date() {
        let temp = TempStore::new("update-check");
        let store = &temp.0;
        assert_eq!(
            check_updates(&Fixture(Ok("2026-12-08")), store)
                .unwrap()
                .unwrap()
                .date,
            "2026-12-08",
            "an empty store always has an update"
        );
        install(store, "oss-20261208-aaaa", "2026-12-08");
        assert!(
            check_updates(&Fixture(Ok("2026-12-08")), store)
                .unwrap()
                .is_none()
        );
        assert!(
            check_updates(&Fixture(Ok("2026-01-01")), store)
                .unwrap()
                .is_none()
        );
        let newer = check_updates(&Fixture(Ok("2027-01-15")), store)
            .unwrap()
            .unwrap();
        assert_eq!(newer.date, "2027-01-15");
    }

    #[test]
    fn check_updates_compares_against_newest_of_multiple_installs() {
        let temp = TempStore::new("update-multi");
        let store = &temp.0;
        install(store, "old", "2026-01-01");
        install(store, "newest", "2026-12-20");
        install(store, "middle", "2026-06-15");

        assert!(
            check_updates(&Fixture(Ok("2026-12-20")), store)
                .unwrap()
                .is_none()
        );
        assert!(
            check_updates(&Fixture(Ok("2026-09-01")), store)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            check_updates(&Fixture(Ok("2026-12-21")), store)
                .unwrap()
                .unwrap()
                .date,
            "2026-12-21"
        );
    }

    #[test]
    fn check_updates_propagates_release_source_errors() {
        let temp = TempStore::new("update-err");
        assert!(matches!(
            check_updates(&Fixture(Err("offline")), &temp.0),
            Err(ToolchainError::Http(message)) if message == "offline"
        ));
    }
}
