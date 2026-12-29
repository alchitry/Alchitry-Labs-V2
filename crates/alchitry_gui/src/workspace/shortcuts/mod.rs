mod registry;

use std::{
    any::TypeId,
    collections::{BTreeMap, HashSet},
    rc::Rc,
};

use gpui_kit::{App, Global, KeyBinding, KeyBindingContextPredicate, Keystroke, OperatingSystem};

use crate::{
    panels::{
        pin_planner::{PIN_PLANNER_CONTEXT, PinPlannerRedo, PinPlannerUndo},
        simulation::{
            SIMULATION_PANEL_CONTEXT, SimFitWaveform, SimNextEdge, SimPrevEdge, SimZoomIn,
            SimZoomOut,
        },
    },
    services::settings::KeymapPreset,
    workspace::actions::{WORKSPACE_CONTEXT, register_menus},
};

pub(crate) use registry::{SHORTCUTS, ShortcutCategory, ShortcutSpec};

struct BaselineKeybindings(Vec<KeyBinding>);

impl Global for BaselineKeybindings {}

pub(crate) fn shortcut_by_id(id: &str) -> Option<&'static ShortcutSpec> {
    SHORTCUTS.iter().find(|spec| spec.id == id)
}

pub(crate) fn current_os() -> OperatingSystem {
    if cfg!(target_os = "macos") {
        OperatingSystem::Mac
    } else if cfg!(target_os = "windows") {
        OperatingSystem::Windows
    } else {
        OperatingSystem::Linux
    }
}

pub(crate) fn validate_shortcut_string(binding: &str) -> Result<(), String> {
    let trimmed = binding.trim();
    if trimmed.is_empty() {
        return Err("Shortcut cannot be empty.".to_owned());
    }
    if trimmed.split_whitespace().count() != 1 {
        return Err("Shortcuts must be a single key combination.".to_owned());
    }
    let keystroke =
        Keystroke::parse_with_os(trimmed, current_os()).map_err(|error| error.to_string())?;
    canonicalize_recorded_keystroke(&keystroke, current_os()).map(|_| ())
}

pub(crate) fn is_unmodified_shortcut_key(key: &str) -> bool {
    matches!(
        key,
        "f1" | "f2"
            | "f3"
            | "f4"
            | "f5"
            | "f6"
            | "f7"
            | "f8"
            | "f9"
            | "f10"
            | "f11"
            | "f12"
            | "f13"
            | "f14"
            | "f15"
            | "f16"
            | "f17"
            | "f18"
            | "f19"
            | "f20"
            | "f21"
            | "f22"
            | "f23"
            | "f24"
            | "f25"
            | "f26"
            | "f27"
            | "f28"
            | "f29"
            | "f30"
            | "f31"
            | "f32"
            | "f33"
            | "f34"
            | "f35"
            | "home"
            | "end"
            | "pageup"
            | "pagedown"
            | "insert"
            | "left"
            | "right"
            | "up"
            | "down"
            | "back"
            | "forward"
    )
}

pub(crate) fn canonicalize_recorded_keystroke(
    keystroke: &Keystroke,
    os: OperatingSystem,
) -> Result<String, String> {
    if keystroke.key.is_empty() || keystroke.is_modifier_key() {
        return Err("Press a non-modifier key.".to_owned());
    }
    let mut normalized = Keystroke {
        modifiers: keystroke.modifiers,
        key: keystroke.key.to_ascii_lowercase(),
        key_char: None,
    };
    if keystroke.key.len() == 1 && keystroke.key.as_bytes()[0].is_ascii_uppercase() {
        normalized.modifiers.shift = true;
    }
    let has_command_modifier = normalized.modifiers.control
        || normalized.modifiers.alt
        || normalized.modifiers.platform
        || normalized.modifiers.function;
    if !has_command_modifier && !is_unmodified_shortcut_key(&normalized.key) {
        return Err("Use a modifier (Ctrl, Alt, Cmd) or a function/navigation key.".to_owned());
    }
    let unparsed = normalized.unparse(os);
    let reparsed = Keystroke::parse_with_os(&unparsed, os).map_err(|error| error.to_string())?;
    Ok(reparsed.unparse(os))
}

pub(crate) fn effective_bindings(
    spec: &ShortcutSpec,
    preset: KeymapPreset,
    overrides: &BTreeMap<String, Option<String>>,
    os: OperatingSystem,
) -> Vec<String> {
    match overrides.get(spec.id) {
        Some(Some(binding)) => vec![binding.clone()],
        Some(None) => Vec::new(),
        None => spec
            .default_bindings(preset, os)
            .iter()
            .map(|binding| (*binding).to_owned())
            .collect(),
    }
}

pub(crate) fn effective_keystrokes(
    spec: &ShortcutSpec,
    preset: KeymapPreset,
    overrides: &BTreeMap<String, Option<String>>,
    os: OperatingSystem,
) -> Vec<Keystroke> {
    effective_bindings(spec, preset, overrides, os)
        .into_iter()
        .filter_map(|binding| Keystroke::parse_with_os(&binding, os).ok())
        .collect()
}

pub(crate) fn is_modified(
    spec: &ShortcutSpec,
    preset: KeymapPreset,
    overrides: &BTreeMap<String, Option<String>>,
    os: OperatingSystem,
) -> bool {
    let Some(override_value) = overrides.get(spec.id) else {
        return false;
    };
    let defaults = spec.default_bindings(preset, os);
    match override_value {
        None => !defaults.is_empty(),
        Some(binding) => {
            if defaults.len() != 1 {
                return true;
            }
            match (
                Keystroke::parse_with_os(binding, os),
                Keystroke::parse_with_os(defaults[0], os),
            ) {
                (Ok(current), Ok(default)) => {
                    current.modifiers != default.modifiers || current.key != default.key
                }
                _ => binding != defaults[0],
            }
        }
    }
}

pub(crate) fn set_shortcut_override(
    overrides: &mut BTreeMap<String, Option<String>>,
    spec: &ShortcutSpec,
    preset: KeymapPreset,
    new_binding: Option<String>,
    os: OperatingSystem,
) {
    let defaults = spec.default_bindings(preset, os);
    let matches_default = match &new_binding {
        None => defaults.is_empty(),
        Some(binding) => {
            defaults.len() == 1
                && match (
                    Keystroke::parse_with_os(binding, os),
                    Keystroke::parse_with_os(defaults[0], os),
                ) {
                    (Ok(current), Ok(default)) => {
                        current.modifiers == default.modifiers && current.key == default.key
                    }
                    _ => binding == defaults[0],
                }
        }
    };
    if matches_default {
        overrides.remove(spec.id);
    } else {
        overrides.insert(spec.id.to_owned(), new_binding);
    }
}

fn contexts_overlap(left: &ShortcutSpec, right: &ShortcutSpec, os: OperatingSystem) -> bool {
    let left_contexts = left.contexts_for_os(os);
    let right_contexts = right.contexts_for_os(os);
    // `AlchitryWorkspace` is the ancestor of both `Input` and `SerialTerminal`.
    if left_contexts.contains(&WORKSPACE_CONTEXT) || right_contexts.contains(&WORKSPACE_CONTEXT) {
        return true;
    }
    left_contexts
        .iter()
        .any(|context| right_contexts.contains(context))
}

pub(crate) fn find_conflicts(
    preset: KeymapPreset,
    overrides: &BTreeMap<String, Option<String>>,
    os: OperatingSystem,
) -> BTreeMap<&'static str, Vec<&'static str>> {
    let resolved: Vec<(&ShortcutSpec, Vec<(gpui_kit::Modifiers, String)>)> = SHORTCUTS
        .iter()
        .map(|spec| {
            let strokes = effective_keystrokes(spec, preset, overrides, os)
                .into_iter()
                .map(|stroke| (stroke.modifiers, stroke.key))
                .collect();
            (spec, strokes)
        })
        .collect();

    let mut conflicts: BTreeMap<&'static str, Vec<&'static str>> = BTreeMap::new();
    for (i, (left_spec, left_strokes)) in resolved.iter().enumerate() {
        for (right_spec, right_strokes) in resolved.iter().skip(i + 1) {
            if !contexts_overlap(left_spec, right_spec, os) {
                continue;
            }
            let shares_key = left_strokes
                .iter()
                .any(|stroke| right_strokes.contains(stroke));
            if shares_key {
                conflicts
                    .entry(left_spec.id)
                    .or_default()
                    .push(right_spec.label);
                conflicts
                    .entry(right_spec.id)
                    .or_default()
                    .push(left_spec.label);
            }
        }
    }
    conflicts
}

fn binding_matches_context(binding: &KeyBinding, context: &str) -> bool {
    matches!(
        binding.predicate().as_deref(),
        Some(KeyBindingContextPredicate::Identifier(name)) if name.as_ref() == context
    )
}

fn ensure_baseline_keybindings(cx: &mut App) -> Vec<KeyBinding> {
    if let Some(baseline) = cx.try_global::<BaselineKeybindings>() {
        return baseline.0.clone();
    }
    let baseline: Vec<KeyBinding> = cx.key_bindings().borrow().bindings().cloned().collect();
    cx.set_global(BaselineKeybindings(baseline.clone()));
    baseline
}

pub(crate) fn apply_keybindings(
    preset: KeymapPreset,
    overrides: &BTreeMap<String, Option<String>>,
    cx: &mut App,
) {
    let os = cx.platform_info().os;
    let baseline = ensure_baseline_keybindings(cx);

    let mut managed_baseline_targets: HashSet<(TypeId, &'static str)> = HashSet::new();
    for spec in SHORTCUTS {
        if spec.from_gpui_baseline {
            let type_id = (spec.action_type_id)();
            for context in spec.contexts_for_os(os) {
                managed_baseline_targets.insert((type_id, context));
            }
        }
    }

    let mut bindings: Vec<KeyBinding> = baseline
        .into_iter()
        .filter(|binding| {
            let type_id = binding.action().as_any().type_id();
            !managed_baseline_targets
                .iter()
                .any(|(target_id, target_context)| {
                    *target_id == type_id && binding_matches_context(binding, target_context)
                })
        })
        .collect();

    for spec in SHORTCUTS {
        let contexts = spec.contexts_for_os(os);
        for keystroke in effective_bindings(spec, preset, overrides, os) {
            for context in &contexts {
                let predicate = KeyBindingContextPredicate::parse(context).ok().map(Rc::new);
                if let Ok(binding) = KeyBinding::load(
                    &keystroke,
                    (spec.build_action)(),
                    predicate,
                    false,
                    None,
                    cx,
                ) {
                    bindings.push(binding);
                }
            }
        }
    }

    bindings.extend([
        KeyBinding::new("=", SimZoomIn, Some(SIMULATION_PANEL_CONTEXT)),
        KeyBinding::new("+", SimZoomIn, Some(SIMULATION_PANEL_CONTEXT)),
        KeyBinding::new("-", SimZoomOut, Some(SIMULATION_PANEL_CONTEXT)),
        KeyBinding::new("0", SimFitWaveform, Some(SIMULATION_PANEL_CONTEXT)),
        KeyBinding::new("left", SimPrevEdge, Some(SIMULATION_PANEL_CONTEXT)),
        KeyBinding::new("right", SimNextEdge, Some(SIMULATION_PANEL_CONTEXT)),
    ]);

    let pin_planner_predicate = KeyBindingContextPredicate::parse(PIN_PLANNER_CONTEXT)
        .ok()
        .map(Rc::new);
    let undo_keys = shortcut_by_id("editor.undo")
        .map(|undo_spec| effective_bindings(undo_spec, preset, overrides, os))
        .unwrap_or_default();
    for keystroke in &undo_keys {
        if let Ok(binding) = KeyBinding::load(
            keystroke,
            Box::new(PinPlannerUndo),
            pin_planner_predicate.clone(),
            false,
            None,
            cx,
        ) {
            bindings.push(binding);
        }
    }
    if let Some(redo_spec) = shortcut_by_id("editor.redo") {
        let mut redo_keys = effective_bindings(redo_spec, preset, overrides, os);
        let ctrl_y_taken = undo_keys.iter().any(|k| k.eq_ignore_ascii_case("ctrl-y"))
            || redo_keys.iter().any(|k| k.eq_ignore_ascii_case("ctrl-y"))
            || overrides
                .values()
                .any(|keys| keys.iter().any(|k| k.eq_ignore_ascii_case("ctrl-y")));
        if os != OperatingSystem::Mac
            && preset != KeymapPreset::Emacs
            && !overrides.contains_key("editor.redo")
            && !ctrl_y_taken
        {
            redo_keys.push("ctrl-y".to_owned());
        }
        for keystroke in redo_keys {
            if let Ok(binding) = KeyBinding::load(
                &keystroke,
                Box::new(PinPlannerRedo),
                pin_planner_predicate.clone(),
                false,
                None,
                cx,
            ) {
                bindings.push(binding);
            }
        }
    }

    cx.clear_key_bindings();
    cx.bind_keys(bindings);
    register_menus(cx);
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashSet};

    use gpui_kit::{Keystroke, OperatingSystem, TestAppContext, base::input};

    use super::{
        SHORTCUTS, apply_keybindings, canonicalize_recorded_keystroke, effective_bindings,
        find_conflicts, is_modified, registry::preset_overrides, set_shortcut_override,
        shortcut_by_id, validate_shortcut_string,
    };
    use crate::{
        services::settings::KeymapPreset,
        workspace::actions::{BuildProject, EraseFlash, FormatDocument, OpenProject},
    };

    #[test]
    fn shortcut_ids_are_unique_and_all_presets_parse_and_have_no_conflicts_on_every_platform() {
        let mut ids = HashSet::new();
        for spec in SHORTCUTS {
            assert!(ids.insert(spec.id), "duplicate shortcut id: {}", spec.id);
        }

        for &preset in KeymapPreset::ALL {
            let mut preset_ids = HashSet::new();
            for &(id, _) in preset_overrides(preset) {
                assert!(
                    ids.contains(id),
                    "preset {preset:?} references unknown shortcut id `{id}`"
                );
                assert!(
                    preset_ids.insert(id),
                    "preset {preset:?} has duplicate override for `{id}`"
                );
            }

            for os in [
                OperatingSystem::Mac,
                OperatingSystem::Windows,
                OperatingSystem::Linux,
            ] {
                for spec in SHORTCUTS {
                    for binding in spec.default_bindings(preset, os) {
                        let parsed = Keystroke::parse_with_os(binding, os).unwrap_or_else(|e| {
                            panic!(
                                "failed to parse `{binding}` for `{}` in {preset:?} on {os:?}: {e}",
                                spec.id
                            )
                        });
                        assert!(
                            canonicalize_recorded_keystroke(&parsed, os).is_ok(),
                            "preset {preset:?} shortcut `{binding}` for `{}` on {os:?} should be valid",
                            spec.id
                        );
                    }
                }
                let conflicts = find_conflicts(preset, &BTreeMap::new(), os);
                assert!(
                    conflicts.is_empty(),
                    "preset {preset:?} has conflicts on {os:?}: {conflicts:?}"
                );
            }
        }
    }

    #[test]
    fn default_preset_is_jetbrains_and_presets_significantly_differ() {
        assert_eq!(KeymapPreset::default(), KeymapPreset::JetBrains);

        for os in [
            OperatingSystem::Mac,
            OperatingSystem::Windows,
            OperatingSystem::Linux,
        ] {
            for (i, &left) in KeymapPreset::ALL.iter().enumerate() {
                for &right in KeymapPreset::ALL.iter().skip(i + 1) {
                    let differing = SHORTCUTS
                        .iter()
                        .filter(|spec| {
                            spec.default_bindings(left, os) != spec.default_bindings(right, os)
                        })
                        .count();
                    assert!(
                        differing >= 5,
                        "presets {left:?} and {right:?} should significantly differ on {os:?} (only {differing} differences)"
                    );
                }
            }
        }
    }

    #[test]
    fn canonicalize_rejects_bare_printable_and_modifier_keys_and_accepts_valid_combos() {
        let os = OperatingSystem::Linux;

        assert!(
            canonicalize_recorded_keystroke(&Keystroke::parse_with_os("a", os).unwrap(), os)
                .is_err()
        );
        assert!(
            canonicalize_recorded_keystroke(&Keystroke::parse_with_os("shift-a", os).unwrap(), os)
                .is_err()
        );
        assert!(
            canonicalize_recorded_keystroke(&Keystroke::parse_with_os("space", os).unwrap(), os)
                .is_err()
        );
        assert!(
            canonicalize_recorded_keystroke(&Keystroke::parse_with_os("control", os).unwrap(), os)
                .is_err()
        );

        assert_eq!(
            canonicalize_recorded_keystroke(
                &Keystroke::parse_with_os("ctrl-shift-B", os).unwrap(),
                os
            )
            .unwrap(),
            "ctrl-shift-b"
        );
        assert_eq!(
            canonicalize_recorded_keystroke(&Keystroke::parse_with_os("f7", os).unwrap(), os)
                .unwrap(),
            "f7"
        );
        assert_eq!(
            canonicalize_recorded_keystroke(
                &Keystroke::parse_with_os("shift-home", os).unwrap(),
                os
            )
            .unwrap(),
            "shift-home"
        );
        assert_eq!(
            canonicalize_recorded_keystroke(
                &Keystroke::parse_with_os("ctrl-space", os).unwrap(),
                os
            )
            .unwrap(),
            "ctrl-space"
        );
        assert!(validate_shortcut_string("ctrl-alt-l").is_ok());
        assert!(validate_shortcut_string("ctrl-k ctrl-c").is_err());
        assert!(validate_shortcut_string("").is_err());
    }

    #[test]
    fn overrides_normalize_back_to_preset_default_and_detect_conflicts() {
        let os = OperatingSystem::Linux;
        let preset = KeymapPreset::JetBrains;
        let open = shortcut_by_id("file.open_project").unwrap();
        let build = shortcut_by_id("build.build_project").unwrap();
        let mut overrides = BTreeMap::new();

        assert!(!is_modified(open, preset, &overrides, os));
        assert_eq!(
            effective_bindings(open, preset, &overrides, os),
            vec!["ctrl-o"]
        );

        // Assigning the same key as `Open Project` to `Build Project` creates a conflict.
        set_shortcut_override(&mut overrides, build, preset, Some("ctrl-o".to_owned()), os);
        assert!(is_modified(build, preset, &overrides, os));
        let conflicts = find_conflicts(preset, &overrides, os);
        assert!(
            conflicts
                .get("build.build_project")
                .is_some_and(|list| list.contains(&"Open Project"))
        );
        assert!(
            conflicts
                .get("file.open_project")
                .is_some_and(|list| list.contains(&"Build Project"))
        );

        // Clearing `Open Project` resolves the conflict.
        set_shortcut_override(&mut overrides, open, preset, None, os);
        assert!(is_modified(open, preset, &overrides, os));
        assert!(effective_bindings(open, preset, &overrides, os).is_empty());
        assert!(find_conflicts(preset, &overrides, os).is_empty());

        // Setting `Open Project` back to its preset default removes the override.
        set_shortcut_override(&mut overrides, open, preset, Some("ctrl-o".to_owned()), os);
        assert!(!overrides.contains_key("file.open_project"));
        assert!(!is_modified(open, preset, &overrides, os));

        // Setting `Build Project` back to VS Code's default removes the override under VS Code.
        let mut vscode_overrides = BTreeMap::new();
        set_shortcut_override(
            &mut vscode_overrides,
            build,
            KeymapPreset::VsCode,
            Some("ctrl-f9".to_owned()),
            os,
        );
        assert!(is_modified(
            build,
            KeymapPreset::VsCode,
            &vscode_overrides,
            os
        ));
        set_shortcut_override(
            &mut vscode_overrides,
            build,
            KeymapPreset::VsCode,
            Some("ctrl-shift-b".to_owned()),
            os,
        );
        assert!(!vscode_overrides.contains_key("build.build_project"));
        assert!(!is_modified(
            build,
            KeymapPreset::VsCode,
            &vscode_overrides,
            os
        ));
    }

    #[gpui_kit::test]
    fn apply_keybindings_rebinds_and_unbinds_both_workspace_and_editor_actions(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            apply_keybindings(KeymapPreset::default(), &BTreeMap::new(), cx);

            let os = cx.platform_info().os;
            let default_open = if os == OperatingSystem::Mac {
                "cmd-o"
            } else {
                "ctrl-o"
            };
            let default_undo = if os == OperatingSystem::Mac {
                "cmd-z"
            } else {
                "ctrl-z"
            };
            let default_format = if os == OperatingSystem::Mac {
                "alt-cmd-l"
            } else {
                "ctrl-alt-l"
            };
            let default_build = if os == OperatingSystem::Mac {
                "cmd-f9"
            } else {
                "ctrl-f9"
            };
            let default_replace = if os == OperatingSystem::Mac {
                "cmd-r"
            } else {
                "ctrl-r"
            };
            let default_replace_in_project = if os == OperatingSystem::Mac {
                "cmd-shift-r"
            } else {
                "ctrl-shift-r"
            };

            let keymap = cx.key_bindings();
            assert!(
                keymap
                    .borrow()
                    .bindings_for_action(&OpenProject)
                    .any(|b| b.keystrokes()[0].unparse(os) == default_open)
            );
            assert!(
                keymap
                    .borrow()
                    .bindings_for_action(&input::Undo)
                    .any(|b| b.keystrokes()[0].unparse(os) == default_undo)
            );
            assert!(
                keymap
                    .borrow()
                    .bindings_for_action(&FormatDocument)
                    .any(|b| b.keystrokes()[0].unparse(os) == default_format)
            );
            assert!(
                keymap
                    .borrow()
                    .bindings_for_action(&BuildProject)
                    .any(|b| b.keystrokes()[0].unparse(os) == default_build)
            );
            assert_eq!(
                keymap
                    .borrow()
                    .bindings_for_action(&input::Replace)
                    .map(|b| b.keystrokes()[0].unparse(os))
                    .collect::<Vec<_>>(),
                vec![default_replace]
            );
            assert_eq!(
                keymap
                    .borrow()
                    .bindings_for_action(&crate::workspace::actions::ReplaceInProject)
                    .map(|b| b.keystrokes()[0].unparse(os))
                    .collect::<Vec<_>>(),
                vec![default_replace_in_project]
            );
            assert_eq!(
                keymap
                    .borrow()
                    .bindings_for_action(&input::ToggleCodeActions)
                    .map(|b| b.keystrokes()[0].unparse(os))
                    .collect::<Vec<_>>(),
                vec!["alt-enter"]
            );
            assert_eq!(keymap.borrow().bindings_for_action(&EraseFlash).count(), 0);

            // Customize BuildProject, rebind Undo, and unbind OpenProject.
            let mut overrides = BTreeMap::new();
            overrides.insert("build.build_project".to_owned(), Some("f7".to_owned()));
            overrides.insert("editor.undo".to_owned(), Some("ctrl-u".to_owned()));
            overrides.insert("file.open_project".to_owned(), None);
            apply_keybindings(KeymapPreset::JetBrains, &overrides, cx);

            let keymap = cx.key_bindings();
            assert_eq!(keymap.borrow().bindings_for_action(&OpenProject).count(), 0);
            assert_eq!(
                keymap
                    .borrow()
                    .bindings_for_action(&BuildProject)
                    .map(|b| b.keystrokes()[0].unparse(os))
                    .collect::<Vec<_>>(),
                vec!["f7"]
            );
            assert_eq!(
                keymap
                    .borrow()
                    .bindings_for_action(&input::Undo)
                    .map(|b| b.keystrokes()[0].unparse(os))
                    .collect::<Vec<_>>(),
                vec!["ctrl-u"]
            );

            // Switching to VS Code preset replaces JetBrains bindings with VS Code bindings.
            apply_keybindings(KeymapPreset::VsCode, &BTreeMap::new(), cx);
            let vscode_build = if os == OperatingSystem::Mac {
                "cmd-shift-b"
            } else {
                "ctrl-shift-b"
            };
            let vscode_code_actions = if os == OperatingSystem::Mac {
                "cmd-."
            } else {
                "ctrl-."
            };
            let vscode_replace = if os == OperatingSystem::Mac {
                "alt-cmd-f"
            } else {
                "ctrl-h"
            };
            let vscode_replace_in_project = if os == OperatingSystem::Mac {
                "cmd-shift-h"
            } else {
                "ctrl-shift-h"
            };
            let keymap = cx.key_bindings();
            assert_eq!(
                keymap
                    .borrow()
                    .bindings_for_action(&BuildProject)
                    .map(|b| b.keystrokes()[0].unparse(os))
                    .collect::<Vec<_>>(),
                vec![vscode_build]
            );
            assert_eq!(
                keymap
                    .borrow()
                    .bindings_for_action(&input::ToggleCodeActions)
                    .map(|b| b.keystrokes()[0].unparse(os))
                    .collect::<Vec<_>>(),
                vec![vscode_code_actions]
            );
            assert_eq!(
                keymap
                    .borrow()
                    .bindings_for_action(&input::Replace)
                    .map(|b| b.keystrokes()[0].unparse(os))
                    .collect::<Vec<_>>(),
                vec![vscode_replace]
            );
            assert_eq!(
                keymap
                    .borrow()
                    .bindings_for_action(&crate::workspace::actions::ReplaceInProject)
                    .map(|b| b.keystrokes()[0].unparse(os))
                    .collect::<Vec<_>>(),
                vec![vscode_replace_in_project]
            );

            // Switching back to JetBrains defaults restores both workspace and baseline GPUI bindings.
            apply_keybindings(KeymapPreset::JetBrains, &BTreeMap::new(), cx);
            let keymap = cx.key_bindings();
            assert!(
                keymap
                    .borrow()
                    .bindings_for_action(&OpenProject)
                    .any(|b| b.keystrokes()[0].unparse(os) == default_open)
            );
            assert!(
                keymap
                    .borrow()
                    .bindings_for_action(&input::Undo)
                    .any(|b| b.keystrokes()[0].unparse(os) == default_undo)
            );
            assert!(
                keymap
                    .borrow()
                    .bindings_for_action(&BuildProject)
                    .any(|b| b.keystrokes()[0].unparse(os) == default_build)
            );
            assert_eq!(keymap.borrow().bindings_for_action(&EraseFlash).count(), 0);
        });
    }

    #[gpui_kit::test]
    fn pin_planner_undo_redo_keybindings_follow_presets_and_avoid_ctrl_y_conflicts(
        cx: &mut TestAppContext,
    ) {
        use crate::panels::pin_planner::{PinPlannerRedo, PinPlannerUndo};

        cx.update(|cx| {
            gpui_kit::init(cx);
            let os = cx.platform_info().os;
            let default_undo = if os == OperatingSystem::Mac {
                "cmd-z"
            } else {
                "ctrl-z"
            };
            let default_redo = if os == OperatingSystem::Mac {
                "cmd-shift-z"
            } else {
                "ctrl-shift-z"
            };

            apply_keybindings(KeymapPreset::JetBrains, &BTreeMap::new(), cx);
            let keymap = cx.key_bindings();
            let undo_keys: Vec<String> = keymap
                .borrow()
                .bindings_for_action(&PinPlannerUndo)
                .map(|b| b.keystrokes()[0].unparse(os))
                .collect();
            let redo_keys: Vec<String> = keymap
                .borrow()
                .bindings_for_action(&PinPlannerRedo)
                .map(|b| b.keystrokes()[0].unparse(os))
                .collect();
            assert!(undo_keys.iter().any(|k| k == default_undo));
            assert!(redo_keys.iter().any(|k| k == default_redo));
            if os != OperatingSystem::Mac {
                assert!(redo_keys.iter().any(|k| k == "ctrl-y"));
            }

            // Remapping editor.undo to ctrl-y must NOT be shadowed by a ctrl-y Redo fallback.
            let mut overrides = BTreeMap::new();
            overrides.insert("editor.undo".to_owned(), Some("ctrl-y".to_owned()));
            apply_keybindings(KeymapPreset::JetBrains, &overrides, cx);
            let keymap = cx.key_bindings();
            let undo_keys: Vec<String> = keymap
                .borrow()
                .bindings_for_action(&PinPlannerUndo)
                .map(|b| b.keystrokes()[0].unparse(os))
                .collect();
            let redo_keys: Vec<String> = keymap
                .borrow()
                .bindings_for_action(&PinPlannerRedo)
                .map(|b| b.keystrokes()[0].unparse(os))
                .collect();
            assert_eq!(undo_keys, vec!["ctrl-y".to_owned()]);
            assert!(
                !redo_keys.iter().any(|k| k == "ctrl-y"),
                "PinPlannerRedo fallback must not conflict with editor.undo override: {redo_keys:?}"
            );

            // Emacs preset does not add ctrl-y fallback for Redo.
            apply_keybindings(KeymapPreset::Emacs, &BTreeMap::new(), cx);
            let keymap = cx.key_bindings();
            let emacs_redo_keys: Vec<String> = keymap
                .borrow()
                .bindings_for_action(&PinPlannerRedo)
                .map(|b| b.keystrokes()[0].unparse(os))
                .collect();
            assert!(!emacs_redo_keys.iter().any(|k| k == "ctrl-y"));
        });
    }
}
