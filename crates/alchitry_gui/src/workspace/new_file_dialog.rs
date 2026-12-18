use alchitry_project::NewFileKind;
use gpui_kit::{
    base::{Disableable, StyledExt, TestSupportExt},
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState},
    },
    *,
};

use super::shell::WorkspaceShell;

/// Width of the dialog content, fixed so error messages wrap instead of widening the dialog.
const DIALOG_WIDTH: Pixels = px(480.);
/// Line height of the error message; the dialog reserves room for two lines up front so it is
/// sized to fit an error before one is shown.
const ERROR_LINE_HEIGHT: Rems = rems(1.25);
const ERROR_LINES: f32 = 2.;
/// Matches the width and opacity of the theme's focus ring.
const ERROR_RING_WIDTH: Pixels = px(3.);
const ERROR_RING_OPACITY: f32 = 0.5;

pub(crate) struct NewFileDialog {
    shell: WeakEntity<WorkspaceShell>,
    main_window: AnyWindowHandle,
    kind: NewFileKind,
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
                NewFileKind::Acf => "new_constraints",
                NewFileKind::PythonTest => "new_test",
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
        let result = self.main_window.update(cx, |_, main_window, cx| {
            self.shell.update(cx, |shell, cx| {
                if let Some(contents) = self.contents.as_deref() {
                    shell.create_named_project_file_with_contents(
                        self.kind,
                        &name,
                        Some(contents),
                        main_window,
                        cx,
                    )
                } else {
                    shell.create_named_project_file(self.kind, &name, main_window, cx)
                }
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (default_title, extension) = match self.kind {
            NewFileKind::Lucid => ("New Lucid source", ".luc"),
            NewFileKind::SystemVerilog => ("New SystemVerilog source", ".sv"),
            NewFileKind::Acf => ("New constraint file", ".acf"),
            NewFileKind::PythonTest => ("New Python testbench", ".py"),
        };
        let title = self.title.as_deref().unwrap_or(default_title);
        let has_error = self.error.is_some();
        let mut input = Input::new(&self.name_input).id("new-file-name-input");
        if has_error {
            input = input.focus_bordered(false).border_color(cx.theme().danger);
        }
        let mut name_field = div().relative().child(input);
        if has_error {
            name_field = name_field.child(
                div()
                    .absolute()
                    .top(-ERROR_RING_WIDTH)
                    .left(-ERROR_RING_WIDTH)
                    .right(-ERROR_RING_WIDTH)
                    .bottom(-ERROR_RING_WIDTH)
                    .border(ERROR_RING_WIDTH)
                    .border_color(cx.theme().danger.alpha(ERROR_RING_OPACITY))
                    .rounded(cx.theme().radius + ERROR_RING_WIDTH),
            );
        }
        let mut error_area = div()
            .text_sm()
            .line_height(ERROR_LINE_HEIGHT)
            .min_h(ERROR_LINE_HEIGHT * ERROR_LINES);
        if let Some(error) = &self.error {
            error_area = error_area.child(
                div()
                    .id("new-file-error")
                    .test_support()
                    .aria_label(error.clone())
                    .text_color(cx.theme().danger)
                    .child(error.clone()),
            );
        }
        let form = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(div().text_xl().font_semibold().child(title.to_owned()))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "The file will be created in its project folder with {extension}."
                    )),
            )
            .child(name_field)
            .child(error_area);
        div()
            .size_full()
            .min_w(DIALOG_WIDTH)
            .flex()
            .flex_col()
            .child(div().flex_1().min_h_0().child(form))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .px_6()
                    .py_3()
                    .border_t_1()
                    .border_color(cx.theme().border)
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
