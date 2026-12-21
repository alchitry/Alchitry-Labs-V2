use std::any::TypeId;

use gpui_kit::{Action, OperatingSystem, base::input};

use crate::{
    panels::serial_terminal::{ClearSerialTerminal, SERIAL_TERMINAL_CONTEXT},
    workspace::actions::{
        BuildProject, CancelJob, EraseFlash, FormatDocument, LaunchInteractiveSimulation,
        LoadToFlash, LoadToRam, NewAcfFile, NewLucidFile, NewPcfFile, NewProject,
        NewPythonTestbench, NewSdcFile, NewSystemVerilogFile, NewSystemVerilogTestbench,
        NewXdcFile, NextTab,
        OpenComponentLibrary, OpenProject, OpenRegisterInterface, OpenSerialTerminal, OpenSettings,
        PreviousTab,
        RunSimulation, SaveFiles, SaveProjectCopy, SplitEditorRight, ToggleBuildLogLineWrap,
        ToggleEditorLineWrap, WORKSPACE_CONTEXT,
    },
};

pub(super) const INPUT_CONTEXT: &str = "Input";
pub(super) const TEXT_CONTEXT: &str = "Text";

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
        id: "file.new_xdc",
        label: "New XDC Constraint File",
        category: ShortcutCategory::FileAndProject,
        action: NewXdcFile,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    shortcut_spec! {
        id: "file.new_pcf",
        label: "New PCF Constraint File",
        category: ShortcutCategory::FileAndProject,
        action: NewPcfFile,
        contexts: &[WORKSPACE_CONTEXT],
        defaults: PlatformDefaults::NONE,
        baseline: false,
    },
    shortcut_spec! {
        id: "file.new_sdc",
        label: "New SDC Constraint File",
        category: ShortcutCategory::FileAndProject,
        action: NewSdcFile,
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
        id: "file.new_systemverilog_testbench",
        label: "New SystemVerilog Testbench",
        category: ShortcutCategory::FileAndProject,
        action: NewSystemVerilogTestbench,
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
        id: "build.interactive_simulation",
        label: "Interactive Simulator",
        category: ShortcutCategory::BuildAndHardware,
        action: LaunchInteractiveSimulation,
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
        id: "view.open_register_interface",
        label: "Open Register Interface",
        category: ShortcutCategory::View,
        action: OpenRegisterInterface,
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
