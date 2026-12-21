use std::{
    any::TypeId,
    collections::{BTreeMap, HashSet},
    rc::Rc,
};

use gpui_kit::{
    Action, App, Global, KeyBinding, KeyBindingContextPredicate, Keystroke, OperatingSystem,
    base::input,
};

use super::{
    actions::{
        BuildProject, CancelJob, EraseFlash, FormatDocument, LoadToFlash, LoadToRam, NewAcfFile,
        NewLucidFile, NewProject, NewPythonTestbench, NewSystemVerilogFile, NextTab,
        OpenComponentLibrary, OpenProject, OpenSerialTerminal, OpenSettings, PreviousTab,
        RunSimulation, SaveFiles, SaveProjectCopy, SplitEditorRight, ToggleBuildLogLineWrap,
        ToggleEditorLineWrap, WORKSPACE_CONTEXT, register_menus,
    },
    serial_terminal::{ClearSerialTerminal, SERIAL_TERMINAL_CONTEXT},
};

const INPUT_CONTEXT: &str = "Input";
const TEXT_CONTEXT: &str = "Text";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ShortcutCategory {
    FileAndProject,
    BuildAndHardware,
    View,
    CodeAndSearch,
    Editing,
    Navigation,
}

impl ShortcutCategory {
    pub(crate) const ALL: &'static [Self] = &[
        Self::FileAndProject,
        Self::BuildAndHardware,
        Self::View,
        Self::CodeAndSearch,
        Self::Editing,
        Self::Navigation,
    ];

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::FileAndProject => "File & Project",
            Self::BuildAndHardware => "Build & Hardware",
            Self::View => "View",
            Self::CodeAndSearch => "Code & Search",
            Self::Editing => "Editing",
            Self::Navigation => "Navigation & Selection",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PlatformDefaults {
    pub mac: &'static [&'static str],
    pub windows: &'static [&'static str],
    pub linux: &'static [&'static str],
}

impl PlatformDefaults {
    const NONE: Self = Self {
        mac: &[],
        windows: &[],
        linux: &[],
    };

    const fn same(bindings: &'static [&'static str]) -> Self {
        Self {
            mac: bindings,
            windows: bindings,
            linux: bindings,
        }
    }

    const fn mac_and_other(mac: &'static [&'static str], other: &'static [&'static str]) -> Self {
        Self {
            mac,
            windows: other,
            linux: other,
        }
    }

    pub(crate) fn for_os(self, os: OperatingSystem) -> &'static [&'static str] {
        match os {
            OperatingSystem::Mac | OperatingSystem::Ios => self.mac,
            OperatingSystem::Windows => self.windows,
            OperatingSystem::Linux
            | OperatingSystem::FreeBsd
            | OperatingSystem::Android
            | OperatingSystem::Unknown => self.linux,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ShortcutSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub category: ShortcutCategory,
    pub contexts: &'static [&'static str],
    pub mac_extra_contexts: &'static [&'static str],
    pub defaults: PlatformDefaults,
    /// True when `gpui_kit::init` registers default bindings for this action in
    /// `contexts` that we preserve unless the user overrides or clears them.
    pub from_gpui_baseline: bool,
    pub action_type_id: fn() -> TypeId,
    pub build_action: fn() -> Box<dyn Action>,
}

impl ShortcutSpec {
    pub(crate) fn contexts_for_os(&self, os: OperatingSystem) -> Vec<&'static str> {
        let mut contexts = self.contexts.to_vec();
        if matches!(os, OperatingSystem::Mac | OperatingSystem::Ios) {
            for ctx in self.mac_extra_contexts {
                if !contexts.contains(ctx) {
                    contexts.push(ctx);
                }
            }
        }
        contexts
    }

    pub(crate) fn default_bindings(&self, os: OperatingSystem) -> &'static [&'static str] {
        self.defaults.for_os(os)
    }
}

macro_rules! shortcut_spec {
    (
        id: $id:literal,
        label: $label:literal,
        category: $category:expr,
        action: $action:path,
        contexts: $contexts:expr,
        defaults: $defaults:expr,
        baseline: $baseline:expr $(,)?
    ) => {
        ShortcutSpec {
            id: $id,
            label: $label,
            category: $category,
            contexts: $contexts,
            mac_extra_contexts: &[],
            defaults: $defaults,
            from_gpui_baseline: $baseline,
            action_type_id: || TypeId::of::<$action>(),
            build_action: || Box::new($action),
        }
    };
    (
        id: $id:literal,
        label: $label:literal,
        category: $category:expr,
        action: $action:path,
        contexts: $contexts:expr,
        mac_extra_contexts: $mac_extra_contexts:expr,
        defaults: $defaults:expr,
        baseline: $baseline:expr $(,)?
    ) => {
        ShortcutSpec {
            id: $id,
            label: $label,
            category: $category,
            contexts: $contexts,
            mac_extra_contexts: $mac_extra_contexts,
            defaults: $defaults,
            from_gpui_baseline: $baseline,
            action_type_id: || TypeId::of::<$action>(),
            build_action: || Box::new($action),
        }
    };
}

pub(crate) const SHORTCUTS: &[ShortcutSpec] = &[
    // File & Project
    shortcut_spec! {
        id: "file.open_project",
        label: "Open Project",
        category: ShortcutCategory::FileAndProject,
        action: OpenProject,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-o"], &["ctrl-o"]),
        baseline: false,
    },
    shortcut_spec! {
        id: "file.new_project",
        label: "New Project",
        category: ShortcutCategory::FileAndProject,
        action: NewProject,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-shift-n"], &["ctrl-shift-n"]),
        baseline: false,
    },
    shortcut_spec! {
        id: "file.save",
        label: "Save All Files",
        category: ShortcutCategory::FileAndProject,
        action: SaveFiles,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-s"], &["ctrl-s"]),
        baseline: false,
    },
    shortcut_spec! {
        id: "file.save_project_copy",
        label: "Save Project As",
        category: ShortcutCategory::FileAndProject,
        action: SaveProjectCopy,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-shift-s"], &["ctrl-shift-s"]),
        baseline: false,
    },
    shortcut_spec! {
        id: "file.new_lucid",
        label: "New Lucid File",
        category: ShortcutCategory::FileAndProject,
        action: NewLucidFile,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    shortcut_spec! {
        id: "file.new_systemverilog",
        label: "New SystemVerilog File",
        category: ShortcutCategory::FileAndProject,
        action: NewSystemVerilogFile,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    shortcut_spec! {
        id: "file.new_acf",
        label: "New ACF Constraint File",
        category: ShortcutCategory::FileAndProject,
        action: NewAcfFile,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    shortcut_spec! {
        id: "file.new_python_testbench",
        label: "New Python Testbench",
        category: ShortcutCategory::FileAndProject,
        action: NewPythonTestbench,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    shortcut_spec! {
        id: "app.open_settings",
        label: "Open Settings",
        category: ShortcutCategory::FileAndProject,
        action: OpenSettings,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-,"], &["ctrl-,"]),
        baseline: false,
    },
    // Build & Hardware
    shortcut_spec! {
        id: "build.build_project",
        label: "Build Project",
        category: ShortcutCategory::BuildAndHardware,
        action: BuildProject,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    shortcut_spec! {
        id: "build.load_ram",
        label: "Load to RAM",
        category: ShortcutCategory::BuildAndHardware,
        action: LoadToRam,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    shortcut_spec! {
        id: "build.load_flash",
        label: "Load to Flash",
        category: ShortcutCategory::BuildAndHardware,
        action: LoadToFlash,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    shortcut_spec! {
        id: "build.erase_flash",
        label: "Erase Flash",
        category: ShortcutCategory::BuildAndHardware,
        action: EraseFlash,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    shortcut_spec! {
        id: "build.run_simulation",
        label: "Run Simulation",
        category: ShortcutCategory::BuildAndHardware,
        action: RunSimulation,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    shortcut_spec! {
        id: "build.cancel_job",
        label: "Cancel Job",
        category: ShortcutCategory::BuildAndHardware,
        action: CancelJob,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    // View
    shortcut_spec! {
        id: "view.next_tab",
        label: "Next Tab",
        category: ShortcutCategory::View,
        action: NextTab,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::same(&["ctrl-tab"]),
        baseline: false,
    },
    shortcut_spec! {
        id: "view.previous_tab",
        label: "Previous Tab",
        category: ShortcutCategory::View,
        action: PreviousTab,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::same(&["ctrl-shift-tab"]),
        baseline: false,
    },
    shortcut_spec! {
        id: "view.split_editor_right",
        label: "Split Editor Right",
        category: ShortcutCategory::View,
        action: SplitEditorRight,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    shortcut_spec! {
        id: "view.toggle_editor_line_wrap",
        label: "Toggle Editor Line Wrap",
        category: ShortcutCategory::View,
        action: ToggleEditorLineWrap,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    shortcut_spec! {
        id: "view.toggle_build_log_line_wrap",
        label: "Toggle Build Log Line Wrap",
        category: ShortcutCategory::View,
        action: ToggleBuildLogLineWrap,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    shortcut_spec! {
        id: "view.open_component_library",
        label: "Open Component Library",
        category: ShortcutCategory::View,
        action: OpenComponentLibrary,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    shortcut_spec! {
        id: "view.open_serial_terminal",
        label: "Open Serial Terminal",
        category: ShortcutCategory::View,
        action: OpenSerialTerminal,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    shortcut_spec! {
        id: "view.clear_serial_terminal",
        label: "Clear Serial Terminal",
        category: ShortcutCategory::View,
        action: ClearSerialTerminal,
        contexts: &[SERIAL_TERMINAL_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    // Code & Search
    shortcut_spec! {
        id: "editor.format_document",
        label: "Format Document",
        category: ShortcutCategory::CodeAndSearch,
        action: FormatDocument,
        contexts: &[WORKSPACE_CONTEXT],
        mac_extra_contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-alt-l"], &["ctrl-alt-l"]),
        baseline: false,
    },
    shortcut_spec! {
        id: "editor.show_completions",
        label: "Show Completions",
        category: ShortcutCategory::CodeAndSearch,
        action: input::ShowCompletions,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::same(&["ctrl-space"]),
        baseline: false,
    },
    shortcut_spec! {
        id: "editor.toggle_code_actions",
        label: "Toggle Code Actions",
        category: ShortcutCategory::CodeAndSearch,
        action: input::ToggleCodeActions,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-."], &["ctrl-."]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.show_hover",
        label: "Show Hover",
        category: ShortcutCategory::CodeAndSearch,
        action: input::ShowHover,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    shortcut_spec! {
        id: "editor.go_to_definition",
        label: "Go to Definition",
        category: ShortcutCategory::CodeAndSearch,
        action: input::GoToDefinition,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    shortcut_spec! {
        id: "editor.search",
        label: "Find",
        category: ShortcutCategory::CodeAndSearch,
        action: input::Search,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-f"], &["ctrl-f"]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.replace",
        label: "Find and Replace",
        category: ShortcutCategory::CodeAndSearch,
        action: input::Replace,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-shift-f"], &["ctrl-h"]),
        baseline: true,
    },
    // Editing
    shortcut_spec! {
        id: "editor.undo",
        label: "Undo",
        category: ShortcutCategory::Editing,
        action: input::Undo,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-z"], &["ctrl-z"]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.redo",
        label: "Redo",
        category: ShortcutCategory::Editing,
        action: input::Redo,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-shift-z"], &["ctrl-y"]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.cut",
        label: "Cut",
        category: ShortcutCategory::Editing,
        action: input::Cut,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-x"], &["ctrl-x"]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.copy",
        label: "Copy",
        category: ShortcutCategory::Editing,
        action: input::Copy,
        contexts: &[INPUT_CONTEXT, TEXT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-c"], &["ctrl-c"]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.paste",
        label: "Paste",
        category: ShortcutCategory::Editing,
        action: input::Paste,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-v"], &["ctrl-v"]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.select_all",
        label: "Select All",
        category: ShortcutCategory::Editing,
        action: input::SelectAll,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-a"], &["ctrl-a"]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.indent",
        label: "Indent Lines",
        category: ShortcutCategory::Editing,
        action: input::Indent,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-]"], &["ctrl-]"]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.outdent",
        label: "Outdent Lines",
        category: ShortcutCategory::Editing,
        action: input::Outdent,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-["], &["ctrl-["]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.add_cursor_above",
        label: "Add Cursor Above",
        category: ShortcutCategory::Editing,
        action: input::AddCursorAbove,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults {
            mac: &["cmd-alt-up"],
            windows: &["ctrl-alt-up"],
            linux: &["shift-alt-up"],
        },
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.add_cursor_below",
        label: "Add Cursor Below",
        category: ShortcutCategory::Editing,
        action: input::AddCursorBelow,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults {
            mac: &["cmd-alt-down"],
            windows: &["ctrl-alt-down"],
            linux: &["shift-alt-down"],
        },
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.delete_previous_word",
        label: "Delete Previous Word",
        category: ShortcutCategory::Editing,
        action: input::DeleteToPreviousWordStart,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["alt-backspace"], &["ctrl-backspace"]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.delete_next_word",
        label: "Delete Next Word",
        category: ShortcutCategory::Editing,
        action: input::DeleteToNextWordEnd,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["alt-delete"], &["ctrl-delete"]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.delete_to_line_start",
        label: "Delete to Start of Line",
        category: ShortcutCategory::Editing,
        action: input::DeleteToBeginningOfLine,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-backspace"], &[]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.delete_to_line_end",
        label: "Delete to End of Line",
        category: ShortcutCategory::Editing,
        action: input::DeleteToEndOfLine,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-delete", "ctrl-k"], &[]),
        baseline: true,
    },
    // Navigation & Selection
    shortcut_spec! {
        id: "editor.move_previous_word",
        label: "Move to Previous Word",
        category: ShortcutCategory::Navigation,
        action: input::MoveToPreviousWord,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["alt-left"], &["ctrl-left"]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.move_next_word",
        label: "Move to Next Word",
        category: ShortcutCategory::Navigation,
        action: input::MoveToNextWord,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["alt-right"], &["ctrl-right"]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.move_line_start",
        label: "Move to Start of Line",
        category: ShortcutCategory::Navigation,
        action: input::MoveHome,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["home", "cmd-left", "ctrl-a"], &["home"]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.move_line_end",
        label: "Move to End of Line",
        category: ShortcutCategory::Navigation,
        action: input::MoveEnd,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["end", "cmd-right", "ctrl-e"], &["end"]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.move_doc_start",
        label: "Move to Start of Document",
        category: ShortcutCategory::Navigation,
        action: input::MoveToStart,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-up"], &["ctrl-home"]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.move_doc_end",
        label: "Move to End of Document",
        category: ShortcutCategory::Navigation,
        action: input::MoveToEnd,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-down"], &["ctrl-end"]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.select_previous_word",
        label: "Select to Previous Word",
        category: ShortcutCategory::Navigation,
        action: input::SelectToPreviousWordStart,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults {
            mac: &["alt-shift-left"],
            windows: &["ctrl-shift-left"],
            linux: &["ctrl-shift-left", "alt-shift-left"],
        },
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.select_next_word",
        label: "Select to Next Word",
        category: ShortcutCategory::Navigation,
        action: input::SelectToNextWordEnd,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults {
            mac: &["alt-shift-right"],
            windows: &["ctrl-shift-right"],
            linux: &["ctrl-shift-right", "alt-shift-right"],
        },
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.select_line_start",
        label: "Select to Start of Line",
        category: ShortcutCategory::Navigation,
        action: input::SelectToStartOfLine,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(
            &["shift-home", "shift-cmd-left", "ctrl-shift-a"],
            &["shift-home"],
        ),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.select_line_end",
        label: "Select to End of Line",
        category: ShortcutCategory::Navigation,
        action: input::SelectToEndOfLine,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(
            &["shift-end", "shift-cmd-right", "ctrl-shift-e"],
            &["shift-end"],
        ),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.select_doc_start",
        label: "Select to Start of Document",
        category: ShortcutCategory::Navigation,
        action: input::SelectToStart,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-shift-up"], &["ctrl-shift-home"]),
        baseline: true,
    },
    shortcut_spec! {
        id: "editor.select_doc_end",
        label: "Select to End of Document",
        category: ShortcutCategory::Navigation,
        action: input::SelectToEnd,
        contexts: &[INPUT_CONTEXT],
        defaults: PlatformDefaults::mac_and_other(&["cmd-shift-down"], &["ctrl-shift-end"]),
        baseline: true,
    },
];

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
    overrides: &BTreeMap<String, Option<String>>,
    os: OperatingSystem,
) -> Vec<String> {
    match overrides.get(spec.id) {
        Some(Some(binding)) => vec![binding.clone()],
        Some(None) => Vec::new(),
        None => spec
            .default_bindings(os)
            .iter()
            .map(|binding| (*binding).to_owned())
            .collect(),
    }
}

pub(crate) fn effective_keystrokes(
    spec: &ShortcutSpec,
    overrides: &BTreeMap<String, Option<String>>,
    os: OperatingSystem,
) -> Vec<Keystroke> {
    effective_bindings(spec, overrides, os)
        .into_iter()
        .filter_map(|binding| Keystroke::parse_with_os(&binding, os).ok())
        .collect()
}

pub(crate) fn is_modified(
    spec: &ShortcutSpec,
    overrides: &BTreeMap<String, Option<String>>,
    os: OperatingSystem,
) -> bool {
    let Some(override_value) = overrides.get(spec.id) else {
        return false;
    };
    let defaults = spec.default_bindings(os);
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
    new_binding: Option<String>,
    os: OperatingSystem,
) {
    let defaults = spec.default_bindings(os);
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
    overrides: &BTreeMap<String, Option<String>>,
    os: OperatingSystem,
) -> BTreeMap<&'static str, Vec<&'static str>> {
    let resolved: Vec<(&ShortcutSpec, Vec<(gpui_kit::Modifiers, String)>)> = SHORTCUTS
        .iter()
        .map(|spec| {
            let strokes = effective_keystrokes(spec, overrides, os)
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

pub(crate) fn apply_keybindings(overrides: &BTreeMap<String, Option<String>>, cx: &mut App) {
    let os = cx.platform_info().os;
    let baseline = ensure_baseline_keybindings(cx);

    let mut overridden_baseline_targets: HashSet<(TypeId, &'static str)> = HashSet::new();
    for spec in SHORTCUTS {
        if spec.from_gpui_baseline && overrides.contains_key(spec.id) {
            let type_id = (spec.action_type_id)();
            for context in spec.contexts_for_os(os) {
                overridden_baseline_targets.insert((type_id, context));
            }
        }
    }

    let mut bindings: Vec<KeyBinding> = baseline
        .into_iter()
        .filter(|binding| {
            let type_id = binding.action().as_any().type_id();
            !overridden_baseline_targets
                .iter()
                .any(|(target_id, target_context)| {
                    *target_id == type_id && binding_matches_context(binding, target_context)
                })
        })
        .collect();

    for spec in SHORTCUTS {
        if spec.from_gpui_baseline && !overrides.contains_key(spec.id) {
            // Unmodified baseline shortcuts stay exactly as registered by `gpui_kit::init`.
            continue;
        }
        let contexts = spec.contexts_for_os(os);
        for keystroke in effective_bindings(spec, overrides, os) {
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
        find_conflicts, is_modified, set_shortcut_override, shortcut_by_id,
        validate_shortcut_string,
    };
    use crate::workspace::actions::{BuildProject, FormatDocument, OpenProject};

    #[test]
    fn shortcut_ids_are_unique_and_defaults_parse_on_every_platform() {
        let mut ids = HashSet::new();
        for spec in SHORTCUTS {
            assert!(ids.insert(spec.id), "duplicate shortcut id: {}", spec.id);
            for os in [
                OperatingSystem::Mac,
                OperatingSystem::Windows,
                OperatingSystem::Linux,
            ] {
                for binding in spec.default_bindings(os) {
                    let parsed = Keystroke::parse_with_os(binding, os).unwrap_or_else(|e| {
                        panic!("failed to parse {binding} for {}: {e}", spec.id)
                    });
                    assert!(
                        canonicalize_recorded_keystroke(&parsed, os).is_ok(),
                        "default shortcut `{binding}` for `{}` on {os:?} should be valid",
                        spec.id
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
    fn overrides_normalize_back_to_default_and_detect_conflicts() {
        let os = OperatingSystem::Linux;
        let open = shortcut_by_id("file.open_project").unwrap();
        let build = shortcut_by_id("build.build_project").unwrap();
        let mut overrides = BTreeMap::new();

        assert!(!is_modified(open, &overrides, os));
        assert_eq!(effective_bindings(open, &overrides, os), vec!["ctrl-o"]);

        // Assigning the same key as `Open Project` to `Build Project` creates a conflict.
        set_shortcut_override(&mut overrides, build, Some("ctrl-o".to_owned()), os);
        assert!(is_modified(build, &overrides, os));
        let conflicts = find_conflicts(&overrides, os);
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
        set_shortcut_override(&mut overrides, open, None, os);
        assert!(is_modified(open, &overrides, os));
        assert!(effective_bindings(open, &overrides, os).is_empty());
        assert!(find_conflicts(&overrides, os).is_empty());

        // Setting `Open Project` back to its platform default removes the override.
        set_shortcut_override(&mut overrides, open, Some("ctrl-o".to_owned()), os);
        assert!(!overrides.contains_key("file.open_project"));
        assert!(!is_modified(open, &overrides, os));
    }

    #[gpui_kit::test]
    fn apply_keybindings_rebinds_and_unbinds_both_workspace_and_editor_actions(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            apply_keybindings(&BTreeMap::new(), cx);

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
                "cmd-alt-l"
            } else {
                "ctrl-alt-l"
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

            // Customize BuildProject, rebind Undo, and unbind OpenProject.
            let mut overrides = BTreeMap::new();
            overrides.insert("build.build_project".to_owned(), Some("f7".to_owned()));
            overrides.insert("editor.undo".to_owned(), Some("ctrl-u".to_owned()));
            overrides.insert("file.open_project".to_owned(), None);
            apply_keybindings(&overrides, cx);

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

            // Resetting back to defaults restores both workspace and baseline GPUI bindings.
            apply_keybindings(&BTreeMap::new(), cx);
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
            assert_eq!(
                keymap.borrow().bindings_for_action(&BuildProject).count(),
                0
            );
        });
    }
}
