use crate::{services::jobs::LoadTarget, services::settings::LineWrapTarget};
use alchitry_project::{ImportFileCategory, NewFileKind};
use gpui_kit::*;

use super::shell::WorkspaceShell;

pub(super) const WORKSPACE_CONTEXT: &str = "AlchitryWorkspace";

actions!(
    alchitry_gui,
    [
        OpenProject,
        NewProject,
        SaveFiles,
        SaveProjectCopy,
        NewLucidFile,
        NewSystemVerilogFile,
        NewSystemVerilogHeaderFile,
        NewAcfFile,
        NewXdcFile,
        NewPcfFile,
        NewSdcFile,
        NewPythonTestbench,
        NewSystemVerilogTestbench,
        ImportFiles,
        ImportSourceFiles,
        ImportConstraintFiles,
        BuildProject,
        BuildHighEffort,
        LoadToRam,
        LoadToFlash,
        EraseFlash,
        RunSimulation,
        LaunchInteractiveSimulation,
        CancelJob,
        OpenSettings,
        OpenComponentLibrary,
        OpenSerialTerminal,
        OpenRegisterInterface,
        OpenHardwareDebugger,
        OpenPinPlanner,
        OpenTimingAnalyzer,
        FormatDocument,
        ShowCodeActions,
        RenameSymbol,
        FindReferences,
        ToggleLineComment,
        PreviewGeneratedSystemVerilog,
        SplitEditorRight,
        NextTab,
        PreviousTab,
        ToggleEditorLineWrap,
        ToggleBuildLogLineWrap,
        SwitchToLoader,
        QuickOpen,
        OpenCommandPalette,
        FindInProject,
        ReplaceInProject
    ]
);

#[derive(
    Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize, schemars::JsonSchema, Action,
)]
#[action(namespace = alchitry_gui)]
pub struct RenameSymbolAt {
    pub offset: usize,
}

#[derive(
    Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize, schemars::JsonSchema, Action,
)]
#[action(namespace = alchitry_gui)]
pub struct FindReferencesAt {
    pub offset: usize,
}

#[derive(
    Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize, schemars::JsonSchema, Action,
)]
#[action(namespace = alchitry_gui)]
pub struct CreateModuleTestbench {
    pub module: SharedString,
}

#[derive(
    Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize, schemars::JsonSchema, Action,
)]
#[action(namespace = alchitry_gui)]
pub struct CreateSystemVerilogTestbench {
    pub module: SharedString,
}

#[derive(
    Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize, schemars::JsonSchema, Action,
)]
#[action(namespace = alchitry_gui)]
pub struct AddDebuggerProbeSignals {
    pub paths: Vec<SharedString>,
}

#[derive(
    Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize, schemars::JsonSchema, Action,
)]
#[action(namespace = alchitry_gui)]
pub struct RemoveDebuggerProbeSignals {
    pub paths: Vec<SharedString>,
}

#[cfg(test)]
pub(crate) fn is_supported_palette_command(id: &str) -> bool {
    matches!(
        id,
        "file.open_project"
            | "file.new_project"
            | "file.save"
            | "file.save_project_copy"
            | "file.new_lucid"
            | "file.new_systemverilog"
            | "file.new_systemverilog_header"
            | "file.new_acf"
            | "file.new_xdc"
            | "file.new_pcf"
            | "file.new_sdc"
            | "file.new_python_testbench"
            | "file.new_systemverilog_testbench"
            | "file.import_files"
            | "app.open_settings"
            | "build.build_project"
            | "build.build_high_effort"
            | "build.load_ram"
            | "build.load_flash"
            | "build.erase_flash"
            | "build.run_simulation"
            | "build.interactive_simulation"
            | "build.cancel_job"
            | "view.next_tab"
            | "view.previous_tab"
            | "view.split_editor_right"
            | "view.preview_generated_systemverilog"
            | "view.toggle_editor_line_wrap"
            | "view.toggle_build_log_line_wrap"
            | "view.open_component_library"
            | "view.open_pin_planner"
            | "view.open_timing_analyzer"
            | "view.open_serial_terminal"
            | "view.open_register_interface"
            | "view.open_hardware_debugger"
            | "editor.format_document"
            | "editor.rename_symbol"
            | "editor.find_references"
            | "workspace.quick_open"
            | "workspace.find_in_project"
            | "workspace.replace_in_project"
    )
}

impl WorkspaceShell {
    pub(super) fn bind_actions(&self, element: Div, cx: &mut Context<Self>) -> Div {
        element
            .key_context(WORKSPACE_CONTEXT)
            .on_action(cx.listener(Self::on_open_project))
            .on_action(cx.listener(Self::on_new_project))
            .on_action(cx.listener(Self::on_save_files))
            .on_action(cx.listener(Self::on_save_project_copy))
            .on_action(cx.listener(Self::on_new_lucid_file))
            .on_action(cx.listener(Self::on_new_system_verilog_file))
            .on_action(cx.listener(Self::on_new_system_verilog_header_file))
            .on_action(cx.listener(Self::on_new_acf_file))
            .on_action(cx.listener(Self::on_new_xdc_file))
            .on_action(cx.listener(Self::on_new_pcf_file))
            .on_action(cx.listener(Self::on_new_sdc_file))
            .on_action(cx.listener(Self::on_new_python_testbench))
            .on_action(cx.listener(Self::on_new_system_verilog_testbench))
            .on_action(cx.listener(Self::on_import_files))
            .on_action(cx.listener(Self::on_import_source_files))
            .on_action(cx.listener(Self::on_import_constraint_files))
            .on_action(cx.listener(Self::on_create_module_testbench))
            .on_action(cx.listener(Self::on_create_system_verilog_testbench))
            .on_action(cx.listener(Self::on_add_debugger_probe_signals))
            .on_action(cx.listener(Self::on_remove_debugger_probe_signals))
            .on_action(cx.listener(Self::on_build_project))
            .on_action(cx.listener(Self::on_build_high_effort))
            .on_action(cx.listener(Self::on_load_to_ram))
            .on_action(cx.listener(Self::on_load_to_flash))
            .on_action(cx.listener(Self::on_erase_flash))
            .on_action(cx.listener(Self::on_run_simulation))
            .on_action(cx.listener(Self::on_launch_interactive_simulation))
            .on_action(cx.listener(Self::on_cancel_job))
            .on_action(cx.listener(Self::on_open_settings))
            .on_action(cx.listener(Self::on_open_component_library))
            .on_action(cx.listener(Self::on_open_serial_terminal))
            .on_action(cx.listener(Self::on_open_register_interface))
            .on_action(cx.listener(Self::on_open_hardware_debugger))
            .on_action(cx.listener(Self::on_open_pin_planner))
            .on_action(cx.listener(Self::on_open_timing_analyzer))
            .on_action(cx.listener(Self::on_format_document))
            .on_action(cx.listener(Self::on_show_code_actions))
            .on_action(cx.listener(Self::on_rename_symbol))
            .on_action(cx.listener(Self::on_preview_generated_system_verilog))
            .on_action(cx.listener(Self::on_find_references))
            .on_action(cx.listener(Self::on_split_editor_right))
            .on_action(cx.listener(Self::on_next_tab))
            .on_action(cx.listener(Self::on_previous_tab))
            .on_action(cx.listener(Self::on_toggle_editor_line_wrap))
            .on_action(cx.listener(Self::on_toggle_build_log_line_wrap))
            .on_action(cx.listener(Self::on_switch_to_loader))
            .on_action(cx.listener(Self::on_quick_open))
            .on_action(cx.listener(Self::on_open_command_palette))
            .on_action(cx.listener(Self::on_find_in_project))
            .on_action(cx.listener(Self::on_replace_in_project))
    }

    pub(crate) fn execute_command_by_id(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match id {
            "file.open_project" => self.open_project(window, cx),
            "file.new_project" => self.begin_create_project(window, cx),
            "file.save" => self.save_all(window, cx),
            "file.save_project_copy" => self.save_project_copy(window, cx),
            "file.new_lucid" => self.create_new_file(NewFileKind::Lucid, window, cx),
            "file.new_systemverilog" => {
                self.create_new_file(NewFileKind::SystemVerilog, window, cx)
            }
            "file.new_systemverilog_header" => {
                self.create_new_file(NewFileKind::SystemVerilogHeader, window, cx)
            }
            "file.new_acf" => self.create_new_file(NewFileKind::Acf, window, cx),
            "file.new_xdc" => self.create_new_file(NewFileKind::Xdc, window, cx),
            "file.new_pcf" => self.create_new_file(NewFileKind::Pcf, window, cx),
            "file.new_sdc" => self.create_new_file(NewFileKind::Sdc, window, cx),
            "file.new_python_testbench" => {
                self.create_new_file(NewFileKind::PythonTest, window, cx)
            }
            "file.new_systemverilog_testbench" => {
                self.create_new_file(NewFileKind::SystemVerilogTest, window, cx)
            }
            "file.import_files" => self.begin_import_files(None, window, cx),
            "app.open_settings" => self.open_settings(window, cx),
            "build.build_project" => self.start_build(window, cx),
            "build.build_high_effort" => self.start_high_effort_build(window, cx),
            "build.load_ram" => self.start_load(LoadTarget::Ram, window, cx),
            "build.load_flash" => self.start_load(LoadTarget::Flash, window, cx),
            "build.erase_flash" => self.start_load(LoadTarget::Erase, window, cx),
            "build.run_simulation" => self.start_simulation(window, cx),
            "build.interactive_simulation" => self.start_interactive_simulation(window, cx),
            "build.cancel_job" => self.cancel_job(cx),
            "view.next_tab" => self.switch_tab(1, window, cx),
            "view.previous_tab" => self.switch_tab(-1, window, cx),
            "view.split_editor_right" => self.split_editor(window, cx),
            "view.preview_generated_systemverilog" => {
                self.open_sv_preview(window, cx);
            }
            "view.toggle_editor_line_wrap" => {
                self.toggle_line_wrap(LineWrapTarget::Editor, window, cx)
            }
            "view.toggle_build_log_line_wrap" => {
                self.toggle_line_wrap(LineWrapTarget::BuildLog, window, cx)
            }
            "view.open_component_library" => self.open_component_library(window, cx),
            "view.open_pin_planner" => {
                self.open_pin_planner(window, cx);
            }
            "view.open_timing_analyzer" => {
                self.open_timing_panel(window, cx);
            }
            "view.open_serial_terminal" => self.open_serial_terminal(window, cx),
            "view.open_register_interface" => self.open_register_interface(window, cx),
            "view.open_hardware_debugger" => self.open_hardware_debugger(window, cx),
            "editor.format_document" => self.format_active_editor(window, cx),
            "editor.rename_symbol" => self.rename_symbol_in_active_editor(window, cx),
            "editor.find_references" => self.find_references_at_cursor(window, cx),
            "workspace.quick_open" => self.open_quick_open(window, cx),
            "workspace.find_in_project" => self.open_project_search(window, cx),
            "workspace.replace_in_project" => self.open_project_replace(window, cx),
            _ => return false,
        }
        true
    }

    fn on_quick_open(&mut self, _: &QuickOpen, window: &mut Window, cx: &mut Context<Self>) {
        self.open_quick_open(window, cx);
    }

    fn on_open_command_palette(
        &mut self,
        _: &OpenCommandPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_command_palette(window, cx);
    }

    fn on_find_in_project(
        &mut self,
        _: &FindInProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_project_search(window, cx);
    }

    fn on_replace_in_project(
        &mut self,
        _: &ReplaceInProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_project_replace(window, cx);
    }

    fn on_toggle_editor_line_wrap(
        &mut self,
        _: &ToggleEditorLineWrap,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_line_wrap(LineWrapTarget::Editor, window, cx);
    }

    fn on_toggle_build_log_line_wrap(
        &mut self,
        _: &ToggleBuildLogLineWrap,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_line_wrap(LineWrapTarget::BuildLog, window, cx);
    }

    fn on_open_project(&mut self, _: &OpenProject, window: &mut Window, cx: &mut Context<Self>) {
        self.open_project(window, cx);
    }

    fn on_new_project(&mut self, _: &NewProject, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_create_project(window, cx);
    }

    fn on_save_files(&mut self, _: &SaveFiles, window: &mut Window, cx: &mut Context<Self>) {
        self.save_all(window, cx);
    }

    fn on_save_project_copy(
        &mut self,
        _: &SaveProjectCopy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_project_copy(window, cx);
    }

    fn on_new_lucid_file(&mut self, _: &NewLucidFile, window: &mut Window, cx: &mut Context<Self>) {
        self.create_new_file(NewFileKind::Lucid, window, cx);
    }

    fn on_new_system_verilog_file(
        &mut self,
        _: &NewSystemVerilogFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_new_file(NewFileKind::SystemVerilog, window, cx);
    }

    fn on_new_system_verilog_header_file(
        &mut self,
        _: &NewSystemVerilogHeaderFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_new_file(NewFileKind::SystemVerilogHeader, window, cx);
    }

    fn on_new_acf_file(&mut self, _: &NewAcfFile, window: &mut Window, cx: &mut Context<Self>) {
        self.create_new_file(NewFileKind::Acf, window, cx);
    }

    fn on_new_xdc_file(&mut self, _: &NewXdcFile, window: &mut Window, cx: &mut Context<Self>) {
        self.create_new_file(NewFileKind::Xdc, window, cx);
    }

    fn on_new_pcf_file(&mut self, _: &NewPcfFile, window: &mut Window, cx: &mut Context<Self>) {
        self.create_new_file(NewFileKind::Pcf, window, cx);
    }

    fn on_new_sdc_file(&mut self, _: &NewSdcFile, window: &mut Window, cx: &mut Context<Self>) {
        self.create_new_file(NewFileKind::Sdc, window, cx);
    }

    fn on_new_python_testbench(
        &mut self,
        _: &NewPythonTestbench,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_new_file(NewFileKind::PythonTest, window, cx);
    }

    fn on_new_system_verilog_testbench(
        &mut self,
        _: &NewSystemVerilogTestbench,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_new_file(NewFileKind::SystemVerilogTest, window, cx);
    }

    fn on_import_files(&mut self, _: &ImportFiles, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_import_files(None, window, cx);
    }

    fn on_import_source_files(
        &mut self,
        _: &ImportSourceFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_import_files(Some(ImportFileCategory::Source), window, cx);
    }

    fn on_import_constraint_files(
        &mut self,
        _: &ImportConstraintFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_import_files(Some(ImportFileCategory::Constraint), window, cx);
    }

    fn on_create_module_testbench(
        &mut self,
        action: &CreateModuleTestbench,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_module_testbench(&action.module, window, cx);
    }

    fn on_create_system_verilog_testbench(
        &mut self,
        action: &CreateSystemVerilogTestbench,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_module_sv_testbench(&action.module, window, cx);
    }

    fn on_add_debugger_probe_signals(
        &mut self,
        action: &AddDebuggerProbeSignals,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add_debugger_probe_signals(&action.paths, cx);
    }

    fn on_remove_debugger_probe_signals(
        &mut self,
        action: &RemoveDebuggerProbeSignals,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remove_debugger_probe_signals(&action.paths, cx);
    }

    fn on_build_project(&mut self, _: &BuildProject, window: &mut Window, cx: &mut Context<Self>) {
        self.start_build(window, cx);
    }

    fn on_load_to_ram(&mut self, _: &LoadToRam, window: &mut Window, cx: &mut Context<Self>) {
        self.start_load(LoadTarget::Ram, window, cx);
    }

    fn on_load_to_flash(&mut self, _: &LoadToFlash, window: &mut Window, cx: &mut Context<Self>) {
        self.start_load(LoadTarget::Flash, window, cx);
    }

    fn on_erase_flash(&mut self, _: &EraseFlash, window: &mut Window, cx: &mut Context<Self>) {
        self.start_load(LoadTarget::Erase, window, cx);
    }

    fn on_run_simulation(
        &mut self,
        _: &RunSimulation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_simulation(window, cx);
    }

    fn on_launch_interactive_simulation(
        &mut self,
        _: &LaunchInteractiveSimulation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_interactive_simulation(window, cx);
    }

    fn on_cancel_job(&mut self, _: &CancelJob, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_job(cx);
    }

    fn on_open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(window, cx);
    }

    fn on_switch_to_loader(
        &mut self,
        _: &SwitchToLoader,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.switch_to_loader(window, cx);
    }

    fn on_open_component_library(
        &mut self,
        _: &OpenComponentLibrary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_component_library(window, cx);
    }

    fn on_open_serial_terminal(
        &mut self,
        _: &OpenSerialTerminal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_serial_terminal(window, cx);
    }

    fn on_open_register_interface(
        &mut self,
        _: &OpenRegisterInterface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_register_interface(window, cx);
    }

    fn on_open_hardware_debugger(
        &mut self,
        _: &OpenHardwareDebugger,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_hardware_debugger(window, cx);
    }

    fn on_open_pin_planner(
        &mut self,
        _: &OpenPinPlanner,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_pin_planner(window, cx);
    }

    fn on_open_timing_analyzer(
        &mut self,
        _: &OpenTimingAnalyzer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_timing_panel(window, cx);
    }

    fn on_build_high_effort(
        &mut self,
        _: &BuildHighEffort,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_high_effort_build(window, cx);
    }

    fn on_format_document(
        &mut self,
        _: &FormatDocument,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.format_active_editor(window, cx);
    }

    fn on_show_code_actions(
        &mut self,
        _: &ShowCodeActions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_code_actions_in_active_editor(window, cx);
    }

    fn on_rename_symbol(&mut self, _: &RenameSymbol, window: &mut Window, cx: &mut Context<Self>) {
        self.rename_symbol_in_active_editor(window, cx);
    }

    fn on_preview_generated_system_verilog(
        &mut self,
        _: &PreviewGeneratedSystemVerilog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_sv_preview(window, cx);
    }

    fn on_find_references(
        &mut self,
        _: &FindReferences,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.find_references_at_cursor(window, cx);
    }

    pub(crate) fn on_split_editor_right(
        &mut self,
        _: &SplitEditorRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.split_editor(window, cx);
    }

    fn on_next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_tab(1, window, cx);
    }

    fn on_previous_tab(&mut self, _: &PreviousTab, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_tab(-1, window, cx);
    }
}

#[cfg(test)]
pub(crate) fn register_keybindings(cx: &mut App) {
    super::shortcuts::apply_keybindings(
        crate::services::settings::KeymapPreset::default(),
        &std::collections::BTreeMap::new(),
        cx,
    );
}

pub(super) fn register_menus(cx: &mut App) {
    cx.set_menus(vec![Menu::new("File").items([
        MenuItem::action("Open Project…", OpenProject),
        MenuItem::action("New Project…", NewProject),
        MenuItem::action("Save", SaveFiles),
        MenuItem::action("Save Project Copy…", SaveProjectCopy),
        MenuItem::action("New Lucid File…", NewLucidFile),
        MenuItem::action("New SystemVerilog File…", NewSystemVerilogFile),
        MenuItem::action("New SystemVerilog Header…", NewSystemVerilogHeaderFile),
        MenuItem::action("New ACF Constraint…", NewAcfFile),
        MenuItem::action("New XDC Constraint…", NewXdcFile),
        MenuItem::action("New PCF Constraint…", NewPcfFile),
        MenuItem::action("New SDC Constraint…", NewSdcFile),
        MenuItem::action("New Python Testbench…", NewPythonTestbench),
        MenuItem::action("New SystemVerilog Testbench…", NewSystemVerilogTestbench),
        MenuItem::action("Import Files…", ImportFiles),
        MenuItem::action("Format Document", FormatDocument),
        MenuItem::action("Quick Open…", QuickOpen),
        MenuItem::action("Command Palette…", OpenCommandPalette),
        MenuItem::action("Find in Project…", FindInProject),
        MenuItem::action("Replace in Project…", ReplaceInProject),
        MenuItem::action(
            "Preview Generated SystemVerilog",
            PreviewGeneratedSystemVerilog,
        ),
        MenuItem::action("Build Project", BuildProject),
        MenuItem::action("Build Project (High Effort)", BuildHighEffort),
        MenuItem::action("Run Simulation", RunSimulation),
        MenuItem::action("Interactive Simulator", LaunchInteractiveSimulation),
        MenuItem::action("Pin Planner", OpenPinPlanner),
        MenuItem::action("Timing Analyzer", OpenTimingAnalyzer),
        MenuItem::action("Cancel Job", CancelJob),
        MenuItem::action("Settings…", OpenSettings),
    ])]);
}
