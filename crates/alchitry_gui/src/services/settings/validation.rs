use std::path::{Path, PathBuf};

use alchitry_build::{resolve_icecube_license, resolve_icecube_paths, resolve_vivado_executable};
use alchitry_library::resolve_user_components_directory;

pub(crate) fn clean_path(path: Option<&Path>) -> Option<PathBuf> {
    let path = path?;
    let trimmed = path.to_string_lossy();
    let trimmed = trimmed.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

pub(crate) fn clean_input_path(value: &str) -> Option<PathBuf> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

pub(crate) fn vivado_status(configured: Option<&Path>) -> (bool, String) {
    let configured = clean_path(configured);
    match resolve_vivado_executable(configured.as_deref()) {
        Ok(exe) => {
            if configured.is_some() {
                (true, format!("Found: {}", exe.display()))
            } else {
                (true, format!("Auto-detected: {}", exe.display()))
            }
        }
        Err(error) => (false, error.to_string()),
    }
}

pub(crate) fn icecube_status(configured: Option<&Path>) -> (bool, String) {
    let configured = clean_path(configured);
    match resolve_icecube_paths(configured.as_deref()) {
        Ok(paths) => {
            if configured.is_some() {
                (true, format!("Found: {}", paths.synpwrap.display()))
            } else {
                (true, format!("Auto-detected: {}", paths.root.display()))
            }
        }
        Err(error) => (false, error.to_string()),
    }
}

pub(crate) fn icecube_license_status(configured: Option<&Path>) -> (bool, String) {
    let configured = clean_path(configured);
    match resolve_icecube_license(configured.as_deref()) {
        Ok(Some(path)) => (true, format!("Found: {}", path.display())),
        Ok(None) => (true, "Using LM_LICENSE_FILE from environment.".to_owned()),
        Err(error) => (false, error.to_string()),
    }
}

pub(crate) fn user_library_status(configured: Option<&Path>) -> (bool, String) {
    let Some(configured) = clean_path(configured) else {
        return (true, "No user library configured.".to_owned());
    };
    if !configured.is_dir() {
        return (false, format!("Folder not found: {}", configured.display()));
    }
    let resolved = resolve_user_components_directory(&configured);
    if resolved != configured {
        (
            true,
            format!("Using components folder: {}", resolved.display()),
        )
    } else {
        (true, format!("Found: {}", resolved.display()))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::{
        clean_input_path, clean_path, icecube_license_status, icecube_status, vivado_status,
    };

    fn temp_root(tag: &str) -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "alchitry-settings-val-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn clean_path_and_clean_input_path_trim_and_drop_blank_values() {
        assert_eq!(clean_path(None), None);
        assert_eq!(clean_path(Some(Path::new("   \t "))), None);
        assert_eq!(
            clean_path(Some(Path::new("  /opt/vivado  "))),
            Some(PathBuf::from("/opt/vivado"))
        );

        assert_eq!(clean_input_path(""), None);
        assert_eq!(clean_input_path("   "), None);
        assert_eq!(
            clean_input_path(" /opt/icecube "),
            Some(PathBuf::from("/opt/icecube"))
        );
    }

    #[test]
    fn tool_status_helpers_distinguish_valid_and_missing_configured_paths() {
        let root = temp_root("tools");

        // Vivado valid & invalid configured path
        let vivado_dir = root.join("Vivado");
        let vivado_exe = vivado_dir.join("bin").join(if cfg!(windows) {
            "vivado.bat"
        } else {
            "vivado"
        });
        fs::create_dir_all(vivado_exe.parent().unwrap()).unwrap();
        fs::write(&vivado_exe, "").unwrap();
        let (ok, msg) = vivado_status(Some(&vivado_dir));
        assert!(ok, "{msg}");
        assert!(msg.starts_with("Found:"), "{msg}");

        let (ok, _msg) = vivado_status(Some(&root.join("missing-vivado")));
        assert!(!ok);

        // iCEcube2 valid & invalid configured path
        let icecube_dir = root.join("iCEcube2");
        let synpwrap = if cfg!(windows) {
            icecube_dir.join("sbt_backend/bin/win32/opt/synpwrap/synpwrap.exe")
        } else {
            icecube_dir.join("sbt_backend/bin/linux/opt/synpwrap/synpwrap")
        };
        fs::create_dir_all(synpwrap.parent().unwrap()).unwrap();
        fs::write(&synpwrap, "").unwrap();
        fs::create_dir_all(icecube_dir.join("synpbase")).unwrap();
        let (ok, msg) = icecube_status(Some(&icecube_dir));
        assert!(ok, "{msg}");
        assert!(msg.starts_with("Found:"), "{msg}");

        let (ok, _msg) = icecube_status(Some(&root.join("missing-icecube")));
        assert!(!ok);

        // iCEcube2 license valid & invalid configured path
        let license = root.join("license.dat");
        fs::write(&license, "FEATURE").unwrap();
        let (ok, msg) = icecube_license_status(Some(&license));
        assert!(ok, "{msg}");
        assert!(msg.starts_with("Found:"), "{msg}");

        let (ok, _msg) = icecube_license_status(Some(&root.join("missing.lic")));
        assert!(!ok);

        let _ = fs::remove_dir_all(root);
    }
}
