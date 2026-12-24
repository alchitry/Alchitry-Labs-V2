mod schema;
mod store;
mod validation;

pub(crate) use schema::{
    AppWindowMode, EditorLayout, KeymapPreset, LineWrapTarget, RecentProject, SavedPane,
    SavedPaneAxis, SavedPaneChild, SavedTab, SavedWindowBounds, SavedWindowMode, ScrollbarStyle,
    StaleBuildBehavior, ThemeMode, ToolSettings,
};
#[cfg(test)]
pub(crate) use schema::{MAX_RECENT_PROJECTS, WorkspaceLayout};
pub(crate) use store::SettingsStore;
pub(crate) use validation::{
    clean_input_path, clean_path, icecube_license_status, icecube_status, user_library_status,
    vivado_status,
};

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, fs, path::PathBuf};

    use alchitry_build::{Artix7Backend, Ice40Backend};

    use super::{
        EditorLayout, KeymapPreset, LineWrapTarget, MAX_RECENT_PROJECTS, RecentProject, SavedPane,
        SavedPaneAxis, SavedPaneChild, SavedTab, SavedWindowBounds, SavedWindowMode,
        ScrollbarStyle, SettingsStore, StaleBuildBehavior, ThemeMode, ToolSettings,
        WorkspaceLayout,
    };

    #[test]
    fn settings_store_round_trips_all_fields_and_builds_config() {
        let root = std::env::temp_dir().join(format!(
            "alchitry-gui-settings-roundtrip-{}",
            std::process::id()
        ));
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
            ui_scale: 1.25,
            editor_font_size: 16.0,
            vivado_path: Some(vivado_dir.clone()),
            icecube_path: Some(icecube_dir.clone()),
            icecube_license: Some(license.clone()),
            user_library_path: None,
            cu_open_source_build: true,
            au_pt_open_source_build: true,
            stale_build_behavior: StaleBuildBehavior::Rebuild,
            last_project: Some(root.join("demo/demo.alp")),
            recent_projects: vec![
                RecentProject {
                    path: root.join("demo/demo.alp"),
                    name: "Demo".to_owned(),
                    board: Some("Alchitry Au V2".to_owned()),
                },
                RecentProject {
                    path: root.join("blinky/blinky.alp"),
                    name: "Blinky".to_owned(),
                    board: None,
                },
            ],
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
            keymap: KeymapPreset::VsCode,
            shortcuts: BTreeMap::from([
                ("build.build_project".to_owned(), Some("f7".to_owned())),
                ("file.open_project".to_owned(), None),
            ]),
            show_fps: true,
            send_analytics: Some(true),
            send_crash_reports: Some(false),
            window_mode: super::AppWindowMode::Loader,
            loader_bin_file: Some(root.join("demo/build/alchitry_top.bin")),
            loader_recent_files: vec![
                root.join("demo/build/alchitry_top.bin"),
                root.join("other/build/top.bin"),
            ],
            loader_window: Some(SavedWindowBounds {
                mode: SavedWindowMode::Windowed,
                x: 120.0,
                y: 90.0,
                width: 660.0,
                height: 620.0,
            }),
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

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn settings_store_rejects_invalid_vivado_path() {
        let root = std::env::temp_dir().join(format!(
            "alchitry-gui-settings-invalid-vivado-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let mut store = SettingsStore::in_memory(ToolSettings::default());
        let invalid = ToolSettings {
            vivado_path: Some(root.join("does-not-exist")),
            ..Default::default()
        };
        assert!(store.update(invalid).is_err());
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
        assert_eq!(
            store.settings().stale_build_behavior,
            StaleBuildBehavior::Ask
        );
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
        assert_eq!(store.settings().keymap, KeymapPreset::JetBrains);
        assert!(store.settings().shortcuts.is_empty());

        let mut updated = store.settings().clone();
        updated.keymap = KeymapPreset::Eclipse;
        updated
            .shortcuts
            .insert("build.build_project".to_owned(), Some("ctrl-b".to_owned()));
        updated.shortcuts.insert("file.save".to_owned(), None);
        store.update(updated.clone()).unwrap();

        let reloaded = SettingsStore::load_from(settings_path);
        assert_eq!(reloaded.settings().keymap, KeymapPreset::Eclipse);
        assert_eq!(reloaded.settings().shortcuts, updated.shortcuts);
        let serialized = serde_json::to_value(reloaded.settings()).unwrap();
        assert_eq!(serialized["keymap"], "eclipse");

        let mut invalid = reloaded.settings().clone();
        invalid.shortcuts.insert(
            "build.build_project".to_owned(),
            Some("not-a-valid-key-combo".to_owned()),
        );
        assert!(store.update(invalid).is_err());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn user_library_setting_validates_persists_and_reports_status() {
        let root =
            std::env::temp_dir().join(format!("alchitry-gui-user-lib-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let user_lib = root.join("my_library");
        fs::create_dir_all(user_lib.join("components/Custom")).unwrap();
        fs::write(
            user_lib.join("components/Custom/my_mod.luc"),
            "module my_mod () { always {} }\n",
        )
        .unwrap();

        let (ok_none, msg_none) = super::user_library_status(None);
        assert!(ok_none);
        assert!(msg_none.contains("No user library"));

        let (ok_missing, _) = super::user_library_status(Some(&root.join("missing")));
        assert!(!ok_missing);

        let (ok_found, msg_found) = super::user_library_status(Some(&user_lib));
        assert!(ok_found);
        assert!(
            msg_found.contains("Using components folder"),
            "got: {msg_found}"
        );

        let settings_path = root.join("gui_settings.json");
        let mut store = SettingsStore::load_from(settings_path.clone());
        let valid = ToolSettings {
            user_library_path: Some(user_lib.clone()),
            ..Default::default()
        };
        store.update(valid.clone()).unwrap();

        let reloaded = SettingsStore::load_from(settings_path);
        assert_eq!(
            reloaded.settings().user_library_path,
            Some(user_lib.clone())
        );
        assert!(
            reloaded
                .settings()
                .component_library()
                .find("Custom/my_mod.luc")
                .is_some()
        );

        let invalid = ToolSettings {
            user_library_path: Some(root.join("missing")),
            ..Default::default()
        };
        assert!(store.update(invalid).is_err());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn stale_build_behavior_defaults_and_persists() {
        let root = std::env::temp_dir().join(format!(
            "alchitry-gui-stale-behavior-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let settings_path = root.join("gui_settings.json");

        fs::write(&settings_path, r#"{"last_project":"/tmp/demo.alp"}"#).unwrap();
        let mut store = SettingsStore::load_from(settings_path.clone());
        assert_eq!(
            store.settings().stale_build_behavior,
            StaleBuildBehavior::Ask
        );

        store
            .set_stale_build_behavior(StaleBuildBehavior::Rebuild)
            .unwrap();
        assert_eq!(
            SettingsStore::load_from(settings_path.clone())
                .settings()
                .stale_build_behavior,
            StaleBuildBehavior::Rebuild
        );

        store
            .set_stale_build_behavior(StaleBuildBehavior::Skip)
            .unwrap();
        let reloaded = SettingsStore::load_from(settings_path);
        assert_eq!(
            reloaded.settings().stale_build_behavior,
            StaleBuildBehavior::Skip
        );
        let serialized = serde_json::to_value(reloaded.settings()).unwrap();
        assert_eq!(serialized["stale_build_behavior"], "skip");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn ui_scale_and_editor_font_size_default_validate_and_persist() {
        let root = std::env::temp_dir().join(format!(
            "alchitry-gui-scale-and-font-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let settings_path = root.join("gui_settings.json");

        // Older settings files without ui_scale or editor_font_size use defaults.
        fs::write(&settings_path, r#"{"last_project":"/tmp/demo.alp"}"#).unwrap();
        let mut store = SettingsStore::load_from(settings_path.clone());
        assert_eq!(store.settings().ui_scale, crate::theme::DEFAULT_UI_SCALE);
        assert_eq!(
            store.settings().editor_font_size,
            crate::theme::DEFAULT_EDITOR_FONT_SIZE
        );

        let mut updated = store.settings().clone();
        updated.ui_scale = 1.5;
        updated.editor_font_size = 24.0;
        store.update(updated).unwrap();

        let reloaded = SettingsStore::load_from(settings_path);
        assert_eq!(reloaded.settings().ui_scale, 1.5);
        assert_eq!(reloaded.settings().editor_font_size, 24.0);

        for invalid_scale in [0.1, 3.0, f32::NAN, f32::INFINITY] {
            let invalid = ToolSettings {
                ui_scale: invalid_scale,
                ..Default::default()
            };
            assert!(store.update(invalid).is_err());
        }
        for invalid_font_size in [4.0, 96.0, f32::NAN, f32::INFINITY] {
            let invalid = ToolSettings {
                editor_font_size: invalid_font_size,
                ..Default::default()
            };
            assert!(store.update(invalid).is_err());
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn telemetry_preferences_default_to_none_and_persist() {
        let root =
            std::env::temp_dir().join(format!("alchitry-gui-telemetry-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let settings_path = root.join("gui_settings.json");

        fs::write(&settings_path, r#"{"last_project":"/tmp/demo.alp"}"#).unwrap();
        let mut store = SettingsStore::load_from(settings_path.clone());
        assert_eq!(store.settings().send_analytics, None);
        assert_eq!(store.settings().send_crash_reports, None);

        store.set_telemetry_preferences(true, false).unwrap();
        let reloaded = SettingsStore::load_from(settings_path);
        assert_eq!(reloaded.settings().send_analytics, Some(true));
        assert_eq!(reloaded.settings().send_crash_reports, Some(false));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn recent_projects_backwards_compatible_and_persist_with_dedup_ordering_capping_and_removal() {
        let root = std::env::temp_dir().join(format!(
            "alchitry-gui-recent-projects-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let settings_path = root.join("gui_settings.json");

        // Legacy settings JSON without `recent_projects` deserializes cleanly.
        fs::write(
            &settings_path,
            r#"{"last_project":"/tmp/legacy/legacy.alp","theme":"dark"}"#,
        )
        .unwrap();
        let mut store = SettingsStore::load_from(settings_path.clone());
        assert!(store.recent_projects().is_empty());

        // Entries are stored most-recent-first and capped at MAX_RECENT_PROJECTS.
        for index in 0..(MAX_RECENT_PROJECTS + 3) {
            let path = root.join(format!("proj_{index}/proj_{index}.alp"));
            store.record_recent_project(
                path,
                format!("Project {index}"),
                Some(format!("Board {index}")),
            );
        }
        assert_eq!(store.recent_projects().len(), MAX_RECENT_PROJECTS);
        assert_eq!(store.recent_projects()[0].name, "Project 12");
        assert_eq!(
            store.recent_projects().last().unwrap().name,
            "Project 3",
            "oldest entries beyond the cap should be evicted"
        );

        // Re-recording an existing project moves it to the top and refreshes metadata without duplicating.
        let promoted_path = root.join("proj_5/proj_5.alp");
        store.record_recent_project(
            promoted_path.clone(),
            "Project 5 Renamed".to_owned(),
            Some("Alchitry Cu V2".to_owned()),
        );
        assert_eq!(store.recent_projects().len(), MAX_RECENT_PROJECTS);
        assert_eq!(store.recent_projects()[0].path, promoted_path);
        assert_eq!(store.recent_projects()[0].name, "Project 5 Renamed");
        assert_eq!(
            store.recent_projects()[0].board.as_deref(),
            Some("Alchitry Cu V2")
        );
        assert_eq!(
            store
                .recent_projects()
                .iter()
                .filter(|entry| entry.path == promoted_path)
                .count(),
            1
        );

        // Updating metadata in-place preserves list order.
        let second_path = store.recent_projects()[1].path.clone();
        store.update_recent_project_metadata(
            &second_path,
            "Updated In Place".to_owned(),
            Some("Alchitry Au+".to_owned()),
        );
        assert_eq!(store.recent_projects()[1].path, second_path);
        assert_eq!(store.recent_projects()[1].name, "Updated In Place");
        assert_eq!(
            store.recent_projects()[1].board.as_deref(),
            Some("Alchitry Au+")
        );

        // Persisted entries survive reload from disk.
        let reloaded = SettingsStore::load_from(settings_path.clone());
        assert_eq!(reloaded.recent_projects(), store.recent_projects());

        // Removing a single entry removes only that project.
        store.remove_recent_project(&promoted_path);
        assert_eq!(store.recent_projects().len(), MAX_RECENT_PROJECTS - 1);
        assert!(
            !store
                .recent_projects()
                .iter()
                .any(|entry| entry.path == promoted_path)
        );
        assert_eq!(
            SettingsStore::load_from(settings_path.clone())
                .recent_projects()
                .len(),
            MAX_RECENT_PROJECTS - 1
        );

        // Blank project names fall back to the file stem; blank board strings become None.
        let fallback_path = root.join("fallback_demo/my_blinky.alp");
        store.record_recent_project(
            fallback_path.clone(),
            "   ".to_owned(),
            Some("   ".to_owned()),
        );
        assert_eq!(store.recent_projects()[0].name, "my_blinky");
        assert_eq!(store.recent_projects()[0].board, None);

        // Clearing removes all entries and persists.
        store.clear_recent_projects();
        assert!(store.recent_projects().is_empty());
        assert!(
            SettingsStore::load_from(settings_path)
                .recent_projects()
                .is_empty()
        );

        let _ = fs::remove_dir_all(root);
    }
}
