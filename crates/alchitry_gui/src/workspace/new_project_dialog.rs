use std::path::PathBuf;

use alchitry_library::Template;
use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
        input::{Input, InputState},
        scroll::ScrollableElement,
    },
    *,
};
use rfd::AsyncFileDialog;

use super::{SmoothScrollExt, SmoothScrollHandle, shell::WorkspaceShell};

pub(crate) struct NewProjectDialog {
    shell: WeakEntity<WorkspaceShell>,
    main_window: AnyWindowHandle,
    templates: Vec<Template>,
    selected_template: usize,
    selected_board: usize,
    destination_parent: Option<PathBuf>,
    scroll: SmoothScrollHandle,
    name_input: Entity<InputState>,
    error: Option<String>,
    browse_pending: bool,
}

impl NewProjectDialog {
    pub(crate) fn new(
        shell: WeakEntity<WorkspaceShell>,
        main_window: AnyWindowHandle,
        templates: Vec<Template>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder("Project name"));
        if let Some(template) = templates.first() {
            name_input.update(cx, |input, cx| {
                input.set_value(template.name.clone(), window, cx);
            });
        }
        Self {
            shell,
            main_window,
            templates,
            selected_template: 0,
            selected_board: 0,
            destination_parent: None,
            scroll: SmoothScrollHandle::default(),
            name_input,
            error: None,
            browse_pending: false,
        }
    }

    fn select_template(&mut self, offset: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.templates.is_empty() {
            return;
        }
        let count = self.templates.len() as isize;
        self.selected_template =
            (self.selected_template as isize + offset).rem_euclid(count) as usize;
        self.selected_board = 0;
        let default_name = self.templates[self.selected_template].name.clone();
        self.name_input.update(cx, |input, cx| {
            input.set_value(default_name, window, cx);
        });
        self.error = None;
        cx.notify();
    }

    fn cycle_board(&mut self, offset: isize, cx: &mut Context<Self>) {
        let Some(template) = self.templates.get(self.selected_template) else {
            return;
        };
        if template.compatible_boards.is_empty() {
            return;
        }
        let count = template.compatible_boards.len() as isize;
        self.selected_board = (self.selected_board as isize + offset).rem_euclid(count) as usize;
        self.error = None;
        cx.notify();
    }

    fn choose_destination(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.browse_pending {
            return;
        }
        self.browse_pending = true;
        let this = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let parent = AsyncFileDialog::new()
                .set_title("Choose project destination")
                .pick_folder()
                .await
                .map(|folder| folder.path().to_path_buf());
            let _ = this.update(cx, |dialog, cx| {
                dialog.browse_pending = false;
                if let Some(parent) = parent {
                    dialog.destination_parent = Some(parent);
                    dialog.error = None;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(template) = self.templates.get(self.selected_template).cloned() else {
            self.error = Some("Select a project template.".to_owned());
            cx.notify();
            return;
        };
        let Some(board) = template.compatible_boards.get(self.selected_board).copied() else {
            self.error = Some("Select a compatible board.".to_owned());
            cx.notify();
            return;
        };
        let Some(parent) = self.destination_parent.clone() else {
            self.error = Some("Choose a destination folder first.".to_owned());
            cx.notify();
            return;
        };
        let name = self.name_input.read(cx).value().to_string();
        if name.trim().is_empty() {
            self.error = Some("Enter a project name.".to_owned());
            cx.notify();
            return;
        }

        let result = self.main_window.update(cx, |_, main_window, cx| {
            self.shell.update(cx, |shell, cx| {
                shell.create_project_from_template(template, name, board, parent, main_window, cx)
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

impl Render for NewProjectDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let template = self.templates.get(self.selected_template);
        let template_name = template
            .map(|template| template.name.clone())
            .unwrap_or_default();
        let template_description = template
            .map(|template| template.description.clone())
            .unwrap_or_default();
        let board = template
            .and_then(|template| template.compatible_boards.get(self.selected_board))
            .map(|board| board.name().to_owned())
            .unwrap_or_else(|| "No compatible boards".to_owned());
        let destination = self
            .destination_parent
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "Choose a destination folder".to_owned());
        let mut form = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(div().text_xl().font_semibold().child("Create a project"))
            .child(div().text_sm().child("Template"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("previous-template")
                            .outline()
                            .label("‹")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.select_template(-1, window, cx)
                            })),
                    )
                    .child(div().flex_1().child(template_name))
                    .child(Button::new("next-template").outline().label("›").on_click(
                        cx.listener(|this, _, window, cx| this.select_template(1, window, cx)),
                    )),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(template_description),
            )
            .child(div().text_sm().child("Project name"))
            .child(Input::new(&self.name_input).id("new-project-name-input"))
            .child(div().text_sm().child("Compatible board"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("previous-board")
                            .outline()
                            .label("‹")
                            .on_click(cx.listener(|this, _, _, cx| this.cycle_board(-1, cx))),
                    )
                    .child(div().flex_1().child(board))
                    .child(
                        Button::new("next-board")
                            .outline()
                            .label("›")
                            .on_click(cx.listener(|this, _, _, cx| this.cycle_board(1, cx))),
                    ),
            )
            .child(div().text_sm().child("Destination"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("choose-destination")
                            .outline()
                            .label("Choose folder…")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose_destination(window, cx)
                            })),
                    )
                    .child(div().flex_1().min_w_0().text_sm().child(destination)),
            );
        if let Some(error) = &self.error {
            form = form.child(
                div()
                    .id("new-project-error")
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
            .child(
                div()
                    .id("new-project-scroll-region")
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("new-project-form-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .restrict_scroll_to_axis()
                            .child(form)
                            .smooth_scroll(&self.scroll),
                    )
                    .vertical_scrollbar(self.scroll.scroll_handle()),
            )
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
                        Button::new("cancel-create")
                            .outline()
                            .label("Cancel")
                            .on_click(|_, window, _| window.remove_window()),
                    )
                    .child(
                        Button::new("create-project")
                            .primary()
                            .label("Create")
                            .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
                    ),
            )
    }
}
