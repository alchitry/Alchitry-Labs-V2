use crate::{jobs::LoadTarget, settings::LineWrapTarget};
use alchitry_project::NewFileKind;
use gpui_kit::base::input::ShowCompletions;
use gpui_kit::*;

use super::shell::WorkspaceShell;

const WORKSPACE_CONTEXT: &str = "AlchitryWorkspace";

actions!(
    alchitry_gui,
    [
        OpenProject,
        NewProject,
        SaveFiles,
        SaveProjectCopy,
        NewLucidFile,
        NewSystemVerilogFile,
        NewAcfFile,
        NewPythonTestbench,
        BuildProject,
        LoadToRam,
        LoadToFlash,
        EraseFlash,
        RunSimulation,
        CancelJob,
        OpenSettings,
        FormatDocument,
        SplitEditorRight,
        ToggleEditorLineWrap,
        ToggleBuildLogLineWrap
    ]
);

#[derive(
    Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize, schemars::JsonSchema, Action,
)]
#[action(namespace = alchitry_gui)]
pub struct CreateModuleTestbench {
    pub module: SharedString,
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
            .on_action(cx.listener(Self::on_new_acf_file))
            .on_action(cx.listener(Self::on_new_python_testbench))
            .on_action(cx.listener(Self::on_create_module_testbench))
            .on_action(cx.listener(Self::on_build_project))
            .on_action(cx.listener(Self::on_load_to_ram))
            .on_action(cx.listener(Self::on_load_to_flash))
            .on_action(cx.listener(Self::on_erase_flash))
            .on_action(cx.listener(Self::on_run_simulation))
            .on_action(cx.listener(Self::on_cancel_job))
            .on_action(cx.listener(Self::on_open_settings))
            .on_action(cx.listener(Self::on_format_document))
            .on_action(cx.listener(Self::on_split_editor_right))
            .on_action(cx.listener(Self::on_toggle_editor_line_wrap))
            .on_action(cx.listener(Self::on_toggle_build_log_line_wrap))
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

    fn on_new_acf_file(&mut self, _: &NewAcfFile, window: &mut Window, cx: &mut Context<Self>) {
        self.create_new_file(NewFileKind::Acf, window, cx);
    }

    fn on_new_python_testbench(
        &mut self,
        _: &NewPythonTestbench,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_new_file(NewFileKind::PythonTest, window, cx);
    }

    fn on_create_module_testbench(
        &mut self,
        action: &CreateModuleTestbench,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_module_testbench(&action.module, window, cx);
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

    fn on_cancel_job(&mut self, _: &CancelJob, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_job(cx);
    }

    fn on_open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(window, cx);
    }

    fn on_format_document(
        &mut self,
        _: &FormatDocument,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.format_active_editor(window, cx);
    }

    pub(crate) fn on_split_editor_right(
        &mut self,
        _: &SplitEditorRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.split_editor(window, cx);
    }
}

pub(crate) fn register_keybindings(cx: &mut App) {
    let open_shortcut = if cx.platform_info().is_mac() {
        KeyBinding::new("cmd-o", OpenProject, Some(WORKSPACE_CONTEXT))
    } else {
        KeyBinding::new("ctrl-o", OpenProject, Some(WORKSPACE_CONTEXT))
    };
    let new_shortcut = if cx.platform_info().is_mac() {
        KeyBinding::new("cmd-shift-n", NewProject, Some(WORKSPACE_CONTEXT))
    } else {
        KeyBinding::new("ctrl-shift-n", NewProject, Some(WORKSPACE_CONTEXT))
    };
    let save_shortcut = if cx.platform_info().is_mac() {
        KeyBinding::new("cmd-s", SaveFiles, Some(WORKSPACE_CONTEXT))
    } else {
        KeyBinding::new("ctrl-s", SaveFiles, Some(WORKSPACE_CONTEXT))
    };
    let save_copy_shortcut = if cx.platform_info().is_mac() {
        KeyBinding::new("cmd-shift-s", SaveProjectCopy, Some(WORKSPACE_CONTEXT))
    } else {
        KeyBinding::new("ctrl-shift-s", SaveProjectCopy, Some(WORKSPACE_CONTEXT))
    };
    let settings_shortcut = if cx.platform_info().is_mac() {
        KeyBinding::new("cmd-,", OpenSettings, Some(WORKSPACE_CONTEXT))
    } else {
        KeyBinding::new("ctrl-,", OpenSettings, Some(WORKSPACE_CONTEXT))
    };
    let mut bindings = vec![
        open_shortcut,
        new_shortcut,
        save_shortcut,
        save_copy_shortcut,
        settings_shortcut,
        KeyBinding::new("ctrl-space", ShowCompletions, Some("Input")),
    ];
    if cx.platform_info().is_mac() {
        bindings.push(KeyBinding::new(
            "cmd-alt-l",
            FormatDocument,
            Some(WORKSPACE_CONTEXT),
        ));
        bindings.push(KeyBinding::new("cmd-alt-l", FormatDocument, Some("Input")));
    } else {
        bindings.push(KeyBinding::new(
            "ctrl-alt-l",
            FormatDocument,
            Some(WORKSPACE_CONTEXT),
        ));
    }
    cx.bind_keys(bindings);
}

pub(super) fn register_menus(cx: &mut App) {
    cx.set_menus(vec![Menu::new("File").items([
        MenuItem::action("Open Project…", OpenProject),
        MenuItem::action("New Project…", NewProject),
        MenuItem::action("Save", SaveFiles),
        MenuItem::action("Save Project Copy…", SaveProjectCopy),
        MenuItem::action("New Lucid File…", NewLucidFile),
        MenuItem::action("New SystemVerilog File…", NewSystemVerilogFile),
        MenuItem::action("New ACF Constraint…", NewAcfFile),
        MenuItem::action("New Python Testbench…", NewPythonTestbench),
        MenuItem::action("Format Document", FormatDocument),
        MenuItem::action("Build Project", BuildProject),
        MenuItem::action("Run Simulation", RunSimulation),
        MenuItem::action("Cancel Job", CancelJob),
        MenuItem::action("Settings…", OpenSettings),
    ])]);
}
