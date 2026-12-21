use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use alchitry_build::{
    Artix7Backend, BuildConfig, Ice40Backend, resolve_icecube_license, resolve_icecube_paths,
    resolve_vivado_executable,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ToolSettings {
    #[serde(default)]
    pub theme: ThemeMode,
    pub vivado_path: Option<PathBuf>,
    pub icecube_path: Option<PathBuf>,
    pub icecube_license: Option<PathBuf>,
    #[serde(default)]
    pub cu_open_source_build: bool,
    #[serde(default)]
    pub au_pt_open_source_build: bool,
    pub last_project: Option<PathBuf>,
    pub workspace: Option<PathBuf>,
    pub editor_line_wrap: bool,
    pub build_log_line_wrap: bool,
    pub editor_scrollbar: ScrollbarStyle,
    pub build_log_scrollbar: ScrollbarStyle,
    #[serde(default)]
    pub layout: WorkspaceLayout,
    #[serde(default)]
    pub editor_layouts: BTreeMap<PathBuf, EditorLayout>,
    #[serde(default)]
    pub shortcuts: BTreeMap<String, Option<String>>,
}

impl Default for ToolSettings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::default(),
            vivado_path: None,
            icecube_path: None,
            icecube_license: None,
            cu_open_source_build: false,
            au_pt_open_source_build: false,
            last_project: None,
            workspace: None,
            editor_line_wrap: false,
            build_log_line_wrap: true,
            editor_scrollbar: ScrollbarStyle::Minimap,
            build_log_scrollbar: ScrollbarStyle::Minimap,
            layout: WorkspaceLayout::default(),
            editor_layouts: BTreeMap::new(),
            shortcuts: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SavedWindowMode {
    #[default]
    Windowed,
    Maximized,
    Fullscreen,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SavedWindowBounds {
    pub mode: SavedWindowMode,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Default for SavedWindowBounds {
    fn default() -> Self {
        Self {
            mode: SavedWindowMode::Windowed,
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct WorkspaceLayout {
    pub window: Option<SavedWindowBounds>,
    pub project_panel_width: Option<f32>,
    pub output_panel_height: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SavedPaneAxis {
    #[default]
    Horizontal,
    Vertical,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum SavedPane {
    Split {
        #[serde(default)]
        axis: SavedPaneAxis,
        #[serde(default)]
        children: Vec<SavedPaneChild>,
    },
    Tabs {
        #[serde(default)]
        tabs: Vec<SavedTab>,
        #[serde(default)]
        active: usize,
    },
}

impl Default for SavedPane {
    fn default() -> Self {
        Self::Tabs {
            tabs: Vec::new(),
            active: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SavedPaneChild {
    pub pane: SavedPane,
    pub size: Option<f32>,
}

impl Default for SavedPaneChild {
    fn default() -> Self {
        Self {
            pane: SavedPane::default(),
            size: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum SavedTab {
    File {
        #[serde(default)]
        path: PathBuf,
    },
    SerialTerminal,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct EditorLayout {
    pub center: SavedPane,
    pub active_file: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ThemeMode {
    #[default]
    Dark,
    Light,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ScrollbarStyle {
    Minimal,
    #[default]
    Minimap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineWrapTarget {
    Editor,
    BuildLog,
}

impl ToolSettings {
    pub fn to_build_config(&self) -> BuildConfig {
        BuildConfig {
            vivado_path: clean_path(self.vivado_path.as_deref()),
            icecube_path: clean_path(self.icecube_path.as_deref()),
            icecube_license: clean_path(self.icecube_license.as_deref()),
            ice40_backend: if self.cu_open_source_build {
                Ice40Backend::OpenSource
            } else {
                Ice40Backend::IceCube
            },
            artix7_backend: if self.au_pt_open_source_build {
                Artix7Backend::OpenSource
            } else {
                Artix7Backend::Vivado
            },
            jobs: std::thread::available_parallelism().map_or(1, usize::from),
        }
    }

    pub fn validate_for_save(&self) -> Result<(), String> {
        if !self.au_pt_open_source_build
            && let Some(vivado) = clean_path(self.vivado_path.as_deref())
        {
            resolve_vivado_executable(Some(&vivado)).map_err(|error| error.to_string())?;
        }
        if !self.cu_open_source_build {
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
        }
        for (id, binding) in &self.shortcuts {
            if let Some(binding) = binding {
                crate::workspace::validate_shortcut_string(binding)
                    .map_err(|error| format!("Invalid shortcut for `{id}`: {error}"))?;
            }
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
        let workspace = path
            .as_deref()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        if self.settings.last_project == path
            && workspace
                .as_ref()
                .is_none_or(|workspace| self.settings.workspace.as_ref() == Some(workspace))
        {
            return;
        }
        let mut updated = self.settings.clone();
        updated.last_project = path;
        if let Some(workspace) = workspace {
            updated.workspace = Some(workspace);
        }
        if self.write_to_disk(&updated).is_ok() || self.path.is_none() {
            self.settings = updated;
        }
    }

    pub fn set_workspace_layout(&mut self, layout: WorkspaceLayout) {
        if self.settings.layout == layout {
            return;
        }
        let mut updated = self.settings.clone();
        updated.layout = layout;
        if self.write_to_disk(&updated).is_ok() || self.path.is_none() {
            self.settings = updated;
        }
    }

    pub fn set_editor_layout(&mut self, project: PathBuf, layout: Option<EditorLayout>) {
        if self.settings.editor_layouts.get(&project) == layout.as_ref() {
            return;
        }
        let mut updated = self.settings.clone();
        if let Some(layout) = layout {
            updated.editor_layouts.insert(project, layout);
        } else {
            updated.editor_layouts.remove(&project);
        }
        if self.write_to_disk(&updated).is_ok() || self.path.is_none() {
            self.settings = updated;
        }
    }

    pub fn editor_layout(&self, project: &Path) -> Option<&EditorLayout> {
        self.settings.editor_layouts.get(project)
    }

    pub fn default_workspace(&self) -> PathBuf {
        self.settings
            .workspace
            .clone()
            .or_else(|| {
                self.settings
                    .last_project
                    .as_deref()
                    .and_then(Path::parent)
                    .and_then(Path::parent)
                    .map(Path::to_path_buf)
            })
            .unwrap_or_else(|| {
                dirs::home_dir()
                    .unwrap_or_else(std::env::temp_dir)
                    .join("alchitry")
            })
    }

    pub fn set_workspace(&mut self, workspace: PathBuf) {
        if self.settings.workspace.as_ref() == Some(&workspace) {
            return;
        }
        let mut updated = self.settings.clone();
        updated.workspace = Some(workspace);
        if self.write_to_disk(&updated).is_ok() || self.path.is_none() {
            self.settings = updated;
        }
    }

    pub fn line_wrap(&self, target: LineWrapTarget) -> bool {
        match target {
            LineWrapTarget::Editor => self.settings.editor_line_wrap,
            LineWrapTarget::BuildLog => self.settings.build_log_line_wrap,
        }
    }

    pub fn scrollbar_style(&self, target: LineWrapTarget) -> ScrollbarStyle {
        match target {
            LineWrapTarget::Editor => self.settings.editor_scrollbar,
            LineWrapTarget::BuildLog => self.settings.build_log_scrollbar,
        }
    }

    /// Persist a line-wrap preference; the in-memory value changes even when the
    /// settings file cannot be written so the toggle still takes effect.
    pub fn set_line_wrap(&mut self, target: LineWrapTarget, wrap: bool) -> Result<(), String> {
        match target {
            LineWrapTarget::Editor => self.settings.editor_line_wrap = wrap,
            LineWrapTarget::BuildLog => self.settings.build_log_line_wrap = wrap,
        }
        self.write_to_disk(&self.settings)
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
    use std::{collections::BTreeMap, fs, path::PathBuf};

    use super::{
        Artix7Backend, EditorLayout, Ice40Backend, LineWrapTarget, SavedPane, SavedPaneAxis,
        SavedPaneChild, SavedTab, SavedWindowBounds, SavedWindowMode, ScrollbarStyle,
        SettingsStore, ThemeMode, ToolSettings, WorkspaceLayout,
    };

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
            theme: ThemeMode::Light,
            vivado_path: Some(vivado_dir.clone()),
            icecube_path: Some(icecube_dir.clone()),
            icecube_license: Some(license.clone()),
            cu_open_source_build: true,
            au_pt_open_source_build: true,
            last_project: Some(root.join("demo/demo.alp")),
            workspace: None,
            editor_line_wrap: true,
            build_log_line_wrap: false,
            editor_scrollbar: ScrollbarStyle::Minimal,
            build_log_scrollbar: ScrollbarStyle::Minimap,
            layout: WorkspaceLayout {
                window: Some(SavedWindowBounds {
                    mode: SavedWindowMode::Maximized,
                    x: 50.0,
                    y: 75.0,
                    width: 1200.0,
                    height: 800.0,
                }),
                project_panel_width: Some(300.0),
                output_panel_height: Some(240.0),
            },
            editor_layouts: BTreeMap::from([(
                root.join("demo/demo.alp"),
                EditorLayout {
                    center: SavedPane::Split {
                        axis: SavedPaneAxis::Horizontal,
                        children: vec![
                            SavedPaneChild {
                                pane: SavedPane::Tabs {
                                    tabs: vec![SavedTab::File {
                                        path: root.join("demo/source/top.luc"),
                                    }],
                                    active: 0,
                                },
                                size: Some(500.0),
                            },
                            SavedPaneChild {
                                pane: SavedPane::Tabs {
                                    tabs: vec![SavedTab::SerialTerminal],
                                    active: 0,
                                },
                                size: Some(700.0),
                            },
                        ],
                    },
                    active_file: Some(root.join("demo/source/top.luc")),
                },
            )]),
            shortcuts: BTreeMap::from([
                ("build.build_project".to_owned(), Some("f7".to_owned())),
                ("file.open_project".to_owned(), None),
            ]),
        };
        store.update(saved.clone()).unwrap();

        let reloaded = SettingsStore::load_from(settings_path);
        assert_eq!(reloaded.settings(), &saved);
        let build_config = reloaded.settings().to_build_config();
        assert_eq!(build_config.vivado_path, Some(vivado_dir));
        assert_eq!(build_config.icecube_path, Some(icecube_dir));
        assert_eq!(build_config.icecube_license, Some(license));
        assert_eq!(build_config.ice40_backend, Ice40Backend::OpenSource);
        assert_eq!(build_config.artix7_backend, Artix7Backend::OpenSource);

        let invalid = ToolSettings {
            vivado_path: Some(root.join("does-not-exist")),
            ..Default::default()
        };
        assert!(store.update(invalid).is_err());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn line_wrap_preferences_default_and_persist() {
        let root = std::env::temp_dir().join(format!("alchitry-gui-wrap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let settings_path = root.join("gui_settings.json");

        // Older settings files without wrap fields keep their paths and use defaults.
        fs::create_dir_all(&root).unwrap();
        fs::write(
            &settings_path,
            r#"{"last_project":"/tmp/demo.alp","tclsh_path":"/usr/bin/tclsh"}"#,
        )
        .unwrap();
        let mut store = SettingsStore::load_from(settings_path.clone());
        assert_eq!(
            store.settings().last_project,
            Some(PathBuf::from("/tmp/demo.alp"))
        );
        assert!(!store.line_wrap(LineWrapTarget::Editor));
        assert!(store.line_wrap(LineWrapTarget::BuildLog));
        assert!(!store.settings().cu_open_source_build);
        assert!(!store.settings().au_pt_open_source_build);
        assert_eq!(store.settings().layout, WorkspaceLayout::default());
        assert!(store.settings().editor_layouts.is_empty());
        assert_eq!(
            store.settings().to_build_config().ice40_backend,
            Ice40Backend::IceCube
        );
        assert_eq!(
            store.settings().to_build_config().artix7_backend,
            Artix7Backend::Vivado
        );

        store.set_line_wrap(LineWrapTarget::Editor, true).unwrap();
        store
            .set_line_wrap(LineWrapTarget::BuildLog, false)
            .unwrap();
        let reloaded = SettingsStore::load_from(settings_path);
        assert!(reloaded.line_wrap(LineWrapTarget::Editor));
        assert!(!reloaded.line_wrap(LineWrapTarget::BuildLog));
        assert_eq!(
            reloaded.settings().last_project,
            Some(PathBuf::from("/tmp/demo.alp"))
        );
        assert_eq!(reloaded.settings().theme, ThemeMode::Dark);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_and_editor_layout_setters_persist() {
        let root = std::env::temp_dir().join(format!("alchitry-gui-layout-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let settings_path = root.join("gui_settings.json");
        let project = root.join("Demo").join("Demo.alp");
        let layout = WorkspaceLayout {
            window: Some(SavedWindowBounds {
                mode: SavedWindowMode::Windowed,
                x: 25.0,
                y: 40.0,
                width: 1100.0,
                height: 750.0,
            }),
            project_panel_width: Some(280.0),
            output_panel_height: Some(210.0),
        };
        let editor_layout = EditorLayout {
            center: SavedPane::Tabs {
                tabs: vec![SavedTab::File {
                    path: root.join("Demo").join("top.luc"),
                }],
                active: 0,
            },
            active_file: Some(root.join("Demo").join("top.luc")),
        };

        let mut store = SettingsStore::load_from(settings_path.clone());
        store.set_workspace_layout(layout.clone());
        store.set_editor_layout(project.clone(), Some(editor_layout.clone()));
        let reloaded = SettingsStore::load_from(settings_path.clone());
        assert_eq!(reloaded.settings().layout, layout);
        assert_eq!(reloaded.editor_layout(&project), Some(&editor_layout));

        store.set_editor_layout(project.clone(), None);
        assert!(
            SettingsStore::load_from(settings_path)
                .editor_layout(&project)
                .is_none()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_tracks_last_project_and_defaults_for_older_settings() {
        let root =
            std::env::temp_dir().join(format!("alchitry-gui-workspace-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let settings_path = root.join("gui_settings.json");
        let mut store = SettingsStore::load_from(settings_path.clone());
        let workspace = root.join("projects");
        let project_file = workspace.join("Demo").join("Demo.alp");

        store.set_last_project(Some(project_file.clone()));
        assert_eq!(store.settings().workspace, Some(workspace.clone()));
        assert_eq!(store.default_workspace(), workspace);
        assert_eq!(
            SettingsStore::load_from(settings_path.clone())
                .settings()
                .workspace,
            Some(root.join("projects"))
        );

        store.set_workspace(root.join("saved-workspace"));
        assert_eq!(store.default_workspace(), root.join("saved-workspace"));

        fs::write(
            &settings_path,
            r#"{"last_project":"/tmp/projects/Demo/Demo.alp"}"#,
        )
        .unwrap();
        let legacy = SettingsStore::load_from(settings_path);
        assert_eq!(legacy.default_workspace(), PathBuf::from("/tmp/projects"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn scrollbar_styles_default_for_old_settings_and_persist() {
        let root =
            std::env::temp_dir().join(format!("alchitry-gui-scrollbar-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let settings_path = root.join("gui_settings.json");
        fs::write(&settings_path, r#"{"last_project":"/tmp/demo.alp"}"#).unwrap();

        let mut store = SettingsStore::load_from(settings_path.clone());
        assert_eq!(
            store.scrollbar_style(LineWrapTarget::Editor),
            ScrollbarStyle::Minimap
        );
        assert_eq!(
            store.scrollbar_style(LineWrapTarget::BuildLog),
            ScrollbarStyle::Minimap
        );

        let mut updated = store.settings().clone();
        updated.editor_scrollbar = ScrollbarStyle::Minimal;
        updated.build_log_scrollbar = ScrollbarStyle::Minimal;
        store.update(updated).unwrap();

        let reloaded = SettingsStore::load_from(settings_path);
        assert_eq!(
            reloaded.scrollbar_style(LineWrapTarget::Editor),
            ScrollbarStyle::Minimal
        );
        assert_eq!(
            reloaded.scrollbar_style(LineWrapTarget::BuildLog),
            ScrollbarStyle::Minimal
        );
        let serialized = serde_json::to_value(reloaded.settings()).unwrap();
        assert_eq!(serialized["editor_scrollbar"], "minimal");
        assert_eq!(serialized["build_log_scrollbar"], "minimal");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn open_source_cu_build_does_not_require_icecube_installation_or_license() {
        let settings = ToolSettings {
            cu_open_source_build: true,
            icecube_path: Some(PathBuf::from("missing-icecube")),
            icecube_license: Some(PathBuf::from("missing-license.dat")),
            ..Default::default()
        };
        assert!(settings.validate_for_save().is_ok());
        assert_eq!(
            settings.to_build_config().ice40_backend,
            Ice40Backend::OpenSource
        );
    }

    #[test]
    fn open_source_au_pt_build_does_not_require_vivado() {
        let settings = ToolSettings {
            au_pt_open_source_build: true,
            vivado_path: Some(PathBuf::from("missing-vivado")),
            ..Default::default()
        };
        assert!(settings.validate_for_save().is_ok());
        assert_eq!(
            settings.to_build_config().artix7_backend,
            Artix7Backend::OpenSource
        );
    }

    #[test]
    fn shortcut_overrides_default_persist_and_validate() {
        let root =
            std::env::temp_dir().join(format!("alchitry-gui-shortcuts-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let settings_path = root.join("gui_settings.json");

        fs::write(&settings_path, r#"{"last_project":"/tmp/demo.alp"}"#).unwrap();
        let mut store = SettingsStore::load_from(settings_path.clone());
        assert!(store.settings().shortcuts.is_empty());

        let mut updated = store.settings().clone();
        updated
            .shortcuts
            .insert("build.build_project".to_owned(), Some("ctrl-b".to_owned()));
        updated.shortcuts.insert("file.save".to_owned(), None);
        store.update(updated.clone()).unwrap();

        let reloaded = SettingsStore::load_from(settings_path);
        assert_eq!(reloaded.settings().shortcuts, updated.shortcuts);

        let mut invalid = reloaded.settings().clone();
        invalid.shortcuts.insert(
            "build.build_project".to_owned(),
            Some("not-a-valid-key-combo".to_owned()),
        );
        assert!(store.update(invalid).is_err());

        let _ = fs::remove_dir_all(root);
    }
}
