use alchitry_toolchain::{
    GitBinary, GitSource, InstallKind, Installed, InstalledOpenXc7, Pinned, Platform, Profile,
    Release, ReleaseSource, TySource, git_version, git_version_of, locate_git_in, locate_ty_in,
    openxc7_release, supported_profiles, ty_version, ty_version_of,
};

use super::{DownloadSource, DownloadedVersion, PackageSnapshot, Stores, ToolchainSnapshot};

pub(super) fn snapshot_for_stores(
    stores: &Stores,
    located_oss_cad: Option<Installed>,
    located_openxc7: Option<InstalledOpenXc7>,
    oss_cad_candidate: Option<&Release>,
) -> ToolchainSnapshot {
    ToolchainSnapshot {
        oss_cad: oss_cad_snapshot(stores, located_oss_cad.as_ref(), oss_cad_candidate),
        openxc7: openxc7_snapshot(stores, located_openxc7.as_ref()),
        ty: ty_snapshot(stores),
        git: git_snapshot(stores),
    }
}

pub(super) fn all_oss_cad_installs(stores: &Stores) -> Vec<Installed> {
    let mut installs = stores.oss_cad_user.list();
    installs.extend(stores.oss_cad_dev.list());
    installs
}

pub(super) fn all_openxc7_installs(stores: &Stores) -> Vec<InstalledOpenXc7> {
    let mut installs = stores.openxc7_user.list();
    installs.extend(stores.openxc7_dev.list());
    installs
}

fn oss_cad_snapshot(
    stores: &Stores,
    located: Option<&Installed>,
    candidate: Option<&Release>,
) -> PackageSnapshot {
    let supported = Platform::host().is_ok();
    let pinned_version = Pinned.latest().ok().map(|release| release.date);
    let env_override = located.is_some_and(|installed| installed.kind == InstallKind::Override);
    let active_key = located.map(|installed| (installed.kind, installed.root.clone()));

    let raw_installs = all_oss_cad_installs(stores);
    let has_duplicate_dates = {
        let mut seen = std::collections::HashSet::new();
        raw_installs
            .iter()
            .any(|install| !seen.insert(install.release.date.as_str()))
    };

    let mut downloads = raw_installs
        .iter()
        .map(|installed| {
            let is_active = active_key
                .as_ref()
                .is_some_and(|(kind, root)| *kind == installed.kind && root == &installed.root);
            let source = install_kind_source(installed.kind);
            let missing_core = !installed.profiles.contains(&Profile::Sim)
                || !installed.profiles.contains(&Profile::Ice40);
            let detail = (has_duplicate_dates || missing_core).then(|| {
                installed
                    .profiles
                    .iter()
                    .map(|profile| profile.key())
                    .collect::<Vec<_>>()
                    .join(", ")
            });
            DownloadedVersion {
                id: installed.id.clone(),
                version: installed.release.date.clone(),
                source,
                size_bytes: installed.size_bytes,
                detail,
                active: is_active,
                can_activate: !is_active && !env_override && can_activate_kind(installed.kind),
                can_remove: installed.kind == InstallKind::User,
            }
        })
        .collect::<Vec<_>>();
    downloads.sort_by(|left, right| {
        right
            .version
            .cmp(&left.version)
            .then_with(|| right.active.cmp(&left.active))
            .then_with(|| left.id.cmp(&right.id))
    });

    let newest_downloaded = downloads
        .iter()
        .map(|download| download.version.as_str())
        .max();
    let update_available = if env_override || downloads.is_empty() {
        None
    } else if let Some(candidate) = candidate
        && newest_downloaded.is_none_or(|newest| candidate.date.as_str() > newest)
    {
        Some(candidate.date.clone())
    } else {
        pinned_version.as_ref().and_then(|pinned| {
            newest_downloaded
                .is_some_and(|newest| pinned.as_str() > newest)
                .then(|| pinned.clone())
        })
    };

    PackageSnapshot {
        supported,
        pinned_version,
        update_available,
        active_version: located.map(|installed| installed.release.date.clone()),
        active_source: located.map(|installed| install_kind_source(installed.kind)),
        active_detail: located
            .filter(|installed| installed.kind == InstallKind::Override)
            .map(|installed| installed.root.display().to_string()),
        downloads,
    }
}

pub(super) fn openxc7_snapshot(
    stores: &Stores,
    located: Option<&InstalledOpenXc7>,
) -> PackageSnapshot {
    let supported = Platform::host()
        .ok()
        .and_then(|platform| supported_profiles(platform).ok())
        .is_some_and(|profiles| profiles.contains(&Profile::Artix7));
    let pinned_version = supported.then(|| openxc7_release().ok()).flatten();
    let env_override = located.is_some_and(|installed| installed.kind == InstallKind::Override);
    let active_key = located.map(|installed| (installed.kind, installed.root.clone()));

    let mut downloads = all_openxc7_installs(stores)
        .into_iter()
        .map(|installed| {
            let is_active = active_key
                .as_ref()
                .is_some_and(|(kind, root)| *kind == installed.kind && root == &installed.root);
            DownloadedVersion {
                id: installed.version.clone(),
                version: installed.version,
                source: install_kind_source(installed.kind),
                size_bytes: installed.size_bytes,
                detail: None,
                active: is_active,
                can_activate: !is_active && !env_override && can_activate_kind(installed.kind),
                can_remove: installed.kind == InstallKind::User,
            }
        })
        .collect::<Vec<_>>();
    downloads.sort_by(|left, right| {
        right
            .version
            .cmp(&left.version)
            .then_with(|| right.active.cmp(&left.active))
    });

    let newest_downloaded = downloads
        .iter()
        .map(|download| download.version.as_str())
        .max();
    let update_available = if !supported || env_override || newest_downloaded.is_none() {
        None
    } else {
        pinned_version.as_ref().and_then(|pinned| {
            newest_downloaded
                .is_some_and(|newest| newest != pinned.as_str() && pinned.as_str() > newest)
                .then(|| pinned.clone())
        })
    };

    PackageSnapshot {
        supported,
        pinned_version,
        update_available,
        active_version: located.map(|installed| installed.version.clone()),
        active_source: located.map(|installed| install_kind_source(installed.kind)),
        active_detail: located
            .filter(|installed| installed.kind == InstallKind::Override)
            .map(|installed| installed.root.display().to_string()),
        downloads,
    }
}

pub(super) fn ty_snapshot(stores: &Stores) -> PackageSnapshot {
    let located = if stores.use_host_env {
        locate_ty_in(&stores.ty_user)
    } else {
        stores
            .ty_user
            .active()
            .map(|installed| alchitry_toolchain::TyBinary {
                path: installed.path,
                source: TySource::Managed,
            })
    };
    ty_snapshot_with_located(stores, located)
}

fn ty_snapshot_with_located(
    stores: &Stores,
    located: Option<alchitry_toolchain::TyBinary>,
) -> PackageSnapshot {
    let supported = Platform::host().is_ok();
    let pinned_version = ty_version().ok();
    let external_override = located
        .as_ref()
        .is_some_and(|binary| binary.source != TySource::Managed);
    let active_managed_path = located
        .as_ref()
        .filter(|binary| binary.source == TySource::Managed)
        .map(|binary| binary.path.clone());

    let downloads = stores
        .ty_user
        .list()
        .into_iter()
        .map(|installed| {
            let is_active = active_managed_path
                .as_ref()
                .is_some_and(|path| path == &installed.path);
            DownloadedVersion {
                id: installed.version.clone(),
                version: installed.version,
                source: DownloadSource::User,
                size_bytes: installed.size_bytes,
                detail: None,
                active: is_active,
                can_activate: !is_active && !external_override,
                can_remove: true,
            }
        })
        .collect::<Vec<_>>();

    let (active_version, active_source, active_detail) = match &located {
        Some(binary) if binary.source == TySource::Env => (
            ty_version_of(&binary.path).or_else(|| Some("custom".to_owned())),
            Some(DownloadSource::Env),
            Some(binary.path.display().to_string()),
        ),
        Some(binary) if binary.source == TySource::User => (
            ty_version_of(&binary.path).or_else(|| Some("system".to_owned())),
            Some(DownloadSource::Path),
            Some(binary.path.display().to_string()),
        ),
        Some(_) => {
            let version = downloads
                .iter()
                .find(|download| download.active)
                .map(|download| download.version.clone());
            (version, Some(DownloadSource::User), None)
        }
        None => (None, None, None),
    };

    let newest_downloaded = downloads.first().map(|download| download.version.as_str());
    let update_available = if external_override || newest_downloaded.is_none() {
        None
    } else {
        pinned_version.as_ref().and_then(|pinned| {
            newest_downloaded
                .is_some_and(|newest| version_is_older(newest, pinned))
                .then(|| pinned.clone())
        })
    };

    PackageSnapshot {
        supported,
        pinned_version,
        update_available,
        active_version,
        active_source,
        active_detail,
        downloads,
    }
}

pub(super) fn git_snapshot(stores: &Stores) -> PackageSnapshot {
    let located = if stores.use_host_env {
        locate_git_in(&stores.git_user)
    } else {
        stores.git_user.active().map(|installed| GitBinary {
            path: installed.path,
            root: Some(installed.root),
            source: GitSource::Managed,
        })
    };
    git_snapshot_with_located(stores, located)
}

fn git_snapshot_with_located(stores: &Stores, located: Option<GitBinary>) -> PackageSnapshot {
    let supported = Platform::host().is_ok();
    let pinned_version = git_version().ok();
    let external_override = located
        .as_ref()
        .is_some_and(|binary| binary.source != GitSource::Managed);
    let active_managed_path = located
        .as_ref()
        .filter(|binary| binary.source == GitSource::Managed)
        .map(|binary| binary.path.clone());

    let downloads = stores
        .git_user
        .list()
        .into_iter()
        .map(|installed| {
            let is_active = active_managed_path
                .as_ref()
                .is_some_and(|path| path == &installed.path);
            DownloadedVersion {
                id: installed.version.clone(),
                version: installed.version,
                source: DownloadSource::User,
                size_bytes: installed.size_bytes,
                detail: None,
                active: is_active,
                can_activate: !is_active && !external_override,
                can_remove: true,
            }
        })
        .collect::<Vec<_>>();

    let (active_version, active_source, active_detail) = match &located {
        Some(binary) if binary.source == GitSource::Env => (
            git_version_of(&binary.path).or_else(|| Some("custom".to_owned())),
            Some(DownloadSource::Env),
            Some(binary.path.display().to_string()),
        ),
        Some(binary) if binary.source == GitSource::User => (
            git_version_of(&binary.path).or_else(|| Some("system".to_owned())),
            Some(DownloadSource::Path),
            Some(binary.path.display().to_string()),
        ),
        Some(_) => {
            let version = downloads
                .iter()
                .find(|download| download.active)
                .map(|download| download.version.clone());
            (version, Some(DownloadSource::User), None)
        }
        None => (None, None, None),
    };

    let newest_downloaded = downloads.first().map(|download| download.version.as_str());
    let update_available = if external_override || newest_downloaded.is_none() {
        None
    } else {
        pinned_version.as_ref().and_then(|pinned| {
            newest_downloaded
                .is_some_and(|newest| version_is_older(newest, pinned))
                .then(|| pinned.clone())
        })
    };

    PackageSnapshot {
        supported,
        pinned_version,
        update_available,
        active_version,
        active_source,
        active_detail,
        downloads,
    }
}

fn install_kind_source(kind: InstallKind) -> DownloadSource {
    match kind {
        InstallKind::User => DownloadSource::User,
        InstallKind::Dev => DownloadSource::Dev,
        InstallKind::Override => DownloadSource::Env,
    }
}

fn can_activate_kind(kind: InstallKind) -> bool {
    matches!(kind, InstallKind::User | InstallKind::Dev)
}

pub(super) fn version_is_older(version: &str, pinned: &str) -> bool {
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
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use alchitry_toolchain::{
        GitBinary, GitSource, GitStore, InstallKind, Installed, OpenXc7Store, Platform, Profile,
        Release, SmokeReport, Store, TyBinary, TySource, TyStore,
    };

    use super::{
        git_snapshot_with_located, oss_cad_snapshot, ty_snapshot_with_located, version_is_older,
    };
    use crate::services::toolchain::{DownloadSource, Stores};

    fn isolated_stores(tag: &str) -> (PathBuf, Stores) {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "alchitry-toolchain-snap-{tag}-{}-{id}",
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

    fn seed_oss_cad_with_profiles(store: &Store, id: &str, date: &str, profiles: Vec<Profile>) {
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
            profiles,
            size_bytes: 1024,
            smoke: SmokeReport::default(),
            installed_at: "0".to_owned(),
        };
        fs::write(
            root.join("toolchain.json"),
            serde_json::to_vec(&installed).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn version_is_older_compares_numeric_segments_and_lengths() {
        assert!(version_is_older("1.2.0", "1.10.0"));
        assert!(!version_is_older("1.10.0", "1.2.0"));
        assert!(version_is_older("1.2", "1.2.1"));
        assert!(!version_is_older("1.2.1", "1.2"));
        assert!(!version_is_older("1.2.0", "1.2.0"));
    }

    #[test]
    fn oss_cad_snapshot_handles_env_override_and_missing_profile_detail() {
        let (root, stores) = isolated_stores("override-detail");
        seed_oss_cad_with_profiles(
            &stores.oss_cad_user,
            "sim-only",
            "2026-01-01",
            vec![Profile::Sim],
        );
        let override_install = Installed {
            id: "env".to_owned(),
            root: root.join("override"),
            kind: InstallKind::Override,
            release: Release {
                id: "env".to_owned(),
                date: "override-2026".to_owned(),
                platform: Platform::host().unwrap().key().to_owned(),
                url: String::new(),
                sha256: String::new(),
                size: 0,
            },
            profiles: vec![Profile::Sim, Profile::Ice40],
            size_bytes: 0,
            smoke: SmokeReport::default(),
            installed_at: "0".to_owned(),
        };

        let snapshot = oss_cad_snapshot(&stores, Some(&override_install), None);
        assert_eq!(snapshot.active_source, Some(DownloadSource::Env));
        assert_eq!(snapshot.active_version.as_deref(), Some("override-2026"));
        assert_eq!(snapshot.update_available, None);
        assert_eq!(snapshot.downloads.len(), 1);
        assert!(!snapshot.downloads[0].can_activate);
        assert_eq!(snapshot.downloads[0].detail.as_deref(), Some("sim"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn ty_snapshot_distinguishes_env_and_path_external_overrides() {
        let (root, stores) = isolated_stores("ty-sources");
        let managed_dir = stores.ty_user.root().join("0.1.0");
        fs::create_dir_all(&managed_dir).unwrap();
        let bin = if cfg!(windows) { "ty.exe" } else { "ty" };
        fs::write(managed_dir.join(bin), b"ty").unwrap();

        let env_snap = ty_snapshot_with_located(
            &stores,
            Some(TyBinary {
                path: root.join("nonexistent-env-ty"),
                source: TySource::Env,
            }),
        );
        assert_eq!(env_snap.active_source, Some(DownloadSource::Env));
        assert_eq!(env_snap.active_version.as_deref(), Some("custom"));
        assert_eq!(env_snap.update_available, None);
        assert!(!env_snap.downloads[0].can_activate);

        let user_snap = ty_snapshot_with_located(
            &stores,
            Some(TyBinary {
                path: root.join("nonexistent-path-ty"),
                source: TySource::User,
            }),
        );
        assert_eq!(user_snap.active_source, Some(DownloadSource::Path));
        assert_eq!(user_snap.active_version.as_deref(), Some("system"));
        assert_eq!(user_snap.update_available, None);
        assert!(!user_snap.downloads[0].can_activate);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn git_snapshot_distinguishes_env_and_path_external_overrides() {
        let (root, stores) = isolated_stores("git-sources");
        let managed_bin = if cfg!(windows) {
            stores.git_user.root().join("2.40.0/cmd/git.exe")
        } else {
            stores.git_user.root().join("2.40.0/bin/git")
        };
        fs::create_dir_all(managed_bin.parent().unwrap()).unwrap();
        fs::write(&managed_bin, b"git").unwrap();

        let env_path = root.join("nonexistent-env-git");
        let env_snap = git_snapshot_with_located(
            &stores,
            Some(GitBinary {
                path: env_path.clone(),
                root: None,
                source: GitSource::Env,
            }),
        );
        assert_eq!(env_snap.active_source, Some(DownloadSource::Env));
        assert_eq!(env_snap.active_version.as_deref(), Some("custom"));
        assert_eq!(
            env_snap.active_detail.as_deref(),
            Some(env_path.to_string_lossy().as_ref())
        );
        assert!(!env_snap.downloads[0].can_activate);

        let user_path = root.join("nonexistent-path-git");
        let user_snap = git_snapshot_with_located(
            &stores,
            Some(GitBinary {
                path: user_path.clone(),
                root: None,
                source: GitSource::User,
            }),
        );
        assert_eq!(user_snap.active_source, Some(DownloadSource::Path));
        assert_eq!(user_snap.active_version.as_deref(), Some("system"));
        assert_eq!(
            user_snap.active_detail.as_deref(),
            Some(user_path.to_string_lossy().as_ref())
        );
        assert!(!user_snap.downloads[0].can_activate);

        let _ = fs::remove_dir_all(root);
    }
}
