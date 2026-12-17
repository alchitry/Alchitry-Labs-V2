use alchitry_project::NewFileKind;
use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
        input::{Input, InputState},
    },
    *,
};

use super::shell::WorkspaceShell;

pub(crate) struct NewFileDialog {
    shell: WeakEntity<WorkspaceShell>,
    main_window: AnyWindowHandle,
    kind: NewFileKind,
    name_input: Entity<InputState>,
    error: Option<String>,
}

impl NewFileDialog {
    pub(crate) fn new(
        shell: WeakEntity<WorkspaceShell>,
        main_window: AnyWindowHandle,
        kind: NewFileKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder("File name"));
        let default_name = match kind {
            NewFileKind::Lucid | NewFileKind::SystemVerilog => "new_module",
            NewFileKind::Acf => "new_constraints",
            NewFileKind::PythonTest => "new_test",
        };
        name_input.update(cx, |input, cx| {
            input.set_value(default_name, window, cx);
        });
        Self {
            shell,
            main_window,
            kind,
            name_input,
            error: None,
        }
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name_input.read(cx).value().to_string();
        let result = self.main_window.update(cx, |_, main_window, cx| {
            self.shell.update(cx, |shell, cx| {
                shell.create_named_project_file(self.kind, &name, main_window, cx)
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
        let (title, extension) = match self.kind {
            NewFileKind::Lucid => ("New Lucid source", ".luc"),
            NewFileKind::SystemVerilog => ("New SystemVerilog source", ".sv"),
            NewFileKind::Acf => ("New constraint file", ".acf"),
            NewFileKind::PythonTest => ("New Python testbench", ".py"),
        };
        let mut form = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(div().text_xl().font_semibold().child(title))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "The file will be created in its project folder with {extension}."
                    )),
            )
            .child(Input::new(&self.name_input).id("new-file-name-input"));
        if let Some(error) = &self.error {
            form = form.child(
                div()
                    .id("new-file-error")
                    .test_support()
                    .aria_label(error.clone())
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(error.clone()),
            );
        }
        div()
            .size_full()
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
                            .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
                    ),
            )
    }
}
