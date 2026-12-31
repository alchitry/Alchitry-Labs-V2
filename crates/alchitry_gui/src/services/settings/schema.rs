use std::{collections::BTreeMap, path::PathBuf};

use alchitry_build::{
    Artix7Backend, BuildConfig, BuildTimingStrategy, Ice40Backend, resolve_icecube_paths,
    resolve_vivado_executable,
};
use alchitry_library::ComponentLibrary;
use serde::{Deserialize, Serialize};

use crate::theme::{
    DEFAULT_EDITOR_FONT_SIZE, DEFAULT_UI_SCALE, MAX_EDITOR_FONT_SIZE, MAX_UI_SCALE,
    MIN_EDITOR_FONT_SIZE, MIN_UI_SCALE,
};

use super::validation::clean_path;

fn default_ui_scale() -> f32 {
    DEFAULT_UI_SCALE
}

fn default_editor_font_size() -> f32 {
    DEFAULT_EDITOR_FONT_SIZE
}

fn default_sv_indent_spaces() -> usize {
    2
}

pub(crate) const MAX_RECENT_PROJECTS: usize = 10;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RecentProject {
    pub path: PathBuf,
    pub name: String,
    pub board: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ToolSettings {
    #[serde(default)]
    pub theme: ThemeMode,
    #[serde(default = "default_ui_scale")]
    pub ui_scale: f32,
    #[serde(default = "default_editor_font_size")]
    pub editor_font_size: f32,
    pub vivado_path: Option<PathBuf>,
    pub icecube_path: Option<PathBuf>,
    pub icecube_license: Option<PathBuf>,
    pub user_library_path: Option<PathBuf>,
    #[serde(default)]
    pub cu_open_source_build: bool,
    #[serde(default)]
    pub au_pt_open_source_build: bool,
    #[serde(default)]
    pub stale_build_behavior: StaleBuildBehavior,
    #[serde(default)]
    pub failed_timing_load_behavior: FailedTimingLoadBehavior,
    #[serde(default)]
    pub always_save_vivado_checkpoint: bool,
    #[serde(default)]
    pub build_timing_strategy: BuildTimingStrategy,
    pub last_project: Option<PathBuf>,
    #[serde(default)]
    pub recent_projects: Vec<RecentProject>,
    pub workspace: Option<PathBuf>,
    pub editor_line_wrap: bool,
    pub build_log_line_wrap: bool,
    pub editor_scrollbar: ScrollbarStyle,
    pub build_log_scrollbar: ScrollbarStyle,
    #[serde(default = "default_sv_indent_spaces")]
    pub sv_indent_spaces: usize,
    #[serde(default)]
    pub keymap: KeymapPreset,
    #[serde(default)]
    pub shortcuts: BTreeMap<String, Option<String>>,
    #[serde(default)]
    pub show_fps: bool,
    #[serde(default)]
    pub send_analytics: Option<bool>,
    #[serde(default)]
    pub send_crash_reports: Option<bool>,
    #[serde(default)]
    pub window_mode: AppWindowMode,
    #[serde(default)]
    pub loader_bin_file: Option<PathBuf>,
    #[serde(default)]
    pub loader_recent_files: Vec<PathBuf>,
    #[serde(default)]
    pub loader_window: Option<SavedWindowBounds>,
}

impl Default for ToolSettings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::default(),
            ui_scale: DEFAULT_UI_SCALE,
            editor_font_size: DEFAULT_EDITOR_FONT_SIZE,
            vivado_path: None,
            icecube_path: None,
            icecube_license: None,
            user_library_path: None,
            cu_open_source_build: false,
            au_pt_open_source_build: false,
            stale_build_behavior: StaleBuildBehavior::default(),
            failed_timing_load_behavior: FailedTimingLoadBehavior::default(),
            always_save_vivado_checkpoint: false,
            build_timing_strategy: BuildTimingStrategy::default(),
            last_project: None,
            recent_projects: Vec::new(),
            workspace: None,
            editor_line_wrap: false,
            build_log_line_wrap: true,
            editor_scrollbar: ScrollbarStyle::Minimap,
            build_log_scrollbar: ScrollbarStyle::Minimap,
            sv_indent_spaces: default_sv_indent_spaces(),
            keymap: KeymapPreset::default(),
            shortcuts: BTreeMap::new(),
            show_fps: false,
            send_analytics: None,
            send_crash_reports: None,
            window_mode: AppWindowMode::default(),
            loader_bin_file: None,
            loader_recent_files: Vec::new(),
            loader_window: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AppWindowMode {
    #[default]
    Labs,
    Loader,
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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SavedPaneChild {
    pub pane: SavedPane,
    pub size: Option<f32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum SavedTab {
    File {
        #[serde(default)]
        path: PathBuf,
    },
    SerialTerminal,
    RegisterInterface,
    HardwareDebugger,
    Simulation,
    PinPlanner,
    TimingAnalyzer,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum StaleBuildBehavior {
    #[default]
    Ask,
    Rebuild,
    Skip,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum FailedTimingLoadBehavior {
    #[default]
    Ask,
    Load,
    Block,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum KeymapPreset {
    #[default]
    JetBrains,
    VsCode,
    Eclipse,
    Xcode,
    Emacs,
}

impl KeymapPreset {
    pub(crate) const ALL: &'static [Self] = &[
        Self::JetBrains,
        Self::VsCode,
        Self::Eclipse,
        Self::Xcode,
        Self::Emacs,
    ];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::JetBrains => "jetbrains",
            Self::VsCode => "vscode",
            Self::Eclipse => "eclipse",
            Self::Xcode => "xcode",
            Self::Emacs => "emacs",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::JetBrains => "JetBrains",
            Self::VsCode => "VS Code",
            Self::Eclipse => "Eclipse",
            Self::Xcode => "Xcode",
            Self::Emacs => "Emacs",
        }
    }

    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::JetBrains => "IntelliJ IDEA, CLion, RustRover, PyCharm (default)",
            Self::VsCode => "Visual Studio Code",
            Self::Eclipse => "Eclipse, Vitis, STM32CubeIDE",
            Self::Xcode => "Apple Xcode",
            Self::Emacs => "Emacs navigation and editing",
        }
    }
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
            timing_strategy: self.build_timing_strategy,
            always_save_vivado_checkpoint: self.always_save_vivado_checkpoint,
            nextpnr_seed: None,
        }
    }

    pub fn component_library(&self) -> ComponentLibrary {
        match clean_path(self.user_library_path.as_deref()) {
            Some(directory) if directory.is_dir() => ComponentLibrary::new([directory]),
            _ => ComponentLibrary::default(),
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
        if let Some(user_library) = clean_path(self.user_library_path.as_deref())
            && !user_library.is_dir()
        {
            return Err(format!(
                "User library folder was not found at `{}`.",
                user_library.display()
            ));
        }
        if !self.ui_scale.is_finite() || !(MIN_UI_SCALE..=MAX_UI_SCALE).contains(&self.ui_scale) {
            return Err(format!(
                "UI scale must be between {}% and {}%.",
                (MIN_UI_SCALE * 100.0).round() as u32,
                (MAX_UI_SCALE * 100.0).round() as u32,
            ));
        }
        if !self.editor_font_size.is_finite()
            || !(MIN_EDITOR_FONT_SIZE..=MAX_EDITOR_FONT_SIZE).contains(&self.editor_font_size)
        {
            return Err(format!(
                "Editor text size must be between {} px and {} px.",
                MIN_EDITOR_FONT_SIZE.round() as u32,
                MAX_EDITOR_FONT_SIZE.round() as u32,
            ));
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
