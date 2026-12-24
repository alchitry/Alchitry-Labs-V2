//! Per-project persistent workspace state stored in `<project_root>/workspace.json`
//! (in the same directory as the `.alp` project file).
//!
//! Stores per-project IDE layout (window bounds, panel sizes, editor tabs/splits)
//! alongside per-project tool state such as Register Interface settings.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};

use crate::panels::register_interface::{
    REGISTER_MAP_VERSION, RegisterMapFile, normalize_register_map,
};

use super::schema::{EditorLayout, SavedPane, SavedTab, WorkspaceLayout};

pub(crate) const PROJECT_WORKSPACE_FILENAME: &str = "workspace.json";
pub(crate) const PROJECT_WORKSPACE_VERSION: u32 = 1;

const fn default_version() -> u32 {
    PROJECT_WORKSPACE_VERSION
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ProjectWorkspaceState {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub layout: WorkspaceLayout,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_layout: Option<EditorLayout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub register_interface: Option<RegisterMapFile>,
}

impl Default for ProjectWorkspaceState {
    fn default() -> Self {
        Self {
            version: PROJECT_WORKSPACE_VERSION,
            layout: WorkspaceLayout::default(),
            editor_layout: None,
            register_interface: None,
        }
    }
}

pub(crate) fn project_workspace_path(project_root: &Path) -> PathBuf {
    project_root.join(PROJECT_WORKSPACE_FILENAME)
}

fn is_virtual_path(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    raw.starts_with("alchitry-component:") || raw.contains("://")
}

fn relativize_path(path: &Path, project_root: &Path) -> PathBuf {
    if is_virtual_path(path) {
        return path.to_path_buf();
    }
    path.strip_prefix(project_root)
        .map(Path::to_path_buf)
        .unwrap_or_else(|_| path.to_path_buf())
}

fn resolve_path(path: &Path, project_root: &Path) -> PathBuf {
    if path.is_absolute() || is_virtual_path(path) {
        path.to_path_buf()
    } else {
        project_root.join(path)
    }
}

fn map_saved_pane_paths(pane: &mut SavedPane, transform: &impl Fn(&Path) -> PathBuf) {
    match pane {
        SavedPane::Split { children, .. } => {
            for child in children {
                map_saved_pane_paths(&mut child.pane, transform);
            }
        }
        SavedPane::Tabs { tabs, .. } => {
            for tab in tabs {
                if let SavedTab::File { path } = tab {
                    *path = transform(path);
                }
            }
        }
    }
}

fn map_editor_layout_paths(layout: &mut EditorLayout, transform: &impl Fn(&Path) -> PathBuf) {
    map_saved_pane_paths(&mut layout.center, transform);
    if let Some(active) = layout.active_file.as_mut() {
        *active = transform(active);
    }
}

fn normalize_for_save(state: &ProjectWorkspaceState, project_root: &Path) -> ProjectWorkspaceState {
    let mut normalized = state.clone();
    normalized.version = PROJECT_WORKSPACE_VERSION;
    if let Some(editor_layout) = normalized.editor_layout.as_mut() {
        map_editor_layout_paths(editor_layout, &|path| relativize_path(path, project_root));
    }
    if let Some(reg_map) = normalized.register_interface.as_mut() {
        reg_map.version = REGISTER_MAP_VERSION;
        let _ = normalize_register_map(reg_map);
    }
    normalized
}

fn serialize_normalized(normalized: &ProjectWorkspaceState) -> Result<String, String> {
    let mut json = serde_json::to_string_pretty(normalized)
        .map_err(|error| format!("Failed to serialize workspace state: {error}"))?;
    json.push('\n');
    Ok(json)
}

pub(crate) fn deserialize_project_workspace(
    json: &str,
    project_root: &Path,
) -> Result<ProjectWorkspaceState, String> {
    let mut state: ProjectWorkspaceState = serde_json::from_str(json)
        .map_err(|error| format!("Failed to parse workspace.json: {error}"))?;
    if state.version == 0 || state.version > PROJECT_WORKSPACE_VERSION {
        return Err(format!(
            "Unsupported workspace version {} (expected 1..={PROJECT_WORKSPACE_VERSION})",
            state.version
        ));
    }
    if let Some(editor_layout) = state.editor_layout.as_mut() {
        map_editor_layout_paths(editor_layout, &|path| resolve_path(path, project_root));
    }
    if let Some(reg_map) = state.register_interface.as_mut() {
        normalize_register_map(reg_map)?;
    }
    Ok(state)
}

pub(crate) fn load_project_workspace(
    project_root: &Path,
) -> Result<Option<ProjectWorkspaceState>, String> {
    let path = project_workspace_path(project_root);
    if !path.is_file() {
        return Ok(None);
    }
    let contents = fs::read_to_string(&path)
        .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
    deserialize_project_workspace(&contents, project_root).map(Some)
}

#[cfg(test)]
pub(crate) fn save_project_workspace(
    project_root: &Path,
    state: &ProjectWorkspaceState,
) -> Result<(), String> {
    let path = project_workspace_path(project_root);
    let normalized = normalize_for_save(state, project_root);
    let json = serialize_normalized(&normalized)?;
    write_atomic(&path, &json)
}

pub(crate) fn update_project_workspace(
    project_root: &Path,
    mutate: impl FnOnce(&mut ProjectWorkspaceState),
) -> Result<(), String> {
    let path = project_workspace_path(project_root);
    let existed = path.is_file();
    let existing = load_project_workspace(project_root)
        .ok()
        .flatten()
        .unwrap_or_default();
    let before = normalize_for_save(&existing, project_root);

    let mut updated = existing;
    mutate(&mut updated);
    let after = normalize_for_save(&updated, project_root);

    if existed && before == after {
        return Ok(());
    }
    let json = serialize_normalized(&after)?;
    write_atomic(&path, &json)
}

fn write_atomic(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create directory {}: {error}", parent.display()))?;
    }
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let tmp_seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_extension(format!("json.tmp.{}.{tmp_seq}", std::process::id()));
    fs::write(&temp, contents)
        .map_err(|error| format!("Failed to write {}: {error}", path.display()))?;
    fs::rename(&temp, path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        format!("Failed to save {}: {error}", path.display())
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        panels::register_interface::{Radix, SavedRegisterEntry},
        services::settings::{SavedPaneAxis, SavedPaneChild, SavedWindowBounds, SavedWindowMode},
    };

    fn temp_project_root(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "alchitry-proj-ws-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn workspace_round_trips_layout_editor_and_registers_with_relative_paths() {
        let root = temp_project_root("roundtrip");
        let top_path = root.join("source").join("alchitry_top.luc");
        let component_path =
            PathBuf::from("alchitry-component:/Conditioning/reset_conditioner.luc");
        let external_path = root.parent().unwrap().join("external.luc");

        let state = ProjectWorkspaceState {
            version: PROJECT_WORKSPACE_VERSION,
            layout: WorkspaceLayout {
                window: Some(SavedWindowBounds {
                    mode: SavedWindowMode::Maximized,
                    x: 40.0,
                    y: 60.0,
                    width: 1280.0,
                    height: 820.0,
                }),
                project_panel_width: Some(310.0),
                output_panel_height: Some(245.0),
            },
            editor_layout: Some(EditorLayout {
                center: SavedPane::Split {
                    axis: SavedPaneAxis::Horizontal,
                    children: vec![
                        SavedPaneChild {
                            pane: SavedPane::Tabs {
                                tabs: vec![
                                    SavedTab::File {
                                        path: top_path.clone(),
                                    },
                                    SavedTab::File {
                                        path: component_path.clone(),
                                    },
                                    SavedTab::File {
                                        path: external_path.clone(),
                                    },
                                ],
                                active: 0,
                            },
                            size: Some(600.0),
                        },
                        SavedPaneChild {
                            pane: SavedPane::Tabs {
                                tabs: vec![SavedTab::RegisterInterface, SavedTab::SerialTerminal],
                                active: 0,
                            },
                            size: Some(500.0),
                        },
                    ],
                },
                active_file: Some(top_path.clone()),
            }),
            register_interface: Some(RegisterMapFile {
                show_labels: true,
                show_config: false,
                address_radix: Radix::Hex,
                registers: vec![SavedRegisterEntry {
                    address: 0x10,
                    label: "Control".to_owned(),
                    radix: Radix::Hex,
                    signed: false,
                    frac_bits: 0,
                    watching: true,
                    show_graph: false,
                    show_bits: true,
                }],
                ..RegisterMapFile::default()
            }),
        };

        save_project_workspace(&root, &state).unwrap();
        let disk_path = project_workspace_path(&root);
        assert_eq!(disk_path, root.join("workspace.json"));
        assert!(disk_path.is_file());

        // On disk, project-local paths are stored relative to project_root for portability.
        let raw_json = fs::read_to_string(&disk_path).unwrap();
        let expected_rel = PathBuf::from("source").join("alchitry_top.luc");
        let parsed_raw: serde_json::Value = serde_json::from_str(&raw_json).unwrap();
        assert_eq!(
            parsed_raw["editor_layout"]["active_file"].as_str(),
            Some(expected_rel.to_string_lossy().as_ref())
        );

        let loaded = load_project_workspace(&root).unwrap().unwrap();
        assert_eq!(loaded, state);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn update_project_workspace_preserves_unrelated_sections() {
        let root = temp_project_root("preserve");
        let top_path = root.join("source").join("top.luc");

        update_project_workspace(&root, |state| {
            state.layout.project_panel_width = Some(295.0);
            state.editor_layout = Some(EditorLayout {
                center: SavedPane::Tabs {
                    tabs: vec![SavedTab::File {
                        path: top_path.clone(),
                    }],
                    active: 0,
                },
                active_file: Some(top_path.clone()),
            });
        })
        .unwrap();

        update_project_workspace(&root, |state| {
            state.register_interface = Some(RegisterMapFile {
                show_labels: true,
                registers: vec![SavedRegisterEntry::new(4)],
                ..RegisterMapFile::default()
            });
        })
        .unwrap();

        update_project_workspace(&root, |state| {
            state.layout.output_panel_height = Some(190.0);
        })
        .unwrap();

        let loaded = load_project_workspace(&root).unwrap().unwrap();
        assert_eq!(loaded.layout.project_panel_width, Some(295.0));
        assert_eq!(loaded.layout.output_panel_height, Some(190.0));
        assert_eq!(
            loaded
                .editor_layout
                .as_ref()
                .and_then(|layout| layout.active_file.as_ref()),
            Some(&top_path)
        );
        let reg_map = loaded.register_interface.expect("register map preserved");
        assert!(reg_map.show_labels);
        assert_eq!(reg_map.registers.len(), 1);
        assert_eq!(reg_map.registers[0].address, 4);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_unsupported_workspace_versions_and_defaults_missing_fields() {
        let root = temp_project_root("compat");
        let minimal = r#"{"future_field": true}"#;
        let parsed = deserialize_project_workspace(minimal, &root).unwrap();
        assert_eq!(parsed, ProjectWorkspaceState::default());

        assert!(deserialize_project_workspace(r#"{"version": 0}"#, &root).is_err());
        let err = deserialize_project_workspace(r#"{"version": 99}"#, &root).unwrap_err();
        assert!(err.contains("Unsupported workspace version 99"), "{err}");

        let _ = fs::remove_dir_all(&root);
    }
}
