use std::path::Path;

use alchitry_project::NewFileKind;
use gpui_kit::{
    base::StyledExt,
    component::{
        ActiveTheme,
        input::{InputEvent, InputState},
    },
    *,
};

use crate::ui::{
    LabsButtonExt, MultiSliderOption, ValidatedInput, dialog_footer, multi_slider, primary_button,
    secondary_button, section_description,
};

use crate::workspace::WorkspaceShell;

/// Width of the dialog content, fixed so error messages wrap instead of widening the dialog.
const DIALOG_WIDTH: Pixels = px(480.);
/// Line height of the error message; the dialog reserves room for two lines up front so it is
/// sized to fit an error before one is shown.
const ERROR_LINE_HEIGHT: Rems = rems(1.25);
const ERROR_LINES: f32 = 2.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LucidFileTemplate {
    #[default]
    Module,
    HlsModule,
    HlsPipeline,
}

impl LucidFileTemplate {
    fn render(self, module_name: &str) -> String {
        match self {
            Self::Module => format!("module {module_name} () {{\n}}\n"),
            Self::HlsModule => format!("hls module {module_name} () {{\n}}\n"),
            Self::HlsPipeline => format!("hls pipeline {module_name} () {{\n}}\n"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SvFileTemplate {
    #[default]
    Module,
    Package,
    Interface,
    Header,
}

impl SvFileTemplate {
    fn render(self, file_name: &str) -> String {
        let path = Path::new(file_name);
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("new_module");
        let is_verilog = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("v"));
        match self {
            Self::Module if is_verilog => format!(
                "module {stem} (\n    input wire clk,\n    input wire rst\n);\n\nendmodule\n"
            ),
            Self::Module => format!(
                "module {stem} (\n    input  logic clk,\n    input  logic rst\n);\n\nendmodule\n"
            ),
            Self::Package => format!("package {stem};\n\nendpackage\n"),
            Self::Interface => format!("interface {stem};\n\nendinterface\n"),
            Self::Header => render_sv_header_template(file_name),
        }
    }

    fn effective_kind(self) -> NewFileKind {
        match self {
            Self::Header => NewFileKind::SystemVerilogHeader,
            Self::Module | Self::Package | Self::Interface => NewFileKind::SystemVerilog,
        }
    }

    fn checks_duplicate_module(self) -> bool {
        matches!(self, Self::Module)
    }

    fn default_name(self) -> &'static str {
        match self {
            Self::Module => "new_module",
            Self::Package => "new_pkg",
            Self::Interface => "new_if",
            Self::Header => "new_header",
        }
    }
}

pub(crate) fn render_sv_header_template(file_name: &str) -> String {
    let path = Path::new(file_name);
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .unwrap_or("new_header");
    let suffix = match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("vh") => "VH",
        _ => "SVH",
    };
    let guard = format!("{}_{suffix}", stem.to_ascii_uppercase());
    format!("`ifndef {guard}\n`define {guard}\n\n`endif // {guard}\n")
}

pub(crate) struct NewFileDialog {
    shell: WeakEntity<WorkspaceShell>,
    main_window: AnyWindowHandle,
    kind: NewFileKind,
    lucid_template: LucidFileTemplate,
    sv_template: SvFileTemplate,
    title: Option<String>,
    contents: Option<String>,
    name_input: Entity<InputState>,
    auto_name: String,
    error: Option<String>,
    _name_subscription: Subscription,
}

pub(crate) struct NewFileDialogDefaults {
    pub(crate) title: Option<String>,
    pub(crate) default_name: Option<String>,
    pub(crate) contents: Option<String>,
}

impl NewFileDialog {
    pub(crate) fn new(
        shell: WeakEntity<WorkspaceShell>,
        main_window: AnyWindowHandle,
        kind: NewFileKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_defaults(
            shell,
            main_window,
            kind,
            NewFileDialogDefaults {
                title: None,
                default_name: None,
                contents: None,
            },
            window,
            cx,
        )
    }

    pub(crate) fn new_with_defaults(
        shell: WeakEntity<WorkspaceShell>,
        main_window: AnyWindowHandle,
        kind: NewFileKind,
        defaults: NewFileDialogDefaults,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sv_template = if kind == NewFileKind::SystemVerilogHeader {
            SvFileTemplate::Header
        } else {
            SvFileTemplate::default()
        };
        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder("File name"));
        let default_name = defaults.default_name.unwrap_or_else(|| {
            match kind {
                NewFileKind::Lucid | NewFileKind::SystemVerilog => "new_module",
                NewFileKind::SystemVerilogHeader => "new_header",
                NewFileKind::Acf | NewFileKind::Xdc | NewFileKind::Pcf | NewFileKind::Sdc => {
                    "new_constraints"
                }
                NewFileKind::PythonTest => "new_test",
                NewFileKind::SystemVerilogTest => "new_tb",
            }
            .to_owned()
        });
        name_input.update(cx, |input, cx| {
            input.set_value(default_name.clone(), window, cx);
        });
        // Keep validation state synchronized with the current name.
        let name_subscription = cx.subscribe_in(
            &name_input,
            window,
            |_, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let dialog_entity = cx.entity().downgrade();
                    window.defer(cx, move |_, cx| {
                        let _ = dialog_entity.update(cx, |dialog, cx| dialog.validate(cx));
                    });
                }
            },
        );
        let dialog = Self {
            shell,
            main_window,
            kind,
            lucid_template: LucidFileTemplate::default(),
            sv_template,
            title: defaults.title,
            contents: defaults.contents,
            name_input,
            auto_name: default_name,
            error: None,
            _name_subscription: name_subscription,
        };
        let dialog_entity = cx.entity().downgrade();
        window.defer(cx, move |_, cx| {
            let _ = dialog_entity.update(cx, |dialog, cx| dialog.validate(cx));
        });
        dialog
    }

    fn effective_kind(&self) -> NewFileKind {
        if self.kind == NewFileKind::SystemVerilog && self.contents.is_none() {
            self.sv_template.effective_kind()
        } else {
            self.kind
        }
    }

    fn checks_duplicate_module(&self) -> bool {
        match self.effective_kind() {
            NewFileKind::Lucid => true,
            NewFileKind::SystemVerilog => {
                self.contents.is_some() || self.sv_template.checks_duplicate_module()
            }
            _ => false,
        }
    }

    fn select_sv_template(
        &mut self,
        template: SvFileTemplate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sv_template == template {
            return;
        }
        let current = self.name_input.read(cx).value().to_string();
        self.sv_template = template;
        if current == self.auto_name {
            let next_default = template.default_name().to_owned();
            self.auto_name = next_default.clone();
            self.name_input.update(cx, |input, cx| {
                input.set_value(next_default, window, cx);
            });
        }
        self.validate(cx);
        cx.notify();
    }

    fn validate(&mut self, cx: &mut Context<Self>) {
        let name = self.name_input.read(cx).value().to_string();
        let effective_kind = self.effective_kind();
        let check_duplicate = self.checks_duplicate_module();
        let validation = self.shell.read_with(cx, |shell, _| {
            shell.validate_new_file_name_with_duplicate_check(
                effective_kind,
                &name,
                check_duplicate,
            )
        });
        let error = validation.ok().and_then(Result::err);
        if self.error != error {
            self.error = error;
            cx.notify();
        }
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name_input.read(cx).value().to_string();
        let effective_kind = self.effective_kind();
        let check_duplicate = self.checks_duplicate_module();
        let lucid_template = (self.kind == NewFileKind::Lucid && self.contents.is_none())
            .then_some(self.lucid_template);
        let sv_template = (matches!(
            self.kind,
            NewFileKind::SystemVerilog | NewFileKind::SystemVerilogHeader
        ) && self.contents.is_none())
        .then_some(self.sv_template);
        let result = self.main_window.update(cx, |_, main_window, cx| {
            self.shell.update(cx, |shell, cx| {
                let template_contents = if let Some(template) = lucid_template {
                    let validated = shell
                        .validate_new_file_name_with_duplicate_check(
                            effective_kind,
                            &name,
                            check_duplicate,
                        )
                        .ok();
                    validated.map(|validated| {
                        let module_name = Path::new(&validated)
                            .file_stem()
                            .and_then(|stem| stem.to_str())
                            .unwrap_or("new_module");
                        template.render(module_name)
                    })
                } else if let Some(template) = sv_template {
                    let validated = shell
                        .validate_new_file_name_with_duplicate_check(
                            effective_kind,
                            &name,
                            check_duplicate,
                        )
                        .ok();
                    validated.map(|validated| template.render(&validated))
                } else {
                    None
                };
                let contents = self.contents.as_deref().or(template_contents.as_deref());
                shell.create_named_project_file_with_options(
                    effective_kind,
                    &name,
                    contents,
                    check_duplicate,
                    main_window,
                    cx,
                )
            })
        });
        match result {
            Ok(Ok(Ok(()))) => window.remove_window(),
            Ok(Ok(Err(error))) => self.error = Some(error),
            Ok(Err(error)) => self.error = Some(error.to_string()),
            Err(error) => self.error = Some(error.to_string()),
        }
        cx.notify();
    }
}

impl Render for NewFileDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let effective_kind = self.effective_kind();
        let (default_title, extension) = match effective_kind {
            NewFileKind::Lucid => ("New Lucid source", ".luc"),
            NewFileKind::SystemVerilog => ("New SystemVerilog source", ".sv (or .v)"),
            NewFileKind::SystemVerilogHeader => ("New SystemVerilog header", ".svh (or .vh)"),
            NewFileKind::Acf => ("New ACF constraint file", ".acf"),
            NewFileKind::Xdc => ("New XDC constraint file", ".xdc"),
            NewFileKind::Pcf => ("New PCF constraint file", ".pcf"),
            NewFileKind::Sdc => ("New SDC constraint file", ".sdc"),
            NewFileKind::PythonTest => ("New Python testbench", ".py"),
            NewFileKind::SystemVerilogTest => ("New SystemVerilog testbench", ".sv (or .v)"),
        };
        let title = self.title.as_deref().unwrap_or(default_title);
        let has_error = self.error.is_some();
        let template_selector = if self.kind == NewFileKind::Lucid && self.contents.is_none() {
            let dialog = cx.weak_entity();
            let options = vec![
                MultiSliderOption::new(
                    LucidFileTemplate::Module,
                    "Module",
                    "new-lucid-template-module",
                )
                .tooltip("Standard RTL Lucid module"),
                MultiSliderOption::new(
                    LucidFileTemplate::HlsModule,
                    "HLS Module",
                    "new-lucid-template-hls-module",
                )
                .tooltip("High-level synthesis module (hls module)"),
                MultiSliderOption::new(
                    LucidFileTemplate::HlsPipeline,
                    "HLS Pipeline",
                    "new-lucid-template-hls-pipeline",
                )
                .tooltip("Streaming high-level synthesis pipeline (hls pipeline)"),
            ];
            let slider = multi_slider(
                "new-lucid-template-selector",
                options,
                self.lucid_template,
                window,
                cx,
                move |template, _window, cx| {
                    let _ = dialog.update(cx, |this, cx| {
                        if this.lucid_template != template {
                            this.lucid_template = template;
                            cx.notify();
                        }
                    });
                },
            );
            Some(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(cx.theme().muted_foreground)
                            .child("Template"),
                    )
                    .child(div().flex().items_center().child(slider)),
            )
        } else if self.kind == NewFileKind::SystemVerilog && self.contents.is_none() {
            let dialog = cx.weak_entity();
            let options = vec![
                MultiSliderOption::new(SvFileTemplate::Module, "Module", "new-sv-template-module")
                    .tooltip("SystemVerilog module with ANSI port list"),
                MultiSliderOption::new(
                    SvFileTemplate::Package,
                    "Package",
                    "new-sv-template-package",
                )
                .tooltip("SystemVerilog package for shared types and parameters"),
                MultiSliderOption::new(
                    SvFileTemplate::Interface,
                    "Interface",
                    "new-sv-template-interface",
                )
                .tooltip("SystemVerilog interface bundle"),
                MultiSliderOption::new(SvFileTemplate::Header, "Header", "new-sv-template-header")
                    .tooltip("SystemVerilog header (.svh) with include guard"),
            ];
            let slider = multi_slider(
                "new-sv-template-selector",
                options,
                self.sv_template,
                window,
                cx,
                move |template, window, cx| {
                    let _ = dialog.update(cx, |this, cx| {
                        this.select_sv_template(template, window, cx);
                    });
                },
            );
            Some(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(cx.theme().muted_foreground)
                            .child("Template"),
                    )
                    .child(div().flex().items_center().child(slider)),
            )
        } else {
            None
        };
        let name_field = ValidatedInput::new("new-file-name-input", &self.name_input)
            .error(self.error.clone())
            .error_id("new-file-error")
            .error_gap(rems(0.75))
            .reserve_error_lines(ERROR_LINE_HEIGHT, ERROR_LINES)
            .render(cx);
        let form = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(div().text_xl().font_semibold().child(title.to_owned()))
            .child(section_description(
                format!("The file will be created in its project folder with {extension}."),
                cx,
            ))
            .children(template_selector)
            .child(name_field);
        div()
            .size_full()
            .min_w(DIALOG_WIDTH)
            .flex()
            .flex_col()
            .child(div().flex_1().min_h_0().child(form))
            .child(
                dialog_footer(cx)
                    .child(
                        secondary_button("cancel-create-file", "Cancel", cx)
                            .on_click(|_, window, _| window.remove_window()),
                    )
                    .child(
                        primary_button("create-project-file", "Create", cx)
                            .disabled_flat(has_error)
                            .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::render_sv_header_template;

    #[test]
    fn render_sv_header_template_matches_extension_guard_suffix() {
        let svh = render_sv_header_template("bus_defs.svh");
        assert!(svh.contains("`ifndef BUS_DEFS_SVH\n`define BUS_DEFS_SVH\n"));
        assert!(svh.contains("`endif // BUS_DEFS_SVH\n"));

        let vh = render_sv_header_template("legacy_defs.vh");
        assert!(vh.contains("`ifndef LEGACY_DEFS_VH\n`define LEGACY_DEFS_VH\n"));
        assert!(vh.contains("`endif // LEGACY_DEFS_VH\n"));
    }
}
