use alchitry_toolchain::{
    InstallKind, Installed, InstalledOpenXc7, Pinned, Platform, Profile, Release, ReleaseSource,
    TySource, locate_ty_in, openxc7_release, supported_profiles, ty_version, ty_version_of,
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
    }
}

pub(super) fn all_oss_cad_installs(stores: &Stores) -> Vec<Installed> {
    let mut installs = stores.oss_cad_user.list();
    if let Some(bundled) = &stores.oss_cad_bundled {
        installs.extend(bundled.list());
    }
    installs.extend(stores.oss_cad_dev.list());
    installs
}

pub(super) fn all_openxc7_installs(stores: &Stores) -> Vec<InstalledOpenXc7> {
    let mut installs = stores.openxc7_user.list();
    if let Some(bundled) = &stores.openxc7_bundled {
        installs.extend(bundled.list());
    }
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
                can_remove: installed.kind == InstallKind::User && !is_active,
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
        downloads,
    }
}

pub(super) fn ty_snapshot(stores: &Stores) -> PackageSnapshot {
    let supported = Platform::host().is_ok();
    let pinned_version = ty_version().ok();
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

    let (active_version, active_source) = match &located {
        Some(binary) if binary.source == TySource::Env => (
            ty_version_of(&binary.path).or_else(|| Some("custom".to_owned())),
            Some(DownloadSource::Env),
        ),
        Some(binary) if binary.source == TySource::User => (
            ty_version_of(&binary.path).or_else(|| Some("system".to_owned())),
            Some(DownloadSource::Path),
        ),
        Some(_) => {
            let version = downloads
                .iter()
                .find(|download| download.active)
                .map(|download| download.version.clone());
            (version, Some(DownloadSource::User))
        }
        None => (None, None),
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
        downloads,
    }
}

fn install_kind_source(kind: InstallKind) -> DownloadSource {
    match kind {
        InstallKind::User => DownloadSource::User,
        InstallKind::Bundled => DownloadSource::Bundled,
        InstallKind::Dev => DownloadSource::Dev,
        InstallKind::Override => DownloadSource::Env,
    }
}

fn can_activate_kind(kind: InstallKind) -> bool {
    matches!(
        kind,
        InstallKind::User | InstallKind::Bundled | InstallKind::Dev
    )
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
