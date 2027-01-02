use std::{fs, path::PathBuf};

use alchitry_boards::{BOARD_DISPLAY_ORDER, Board};
use alchitry_library::{Template, TemplateLanguage};
use gpui_kit::{
    base::{Disableable, StyledExt, TestSupportExt},
    component::{
        ActiveTheme,
        input::{InputEvent, InputState},
        scroll::ScrollableElement,
    },
    prelude::FluentBuilder,
    *,
};
use rfd::AsyncFileDialog;

use crate::ui::{
    LabsButtonExt, LabsCheckbox as Checkbox, MultiSliderOption, PathField, SmoothScrollExt,
    SmoothScrollHandle, ValidatedInput, dialog_footer, multi_slider, primary_button,
    secondary_button, selectable_card, smooth_vertical_scroll_region, toggle_button,
};

use crate::workspace::WorkspaceShell;

fn project_name_error(name: &str, workspace_text: &str) -> Option<String> {
    if name.trim().is_empty() {
        return Some("Enter a project name.".to_owned());
    }
    if alchitry_library::validate_project_name(name).is_err() {
        return Some(format!("'{name}' isn't a valid project name."));
    }
    let workspace = workspace_text.trim();
    if !workspace.is_empty() && fs::symlink_metadata(PathBuf::from(workspace).join(name)).is_ok() {
        return Some(format!(
            "A folder named '{name}' already exists in this workspace."
        ));
    }
    None
}

pub(crate) const GIT_UNAVAILABLE_TOOLTIP: &str =
    "Git is not available. Install Git on your system or download it in Settings → External Tools.";

pub(crate) struct NewProjectDialog {
    shell: WeakEntity<WorkspaceShell>,
    main_window: AnyWindowHandle,
    templates: Vec<Template>,
    selected_language: TemplateLanguage,
    selected_template: Option<usize>,
    selected_board: Board,
    git_available: bool,
    create_git_repo: bool,
    scroll: SmoothScrollHandle,
    template_scroll: SmoothScrollHandle,
    name_input: Entity<InputState>,
    workspace_input: Entity<InputState>,
    auto_name: String,
    name_error: Option<String>,
    error: Option<String>,
    browse_pending: bool,
    _name_subscription: Subscription,
    _workspace_subscription: Subscription,
}

impl NewProjectDialog {
    pub(crate) fn new(
        shell: WeakEntity<WorkspaceShell>,
        main_window: AnyWindowHandle,
        templates: Vec<Template>,
        workspace: PathBuf,
        git_available: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let selected_language = if templates
            .iter()
            .any(|template| template.language == TemplateLanguage::Lucid)
        {
            TemplateLanguage::Lucid
        } else {
            templates
                .first()
                .map(|template| template.language)
                .unwrap_or(TemplateLanguage::Lucid)
        };
        let selected_board = BOARD_DISPLAY_ORDER
            .into_iter()
            .find(|board| {
                templates.iter().any(|template| {
                    template.language == selected_language
                        && template.compatible_boards.contains(board)
                })
            })
            .or_else(|| {
                BOARD_DISPLAY_ORDER.into_iter().find(|board| {
                    templates
                        .iter()
                        .any(|template| template.compatible_boards.contains(board))
                })
            })
            .unwrap_or(BOARD_DISPLAY_ORDER[0]);
        let selected_template = templates.iter().position(|template| {
            template.language == selected_language
                && template.compatible_boards.contains(&selected_board)
        });
        let auto_name = selected_template
            .and_then(|index| templates.get(index))
            .map(|template| template.name.clone())
            .unwrap_or_default();
        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder("Project name"));
        if !auto_name.is_empty() {
            name_input.update(cx, |input, cx| {
                input.set_value(auto_name.clone(), window, cx);
            });
        }
        let workspace_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Workspace folder"));
        workspace_input.update(cx, |input, cx| {
            input.set_value(workspace.display().to_string(), window, cx);
        });
        let name_subscription = cx.subscribe_in(
            &name_input,
            window,
            |_, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let dialog_entity = cx.entity().downgrade();
                    window.defer(cx, move |_, cx| {
                        let _ = dialog_entity.update(cx, |dialog, cx| dialog.validate_name(cx));
                    });
                }
            },
        );
        let workspace_subscription = cx.subscribe_in(
            &workspace_input,
            window,
            |_, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let dialog_entity = cx.entity().downgrade();
                    window.defer(cx, move |_, cx| {
                        let _ = dialog_entity.update(cx, |dialog, cx| dialog.validate_name(cx));
                    });
                }
            },
        );
        let dialog = Self {
            shell,
            main_window,
            templates,
            selected_language,
            selected_template,
            selected_board,
            git_available,
            create_git_repo: git_available,
            scroll: SmoothScrollHandle::default(),
            template_scroll: SmoothScrollHandle::default(),
            name_input,
            workspace_input,
            auto_name,
            name_error: None,
            error: None,
            browse_pending: false,
            _name_subscription: name_subscription,
            _workspace_subscription: workspace_subscription,
        };
        let dialog_entity = cx.entity().downgrade();
        window.defer(cx, move |_, cx| {
            let _ = dialog_entity.update(cx, |dialog, cx| dialog.validate_name(cx));
        });
        dialog
    }

    fn template_matches(&self, template: &Template, board: Board) -> bool {
        template.language == self.selected_language && template.compatible_boards.contains(&board)
    }

    fn validate_name(&mut self, cx: &mut Context<Self>) {
        let name = self.name_input.read(cx).value().to_string();
        let workspace = self.workspace_input.read(cx).value().to_string();
        let error = project_name_error(&name, &workspace);
        if self.name_error != error {
            self.name_error = error;
            cx.notify();
        }
    }

    fn update_auto_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current_name = self.name_input.read(cx).value().to_string();
        if current_name != self.auto_name {
            return;
        }
        let next_name = self
            .selected_template
            .and_then(|index| self.templates.get(index))
            .map(|template| template.name.clone())
            .unwrap_or_default();
        self.name_input.update(cx, |input, cx| {
            input.set_value(next_name.clone(), window, cx);
        });
        self.auto_name = next_name;
    }

    fn select_language(
        &mut self,
        language: TemplateLanguage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_language == language {
            return;
        }
        let previous_name = self
            .selected_template
            .and_then(|index| self.templates.get(index))
            .map(|template| template.name.clone());
        self.selected_language = language;
        let board = self.selected_board;
        self.selected_template = previous_name
            .as_deref()
            .and_then(|name| {
                self.templates.iter().position(|template| {
                    template.language == language
                        && template.compatible_boards.contains(&board)
                        && template.name == name
                })
            })
            .or_else(|| {
                self.templates.iter().position(|template| {
                    template.language == language && template.compatible_boards.contains(&board)
                })
            });
        self.update_auto_name(window, cx);
        self.error = None;
        cx.notify();
    }

    fn select_template(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .templates
            .get(index)
            .is_none_or(|template| !self.template_matches(template, self.selected_board))
        {
            return;
        }
        self.selected_template = Some(index);
        self.update_auto_name(window, cx);
        self.error = None;
        cx.notify();
    }

    fn select_board(&mut self, board: Board, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_board = board;
        if self
            .selected_template
            .and_then(|index| self.templates.get(index))
            .is_none_or(|template| !self.template_matches(template, board))
        {
            self.selected_template = self
                .templates
                .iter()
                .position(|template| self.template_matches(template, board));
            self.update_auto_name(window, cx);
        }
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
            let _ = this.update_in(cx, |dialog, window, cx| {
                dialog.browse_pending = false;
                if let Some(parent) = parent {
                    dialog.workspace_input.update(cx, |input, cx| {
                        input.set_value(parent.display().to_string(), window, cx);
                    });
                    dialog.error = None;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name_input.read(cx).value().to_string();
        let workspace_text = self.workspace_input.read(cx).value().to_string();
        if let Some(error) = project_name_error(&name, &workspace_text) {
            self.name_error = Some(error);
            cx.notify();
            return;
        }
        self.name_error = None;
        let workspace = PathBuf::from(workspace_text.trim());
        if workspace.as_os_str().is_empty() {
            self.error = Some("Choose a workspace folder first.".to_owned());
            cx.notify();
            return;
        }
        if !workspace.is_dir() {
            self.error = Some("Choose an existing workspace folder.".to_owned());
            cx.notify();
            return;
        }
        let Some(template) = self
            .selected_template
            .and_then(|index| self.templates.get(index))
            .filter(|template| self.template_matches(template, self.selected_board))
            .cloned()
        else {
            self.error = Some("Select a compatible project template.".to_owned());
            cx.notify();
            return;
        };
        let board = self.selected_board;
        let create_git_repo = self.git_available && self.create_git_repo;

        let result = self.main_window.update(cx, |_, main_window, cx| {
            self.shell.update(cx, |shell, cx| {
                shell.create_project_from_template_with_git(
                    template,
                    name,
                    board,
                    workspace,
                    create_git_repo,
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

impl Render for NewProjectDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut board_rows = div().flex().flex_col().gap_2();
        for (row_index, row_boards) in BOARD_DISPLAY_ORDER.chunks(4).enumerate() {
            // Rows wrap so narrow windows stack the board buttons instead of clipping them.
            let mut row = div().flex().flex_wrap().gap_2();
            for (column_index, board) in row_boards.iter().copied().enumerate() {
                let index = row_index * 4 + column_index;
                let button = toggle_button(
                    format!("new-project-board-{index}"),
                    board.name(),
                    board == self.selected_board,
                    cx,
                );
                row =
                    row.child(button.on_click(cx.listener(move |this, _, window, cx| {
                        this.select_board(board, window, cx)
                    })));
            }
            board_rows = board_rows.child(row);
        }

        let has_both_languages = self
            .templates
            .iter()
            .any(|t| t.language == TemplateLanguage::Lucid)
            && self
                .templates
                .iter()
                .any(|t| t.language == TemplateLanguage::SystemVerilog);
        let template_header = if has_both_languages {
            let dialog = cx.weak_entity();
            let options = vec![
                MultiSliderOption::new(
                    TemplateLanguage::Lucid,
                    "Lucid",
                    "new-project-language-lucid",
                )
                .tooltip("Show Lucid starter templates"),
                MultiSliderOption::new(
                    TemplateLanguage::SystemVerilog,
                    "SystemVerilog",
                    "new-project-language-sv",
                )
                .tooltip("Show SystemVerilog starter templates"),
            ];
            let slider = multi_slider(
                "new-project-language-selector",
                options,
                self.selected_language,
                window,
                cx,
                move |language, window, cx| {
                    let _ = dialog.update(cx, |this, cx| {
                        this.select_language(language, window, cx);
                    });
                },
            );
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(div().text_sm().child("Template"))
                .child(slider)
        } else {
            div().text_sm().child("Template")
        };

        let mut template_list = div()
            .id("new-project-templates")
            .flex()
            .flex_col()
            .gap_1p5()
            .px_1p5()
            .pt_1()
            .pb_2()
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .left_0()
            .overflow_y_scroll()
            .restrict_scroll_to_axis();
        let mut template_count = 0;
        for (index, template) in self.templates.iter().enumerate() {
            if !self.template_matches(template, self.selected_board) {
                continue;
            }
            template_count += 1;
            let selected = self.selected_template == Some(index);
            let row = selectable_card(format!("new-project-template-{index}"), selected, cx)
                .test_support()
                .aria_label(template.name.clone())
                .on_click(
                    cx.listener(move |this, _, window, cx| this.select_template(index, window, cx)),
                );
            template_list = template_list.child(
                row.child(div().text_sm().font_medium().child(template.name.clone()))
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(template.description.clone()),
                    ),
            );
        }
        if template_count == 0 {
            template_list = template_list.child(
                div()
                    .p_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("No templates for this board"),
            );
        }
        let template_list = div()
            .id("new-project-template-region")
            .test_support()
            .flex_grow(1.)
            .flex_shrink(1.)
            .flex_basis(px(240.))
            .min_h(px(160.))
            .relative()
            .overflow_hidden()
            .child(template_list.smooth_scroll(&self.template_scroll))
            .vertical_scrollbar(self.template_scroll.scroll_handle());

        let has_name_error = self.name_error.is_some();
        // The error only takes up space while it is shown.
        let name_group = ValidatedInput::new("new-project-name-input", &self.name_input)
            .error(self.name_error.clone())
            .error_id("new-project-name-error")
            .render(cx);
        let workspace_field = PathField::new("new-project-workspace-input", &self.workspace_input)
            .browse_button(
                "choose-destination",
                self.browse_pending,
                cx.listener(|this, _, window, cx| this.choose_destination(window, cx)),
            )
            .render(cx);
        let git_checkbox = Checkbox::new("new-project-create-git-repo")
            .label("Create Git repository")
            .checked(self.create_git_repo)
            .disabled(!self.git_available)
            .when(!self.git_available, |checkbox| {
                checkbox.tooltip(GIT_UNAVAILABLE_TOOLTIP)
            })
            .on_click(cx.listener(|this, checked, _, cx| {
                if this.git_available {
                    this.create_git_repo = *checked;
                    cx.notify();
                }
            }));
        let form = div()
            .min_h_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(div().text_xl().font_semibold().child("Create a project"))
            .child(div().text_sm().child("Project name"))
            .child(name_group)
            .child(div().text_sm().child("Workspace"))
            .child(workspace_field)
            .child(div().text_sm().child("Board"))
            .child(board_rows)
            .child(template_header)
            .child(template_list)
            .child(git_checkbox);
        let mut footer_message = div().flex_1().min_w_0();
        if let Some(error) = &self.error {
            footer_message = footer_message.child(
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
                smooth_vertical_scroll_region(
                    "new-project-scroll-region",
                    "new-project-form-scroll",
                    &self.scroll,
                    form,
                )
                .flex_1()
                .min_h_0(),
            )
            .child(
                dialog_footer(cx)
                    .child(footer_message)
                    .child(
                        secondary_button("cancel-create", "Cancel", cx)
                            .on_click(|_, window, _| window.remove_window()),
                    )
                    .child(
                        primary_button("create-project", "Create", cx)
                            .disabled_flat(has_name_error)
                            .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use alchitry_boards::Board;
    use alchitry_library::{Template, TemplateLanguage};
    use gpui_kit::{TestAppContext, WeakEntity};

    use super::{NewProjectDialog, project_name_error};

    fn temp_workspace() -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "alchitry-new-project-test-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn project_name_error_validates_whitespace_chars_collisions_and_empty_workspace() {
        let workspace = temp_workspace();
        let workspace_str = workspace.to_string_lossy();
        fs::create_dir(workspace.join("Existing")).unwrap();

        assert_eq!(
            project_name_error("   ", &workspace_str).as_deref(),
            Some("Enter a project name.")
        );
        assert!(
            project_name_error("bad/name", &workspace_str)
                .unwrap()
                .contains("isn't a valid project name")
        );
        assert!(
            project_name_error("Existing", &workspace_str)
                .unwrap()
                .contains("already exists")
        );
        // Empty workspace skips filesystem collision checks for valid names.
        assert_eq!(project_name_error("Existing", "   "), None);
        assert_eq!(project_name_error("FreshProject", &workspace_str), None);

        let _ = fs::remove_dir_all(workspace);
    }

    #[gpui_kit::test]
    fn update_auto_name_updates_default_and_preserves_custom_name(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let templates = vec![
            Template {
                id: "t1".to_owned(),
                name: "Base Project".to_owned(),
                description: String::new(),
                language: TemplateLanguage::Lucid,
                compatible_boards: vec![Board::AuV2T35],
                priority: 0,
                requires_mig: false,
            },
            Template {
                id: "t2".to_owned(),
                name: "LED Blinker".to_owned(),
                description: String::new(),
                language: TemplateLanguage::Lucid,
                compatible_boards: vec![Board::AuV2T35],
                priority: 1,
                requires_mig: false,
            },
            Template {
                id: "sv1".to_owned(),
                name: "SV Base".to_owned(),
                description: String::new(),
                language: TemplateLanguage::SystemVerilog,
                compatible_boards: vec![Board::AuV2T35],
                priority: 0,
                requires_mig: false,
            },
        ];
        let window = cx.add_window(|window, cx| {
            NewProjectDialog::new(
                WeakEntity::new_invalid(),
                window.window_handle(),
                templates,
                PathBuf::from("/tmp"),
                true,
                window,
                cx,
            )
        });

        window
            .update(cx, |dialog, window, cx| {
                assert_eq!(dialog.name_input.read(cx).value().as_ref(), "Base Project");
                // Selecting a new template updates the untouched auto-name.
                dialog.select_template(1, window, cx);
                assert_eq!(dialog.name_input.read(cx).value().as_ref(), "LED Blinker");
                assert_eq!(dialog.auto_name, "LED Blinker");

                // Switching to SystemVerilog selects the SV template and updates auto-name.
                dialog.select_language(TemplateLanguage::SystemVerilog, window, cx);
                assert_eq!(dialog.selected_language, TemplateLanguage::SystemVerilog);
                assert_eq!(dialog.selected_template, Some(2));
                assert_eq!(dialog.name_input.read(cx).value().as_ref(), "SV Base");

                // Typing a custom name prevents subsequent language/template changes from overwriting it.
                dialog.name_input.update(cx, |input, cx| {
                    input.set_value("My Custom Synth", window, cx);
                });
                dialog.select_language(TemplateLanguage::Lucid, window, cx);
                dialog.select_template(0, window, cx);
                assert_eq!(
                    dialog.name_input.read(cx).value().as_ref(),
                    "My Custom Synth"
                );
            })
            .unwrap();
    }
}
