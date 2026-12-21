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
