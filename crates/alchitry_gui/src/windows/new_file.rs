use std::path::Path;

use alchitry_project::NewFileKind;
use gpui_kit::{
    base::{Disableable, StyledExt},
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
        input::{InputEvent, InputState},
    },
    *,
};

use crate::ui::{
    MultiSliderOption, ValidatedInput, dialog_footer, multi_slider, section_description,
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

pub(crate) struct NewFileDialog {
    shell: WeakEntity<WorkspaceShell>,
    main_window: AnyWindowHandle,
    kind: NewFileKind,
    lucid_template: LucidFileTemplate,
    title: Option<String>,
    contents: Option<String>,
    name_input: Entity<InputState>,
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
        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder("File name"));
        let default_name = defaults.default_name.unwrap_or_else(|| {
            match kind {
                NewFileKind::Lucid | NewFileKind::SystemVerilog => "new_module",
                NewFileKind::Acf | NewFileKind::Xdc | NewFileKind::Pcf | NewFileKind::Sdc => {
                    "new_constraints"
                }
                NewFileKind::PythonTest => "new_test",
                NewFileKind::SystemVerilogTest => "new_tb",
            }
            .to_owned()
        });
        name_input.update(cx, |input, cx| {
            input.set_value(default_name, window, cx);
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
            title: defaults.title,
            contents: defaults.contents,
            name_input,
            error: None,
            _name_subscription: name_subscription,
        };
        let dialog_entity = cx.entity().downgrade();
        window.defer(cx, move |_, cx| {
            let _ = dialog_entity.update(cx, |dialog, cx| dialog.validate(cx));
        });
        dialog
    }

    fn validate(&mut self, cx: &mut Context<Self>) {
        let name = self.name_input.read(cx).value().to_string();
        let validation = self.shell.read_with(cx, |shell, _| {
            shell.validate_new_file_name(self.kind, &name)
        });
        let error = validation.ok().and_then(Result::err);
        if self.error != error {
            self.error = error;
            cx.notify();
        }
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name_input.read(cx).value().to_string();
        let lucid_template = (self.kind == NewFileKind::Lucid && self.contents.is_none())
            .then_some(self.lucid_template);
        let result = self.main_window.update(cx, |_, main_window, cx| {
            self.shell.update(cx, |shell, cx| {
                let template_contents = lucid_template.and_then(|template| {
                    let validated = shell.validate_new_file_name(self.kind, &name).ok()?;
                    let module_name = Path::new(&validated)
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .unwrap_or("new_module");
                    Some(template.render(module_name))
                });
                let contents = self.contents.as_deref().or(template_contents.as_deref());
                shell.create_named_project_file_with_contents(
                    self.kind,
                    &name,
                    contents,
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
        let (default_title, extension) = match self.kind {
            NewFileKind::Lucid => ("New Lucid source", ".luc"),
            NewFileKind::SystemVerilog => ("New SystemVerilog source", ".sv"),
            NewFileKind::Acf => ("New ACF constraint file", ".acf"),
            NewFileKind::Xdc => ("New XDC constraint file", ".xdc"),
            NewFileKind::Pcf => ("New PCF constraint file", ".pcf"),
            NewFileKind::Sdc => ("New SDC constraint file", ".sdc"),
            NewFileKind::PythonTest => ("New Python testbench", ".py"),
            NewFileKind::SystemVerilogTest => ("New SystemVerilog testbench", ".sv (or .v)"),
        };
        let title = self.title.as_deref().unwrap_or(default_title);
        let has_error = self.error.is_some();
        let template_selector =
            (self.kind == NewFileKind::Lucid && self.contents.is_none()).then(|| {
                let dialog = cx.weak_entity();
                let options = vec![
                    MultiSliderOption {
                        value: LucidFileTemplate::Module,
                        label: "Module".into(),
                        tooltip: Some("Standard RTL Lucid module".into()),
                        id: ElementId::Name("new-lucid-template-module".into()),
                    },
                    MultiSliderOption {
                        value: LucidFileTemplate::HlsModule,
                        label: "HLS Module".into(),
                        tooltip: Some("High-level synthesis module (hls module)".into()),
                        id: ElementId::Name("new-lucid-template-hls-module".into()),
                    },
                    MultiSliderOption {
                        value: LucidFileTemplate::HlsPipeline,
                        label: "HLS Pipeline".into(),
                        tooltip: Some(
                            "Streaming high-level synthesis pipeline (hls pipeline)".into(),
                        ),
                        id: ElementId::Name("new-lucid-template-hls-pipeline".into()),
                    },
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
                    .child(div().flex().items_center().child(slider))
            });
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
                        Button::new("cancel-create-file")
                            .outline()
                            .label("Cancel")
                            .on_click(|_, window, _| window.remove_window()),
                    )
                    .child(
                        Button::new("create-project-file")
                            .primary()
                            .label("Create")
                            .disabled(has_error)
                            .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
                    ),
            )
    }
}
