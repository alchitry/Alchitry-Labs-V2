use alchitry_toolchain::{
    Installed, Platform, Profile, TySource, locate_ty, openxc7_release, supported_profiles,
    ty_version, ty_version_of,
};

use super::{
    Artix7Info, Stores, ToolchainInstall, ToolchainSnapshot, TyInfo, actions::active_for_stores,
};

pub(super) fn snapshot_for_stores(
    stores: &Stores,
    located: Option<Installed>,
) -> ToolchainSnapshot {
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

pub(super) fn all_installs(stores: &Stores) -> Vec<Installed> {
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

pub(super) fn artix7_info(stores: &Stores) -> Artix7Info {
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

pub(super) fn ty_info() -> TyInfo {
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

pub(super) fn version_is_older(version: &str, pinned: &str) -> bool {
    let parts = |version: &str| {
        version
            .split('.')
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect::<Vec<_>>()
    };
    parts(version) < parts(pinned)
}
