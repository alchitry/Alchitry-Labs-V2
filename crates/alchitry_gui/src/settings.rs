use std::{
    fs,
    path::{Path, PathBuf},
};

use alchitry_build::{
    BuildConfig, resolve_icecube_license, resolve_icecube_paths, resolve_tclsh,
    resolve_vivado_executable,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ToolSettings {
    pub vivado_path: Option<PathBuf>,
    pub icecube_path: Option<PathBuf>,
    pub icecube_license: Option<PathBuf>,
    pub tclsh_path: Option<PathBuf>,
    pub last_project: Option<PathBuf>,
}

impl ToolSettings {
    pub fn to_build_config(&self) -> BuildConfig {
        BuildConfig {
            vivado_path: clean_path(self.vivado_path.as_deref()),
            icecube_path: clean_path(self.icecube_path.as_deref()),
            icecube_license: clean_path(self.icecube_license.as_deref()),
            tclsh_path: clean_path(self.tclsh_path.as_deref())
                .unwrap_or_else(|| PathBuf::from("tclsh")),
            jobs: std::thread::available_parallelism().map_or(1, usize::from),
        }
    }

    pub fn validate_for_save(&self) -> Result<(), String> {
        if let Some(vivado) = clean_path(self.vivado_path.as_deref()) {
            resolve_vivado_executable(Some(&vivado)).map_err(|error| error.to_string())?;
        }
        if let Some(icecube) = clean_path(self.icecube_path.as_deref()) {
            resolve_icecube_paths(Some(&icecube)).map_err(|error| error.to_string())?;
        }
        if let Some(license) = clean_path(self.icecube_license.as_deref())
            && !license.is_file()
        {
            return Err(format!(
                "iCEcube2 license file was not found at `{}`.",
                license.display()
            ));
        }
        if let Some(tclsh) = clean_path(self.tclsh_path.as_deref()) {
            resolve_tclsh(&tclsh).map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}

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

pub(crate) fn tclsh_status(configured: Option<&Path>) -> (bool, String) {
    let configured = clean_path(configured);
    let target = configured.as_deref().unwrap_or_else(|| Path::new("tclsh"));
    match resolve_tclsh(target) {
        Ok(path) => (true, format!("Found: {}", path.display())),
        Err(error) => (false, error.to_string()),
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SettingsStore {
    settings: ToolSettings,
    path: Option<PathBuf>,
}

impl SettingsStore {
    pub fn default_path() -> PathBuf {
        dirs::config_dir()
            .or_else(dirs::data_local_dir)
            .unwrap_or_else(std::env::temp_dir)
            .join("alchitry")
            .join("gui_settings.json")
    }

    #[cfg_attr(test, allow(dead_code))]
    pub fn load_default() -> Self {
        Self::load_from(Self::default_path())
    }

    pub fn load_from(path: PathBuf) -> Self {
        let settings = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<ToolSettings>(&text).ok())
            .unwrap_or_default();
        Self {
            settings,
            path: Some(path),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn in_memory(settings: ToolSettings) -> Self {
        Self {
            settings,
            path: None,
        }
    }

    pub fn settings(&self) -> &ToolSettings {
        &self.settings
    }

    pub fn update(&mut self, settings: ToolSettings) -> Result<(), String> {
        settings.validate_for_save()?;
        self.write_to_disk(&settings)?;
        self.settings = settings;
        Ok(())
    }

    pub fn set_last_project(&mut self, path: Option<PathBuf>) {
        if self.settings.last_project == path {
            return;
        }
        let mut updated = self.settings.clone();
        updated.last_project = path;
        if self.write_to_disk(&updated).is_ok() || self.path.is_none() {
            self.settings = updated;
        }
    }

    fn write_to_disk(&self, settings: &ToolSettings) -> Result<(), String> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "Could not create settings directory `{}`: {error}",
                    parent.display()
                )
            })?;
        }
        let json = serde_json::to_string_pretty(settings)
            .map_err(|error| format!("Could not serialize settings: {error}"))?;
        let temp = path.with_extension(format!("json.tmp.{}", std::process::id()));
        fs::write(&temp, json).map_err(|error| {
            format!(
                "Could not write settings file `{}`: {error}",
                path.display()
            )
        })?;
        fs::rename(&temp, path).map_err(|error| {
            let _ = fs::remove_file(&temp);
            format!("Could not save settings file `{}`: {error}", path.display())
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use super::{SettingsStore, ToolSettings};

    #[test]
    fn settings_store_round_trips_and_validates_paths() {
        let root =
            std::env::temp_dir().join(format!("alchitry-gui-settings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let vivado_dir = root.join("Vivado");
        let vivado_exe = vivado_dir.join("bin").join(if cfg!(windows) {
            "vivado.bat"
        } else {
            "vivado"
        });
        fs::create_dir_all(vivado_exe.parent().unwrap()).unwrap();
        fs::write(&vivado_exe, "").unwrap();

        let icecube_dir = root.join("iCEcube2");
        let synpwrap = if cfg!(windows) {
            icecube_dir.join("sbt_backend/bin/win32/opt/synpwrap/synpwrap.exe")
        } else {
            icecube_dir.join("sbt_backend/bin/linux/opt/synpwrap/synpwrap")
        };
        fs::create_dir_all(synpwrap.parent().unwrap()).unwrap();
        fs::write(&synpwrap, "").unwrap();
        fs::create_dir_all(icecube_dir.join("synpbase")).unwrap();

        let license = root.join("license.dat");
        fs::write(&license, "FEATURE").unwrap();

        let settings_path = root.join("config").join("gui_settings.json");
        let mut store = SettingsStore::load_from(settings_path.clone());
        let saved = ToolSettings {
            vivado_path: Some(vivado_dir.clone()),
            icecube_path: Some(icecube_dir.clone()),
            icecube_license: Some(license.clone()),
            tclsh_path: None,
            last_project: Some(root.join("demo/demo.alp")),
        };
        store.update(saved.clone()).unwrap();

        let reloaded = SettingsStore::load_from(settings_path);
        assert_eq!(reloaded.settings(), &saved);
        let build_config = reloaded.settings().to_build_config();
        assert_eq!(build_config.vivado_path, Some(vivado_dir));
        assert_eq!(build_config.icecube_path, Some(icecube_dir));
        assert_eq!(build_config.icecube_license, Some(license));
        assert_eq!(build_config.tclsh_path, PathBuf::from("tclsh"));

        let invalid = ToolSettings {
            vivado_path: Some(root.join("does-not-exist")),
            ..Default::default()
        };
        assert!(store.update(invalid).is_err());

        let _ = fs::remove_dir_all(root);
    }
}
