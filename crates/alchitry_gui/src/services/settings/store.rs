use std::{
    fs,
    path::{Path, PathBuf},
};

use alchitry_boards::FpgaFamily;

use super::schema::{
    EditorLayout, LineWrapTarget, MAX_RECENT_PROJECTS, RecentProject, ScrollbarStyle,
    StaleBuildBehavior, ToolSettings, WorkspaceLayout,
};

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

    pub fn recent_projects(&self) -> &[RecentProject] {
        &self.settings.recent_projects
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

    pub fn record_recent_project(&mut self, path: PathBuf, name: String, board: Option<String>) {
        let normalized_name = normalize_recent_project_name(&path, name);
        let normalized_board = normalize_recent_project_board(board);
        let mut updated = self.settings.clone();
        updated.recent_projects.retain(|entry| entry.path != path);
        updated.recent_projects.insert(
            0,
            RecentProject {
                path,
                name: normalized_name,
                board: normalized_board,
            },
        );
        updated.recent_projects.truncate(MAX_RECENT_PROJECTS);
        if updated.recent_projects == self.settings.recent_projects {
            return;
        }
        if self.write_to_disk(&updated).is_ok() || self.path.is_none() {
            self.settings = updated;
        }
    }

    pub fn update_recent_project_metadata(
        &mut self,
        path: &Path,
        name: String,
        board: Option<String>,
    ) {
        let normalized_name = normalize_recent_project_name(path, name);
        let normalized_board = normalize_recent_project_board(board);
        let Some(index) = self
            .settings
            .recent_projects
            .iter()
            .position(|entry| entry.path == path)
        else {
            return;
        };
        if self.settings.recent_projects[index].name == normalized_name
            && self.settings.recent_projects[index].board == normalized_board
        {
            return;
        }
        let mut updated = self.settings.clone();
        updated.recent_projects[index].name = normalized_name;
        updated.recent_projects[index].board = normalized_board;
        if self.write_to_disk(&updated).is_ok() || self.path.is_none() {
            self.settings = updated;
        }
    }

    pub fn remove_recent_project(&mut self, path: &Path) {
        if !self
            .settings
            .recent_projects
            .iter()
            .any(|entry| entry.path == path)
        {
            return;
        }
        let mut updated = self.settings.clone();
        updated.recent_projects.retain(|entry| entry.path != path);
        if self.write_to_disk(&updated).is_ok() || self.path.is_none() {
            self.settings = updated;
        }
    }

    pub fn clear_recent_projects(&mut self) {
        if self.settings.recent_projects.is_empty() {
            return;
        }
        let mut updated = self.settings.clone();
        updated.recent_projects.clear();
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

    pub fn set_workspace_and_editor_layout(
        &mut self,
        workspace_layout: WorkspaceLayout,
        editor_layout: Option<(PathBuf, Option<EditorLayout>)>,
    ) {
        let workspace_changed = self.settings.layout != workspace_layout;
        let editor_changed = editor_layout.as_ref().is_some_and(|(project, layout)| {
            self.settings.editor_layouts.get(project) != layout.as_ref()
        });
        if !workspace_changed && !editor_changed {
            return;
        }
        let mut updated = self.settings.clone();
        if workspace_changed {
            updated.layout = workspace_layout;
        }
        if editor_changed && let Some((project, layout)) = editor_layout {
            if let Some(layout) = layout {
                updated.editor_layouts.insert(project, layout);
            } else {
                updated.editor_layouts.remove(&project);
            }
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

    pub fn set_open_source_build(
        &mut self,
        family: FpgaFamily,
        enabled: bool,
    ) -> Result<(), String> {
        match family {
            FpgaFamily::Ice40 => self.settings.cu_open_source_build = enabled,
            FpgaFamily::Artix7 => self.settings.au_pt_open_source_build = enabled,
        }
        self.write_to_disk(&self.settings)
    }

    pub fn set_stale_build_behavior(&mut self, behavior: StaleBuildBehavior) -> Result<(), String> {
        self.settings.stale_build_behavior = behavior;
        self.write_to_disk(&self.settings)
    }

    pub fn set_telemetry_preferences(
        &mut self,
        send_analytics: bool,
        send_crash_reports: bool,
    ) -> Result<(), String> {
        self.settings.send_analytics = Some(send_analytics);
        self.settings.send_crash_reports = Some(send_crash_reports);
        self.write_to_disk(&self.settings)
    }

    pub fn set_window_mode(&mut self, mode: super::schema::AppWindowMode) {
        if self.settings.window_mode == mode {
            return;
        }
        let mut updated = self.settings.clone();
        updated.window_mode = mode;
        if self.write_to_disk(&updated).is_ok() || self.path.is_none() {
            self.settings = updated;
        }
    }

    pub fn set_loader_bin_file(&mut self, path: Option<PathBuf>) {
        if self.settings.loader_bin_file == path {
            return;
        }
        let mut updated = self.settings.clone();
        updated.loader_bin_file = path;
        if self.write_to_disk(&updated).is_ok() || self.path.is_none() {
            self.settings = updated;
        }
    }

    pub fn record_loader_recent_file(&mut self, path: PathBuf) {
        const MAX_RECENT_LOADER_FILES: usize = 5;
        let mut recent = self.settings.loader_recent_files.clone();
        recent.retain(|existing| existing != &path);
        recent.insert(0, path.clone());
        recent.truncate(MAX_RECENT_LOADER_FILES);
        if self.settings.loader_recent_files == recent
            && self.settings.loader_bin_file.as_ref() == Some(&path)
        {
            return;
        }
        let mut updated = self.settings.clone();
        updated.loader_bin_file = Some(path);
        updated.loader_recent_files = recent;
        if self.write_to_disk(&updated).is_ok() || self.path.is_none() {
            self.settings = updated;
        }
    }

    pub fn set_loader_window_bounds(&mut self, bounds: super::schema::SavedWindowBounds) {
        if self.settings.loader_window.as_ref() == Some(&bounds) {
            return;
        }
        let mut updated = self.settings.clone();
        updated.loader_window = Some(bounds);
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

fn normalize_recent_project_name(path: &Path, name: String) -> String {
    let trimmed = name.trim();
    if !trimmed.is_empty() {
        return trimmed.to_owned();
    }
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .map(str::trim)
        .filter(|stem| !stem.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "Untitled Project".to_owned())
}

fn normalize_recent_project_board(board: Option<String>) -> Option<String> {
    board.and_then(|board| {
        let trimmed = board.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::{LineWrapTarget, SettingsStore, ToolSettings};

    fn temp_root(tag: &str) -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "alchitry-settings-store-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn load_from_malformed_json_falls_back_to_defaults() {
        let root = temp_root("malformed");
        let path = root.join("gui_settings.json");
        fs::write(&path, "{ not valid json").unwrap();

        let store = SettingsStore::load_from(path);
        assert_eq!(store.settings(), &ToolSettings::default());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn in_memory_store_updates_state_without_writing_disk() {
        let mut store = SettingsStore::in_memory(ToolSettings::default());
        store.set_line_wrap(LineWrapTarget::Editor, true).unwrap();
        assert!(store.line_wrap(LineWrapTarget::Editor));

        let proj = PathBuf::from("/tmp/ws/proj/proj.alp");
        store.set_last_project(Some(proj.clone()));
        assert_eq!(store.settings().last_project, Some(proj));
        assert_eq!(store.settings().workspace, Some(PathBuf::from("/tmp/ws")));
    }

    #[test]
    fn validate_for_save_rejects_missing_icecube_paths_unless_open_source_enabled() {
        let root = temp_root("icecube-val");
        let missing_dir = root.join("no-icecube");
        let missing_lic = root.join("no-license.dat");

        let bad_dir = ToolSettings {
            icecube_path: Some(missing_dir.clone()),
            cu_open_source_build: false,
            ..Default::default()
        };
        assert!(bad_dir.validate_for_save().is_err());

        let bad_lic = ToolSettings {
            icecube_license: Some(missing_lic.clone()),
            cu_open_source_build: false,
            ..Default::default()
        };
        assert!(bad_lic.validate_for_save().is_err());

        let open_source = ToolSettings {
            icecube_path: Some(missing_dir),
            icecube_license: Some(missing_lic),
            cu_open_source_build: true,
            ..Default::default()
        };
        assert!(open_source.validate_for_save().is_ok());

        let _ = fs::remove_dir_all(root);
    }
}
