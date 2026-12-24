use std::path::Path;

use gpui_kit::{
    base::{Disableable, StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Sizable,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        diff::{Diff, DiffChangeIndicator, DiffFile, DiffHoverHighlight, DiffMode, DiffState},
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement,
    },
    prelude::FluentBuilder,
    *,
};

use crate::{
    language::highlight_code_block_with_palette,
    services::git::{self, GitFileEntry, GitStatusKind},
    theme::SyntaxPalette,
    ui::{SmoothScrollExt, SmoothScrollHandle},
    windows::SettingsSection,
    workspace::{SharedWorkspace, WorkspaceShell},
};

pub(crate) struct GitPanel {
    focus_handle: FocusHandle,
    shared: SharedWorkspace,
    shell: WeakEntity<WorkspaceShell>,
    file_list_scroll: SmoothScrollHandle,
    commit_input: Entity<InputState>,
    new_branch_input: Entity<InputState>,
    diff_state: Entity<DiffState>,
    selected_path: Option<String>,
    viewing_staged_diff: bool,
    diff_mode: DiffMode,
    diff_empty_message: Option<String>,
    branch_menu_open: bool,
    creating_branch: bool,
    feedback: Option<String>,
    error: Option<String>,
    last_git_revision: u64,
    last_is_dark: bool,
    _commit_subscription: Subscription,
    _branch_subscription: Subscription,
}

impl EventEmitter<PanelEvent> for GitPanel {}

impl Focusable for GitPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for GitPanel {
    fn panel_name(&self) -> &'static str {
        "GitPanel"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for GitPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.shared.git.borrow().snapshot.files.len();
        div()
            .id("git-panel-tab")
            .test_support()
            .flex()
            .items_center()
            .gap_1p5()
            .child("Git")
            .when(count > 0, |this| {
                this.child(
                    div()
                        .px_1p5()
                        .rounded_full()
                        .bg(cx.theme().primary.alpha(0.2))
                        .text_xs()
                        .font_semibold()
                        .text_color(cx.theme().foreground)
                        .child(count.to_string()),
                )
            })
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl GitPanel {
    pub(crate) fn new(
        shared: SharedWorkspace,
        shell: WeakEntity<WorkspaceShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let is_dark = cx.theme().is_dark();
        let commit_input = cx.new(|cx| InputState::new(window, cx).placeholder("Commit message"));
        let new_branch_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("New branch name"));
        let diff_state = cx.new(|cx| {
            DiffState::new(Vec::new(), cx)
                .with_mode(DiffMode::Unified)
                .with_syntax_highlighter(make_diff_highlighter(is_dark))
        });

        let panel_for_commit = cx.entity().downgrade();
        let shell_for_commit = shell.clone();
        let commit_subscription = cx.subscribe_in(
            &commit_input,
            window,
            move |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let panel = panel_for_commit.clone();
                    let shell = shell_for_commit.clone();
                    window.defer(cx, move |window, cx| {
                        run_commit(panel, shell, window, cx);
                    });
                }
                InputEvent::Change if this.error.take().is_some() => {
                    cx.notify();
                }
                _ => {}
            },
        );
        let panel_for_branch = cx.entity().downgrade();
        let shell_for_branch = shell.clone();
        let branch_subscription = cx.subscribe_in(
            &new_branch_input,
            window,
            move |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let panel = panel_for_branch.clone();
                    let shell = shell_for_branch.clone();
                    window.defer(cx, move |window, cx| {
                        run_create_branch(panel, shell, window, cx);
                    });
                }
                InputEvent::Change if this.error.take().is_some() => {
                    cx.notify();
                }
                _ => {}
            },
        );

        Self {
            focus_handle: cx.focus_handle(),
            shared,
            shell,
            file_list_scroll: SmoothScrollHandle::default(),
            commit_input,
            new_branch_input,
            diff_state,
            selected_path: None,
            viewing_staged_diff: false,
            diff_mode: DiffMode::Unified,
            diff_empty_message: None,
            branch_menu_open: false,
            creating_branch: false,
            feedback: None,
            error: None,
            last_git_revision: 0,
            last_is_dark: is_dark,
            _commit_subscription: commit_subscription,
            _branch_subscription: branch_subscription,
        }
    }

    pub(crate) fn on_git_updated(&mut self, cx: &mut Context<Self>) {
        self.sync_selection_and_diff(cx);
        cx.notify();
    }

    pub(crate) fn set_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.feedback = None;
        self.error = Some(error);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn selected_path(&self) -> Option<&str> {
        self.selected_path.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn diff_file_count(&self, cx: &App) -> usize {
        self.diff_state.read(cx).files().len()
    }

    fn sync_selection_and_diff(&mut self, cx: &mut Context<Self>) {
        let (revision, repo_root, files, binary) = {
            let git = self.shared.git.borrow();
            (
                git.revision,
                git.snapshot.repo_root.clone(),
                git.snapshot.files.clone(),
                git.binary.clone(),
            )
        };
        self.last_git_revision = revision;

        let selected_entry = self
            .selected_path
            .as_deref()
            .and_then(|path| files.iter().find(|entry| entry.path == path))
            .or_else(|| files.first())
            .cloned();

        self.selected_path = selected_entry.as_ref().map(|entry| entry.path.clone());
        let Some(entry) = selected_entry else {
            self.diff_empty_message = None;
            self.diff_state.update(cx, |state, cx| {
                state.set_files(Vec::new(), cx);
            });
            return;
        };

        // Pick a valid diff side automatically when the current side has no changes.
        if self.viewing_staged_diff && !entry.is_staged() {
            self.viewing_staged_diff = false;
        } else if !self.viewing_staged_diff && !entry.is_unstaged() && entry.is_staged() {
            self.viewing_staged_diff = true;
        }

        let (Some(repo_root), Some(binary)) = (repo_root, binary) else {
            return;
        };
        self.load_diff_for_entry(&repo_root, &entry, self.viewing_staged_diff, &binary, cx);
    }

    fn load_diff_for_entry(
        &mut self,
        repo_root: &Path,
        entry: &GitFileEntry,
        staged: bool,
        binary: &alchitry_toolchain::GitBinary,
        cx: &mut Context<Self>,
    ) {
        match git::file_diff(repo_root, entry, staged, binary) {
            Ok(patch) => {
                if patch.trim().is_empty() {
                    self.diff_empty_message = Some("No text differences to display.".to_owned());
                    self.diff_state
                        .update(cx, |state, cx| state.set_files(Vec::new(), cx));
                    return;
                }
                let language = diff_language_for_path(&entry.path);
                match DiffFile::parse(&patch) {
                    Ok(mut parsed) if !parsed.is_empty() => {
                        if let Some(lang) = language {
                            parsed = parsed
                                .into_iter()
                                .map(|file| file.with_language(lang))
                                .collect();
                        }
                        self.diff_empty_message = None;
                        self.diff_state
                            .update(cx, |state, cx| state.set_files(parsed, cx));
                    }
                    Ok(_) => {
                        self.diff_empty_message =
                            Some("No text differences to display.".to_owned());
                        self.diff_state
                            .update(cx, |state, cx| state.set_files(Vec::new(), cx));
                    }
                    Err(error) => {
                        self.diff_empty_message = Some(format!("Could not parse diff: {error}"));
                        self.diff_state
                            .update(cx, |state, cx| state.set_files(Vec::new(), cx));
                    }
                }
            }
            Err(error) => {
                self.diff_empty_message = Some(error);
                self.diff_state
                    .update(cx, |state, cx| state.set_files(Vec::new(), cx));
            }
        }
    }

    fn select_file(&mut self, path: String, cx: &mut Context<Self>) {
        self.selected_path = Some(path);
        self.branch_menu_open = false;
        self.sync_selection_and_diff(cx);
        cx.notify();
    }

    fn set_viewing_staged(&mut self, staged: bool, cx: &mut Context<Self>) {
        if self.viewing_staged_diff == staged {
            return;
        }
        self.viewing_staged_diff = staged;
        self.sync_selection_and_diff(cx);
        cx.notify();
    }

    fn set_diff_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        if self.diff_mode == mode {
            return;
        }
        self.diff_mode = mode;
        self.diff_state
            .update(cx, |state, cx| state.set_mode(mode, cx));
        cx.notify();
    }

    fn render_empty_center(
        &self,
        id: &'static str,
        message: impl Into<SharedString>,
        action: Option<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        div()
            .id(id)
            .test_support()
            .flex()
            .flex_col()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .p_4()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(message.into()),
            )
            .children(action)
            .into_any_element()
    }
}

impl Render for GitPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_dark = cx.theme().is_dark();
        if self.last_is_dark != is_dark {
            self.last_is_dark = is_dark;
            self.diff_state.update(cx, |state, cx| {
                state.set_syntax_highlighter(make_diff_highlighter(is_dark), cx);
            });
        }
        let current_revision = self.shared.git.borrow().revision;
        if self.last_git_revision != current_revision {
            self.sync_selection_and_diff(cx);
        }

        let has_project = self.shared.session.borrow().is_some();
        if !has_project {
            return self.render_empty_center(
                "git-empty-no-project",
                "Open or create a project to use Git.",
                None,
                cx,
            );
        }

        let snapshot = self.shared.git.borrow().snapshot.clone();
        if !snapshot.git_available {
            let shell = self.shell.clone();
            let button = Button::new("git-open-toolchain-settings")
                .primary()
                .small()
                .label("Open Toolchain Settings…")
                .on_click(move |_, window, cx| {
                    let shell = shell.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = shell.update(cx, |shell, cx| {
                            shell.open_settings_at(SettingsSection::OpenSource, window, cx);
                        });
                    });
                })
                .into_any_element();
            return self.render_empty_center(
                "git-empty-missing-git",
                "Git is not installed. Install Git on your system or download it in Settings → Open Source Toolchain.",
                Some(button),
                cx,
            );
        }

        let panel_handle = cx.entity().downgrade();
        let shell_handle = self.shell.clone();

        if !snapshot.is_repo() {
            let panel = panel_handle.clone();
            let shell = shell_handle.clone();
            let button = Button::new("git-init-repo")
                .primary()
                .small()
                .label("Initialize Git Repository")
                .on_click(move |_, _, cx| {
                    let Some(shell) = shell.upgrade() else {
                        return;
                    };
                    let result = shell.update(cx, |shell, cx| shell.git_init_repository(cx));
                    let _ = panel.update(cx, |this, cx| {
                        match result {
                            Ok(()) => {
                                this.error = None;
                                this.feedback = Some("Initialized Git repository.".to_owned());
                            }
                            Err(error) => {
                                this.feedback = None;
                                this.error = Some(error);
                            }
                        }
                        cx.notify();
                    });
                })
                .into_any_element();
            return self.render_empty_center(
                "git-empty-no-repo",
                "This project is not a Git repository yet.",
                Some(button),
                cx,
            );
        }

        let theme = cx.theme().clone();
        let branch_label = snapshot.branch.clone().unwrap_or_else(|| "HEAD".to_owned());
        let branch_button_label = if snapshot.detached {
            format!("{branch_label} (detached) ▾")
        } else {
            format!("{branch_label} ▾")
        };

        let mut toolbar = div()
            .id("git-toolbar")
            .test_support()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2p5()
            .py_1()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.title_bar);

        let refresh_panel = panel_handle.clone();
        let refresh_shell = shell_handle.clone();
        let mut left_controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .child(
                Button::new("git-branch-picker-button")
                    .outline()
                    .small()
                    .label(branch_button_label)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.branch_menu_open = !this.branch_menu_open;
                        if this.branch_menu_open {
                            this.creating_branch = false;
                        }
                        cx.notify();
                    })),
            )
            .child(
                Button::new("git-new-branch-button")
                    .outline()
                    .small()
                    .label("+ New Branch")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.creating_branch = !this.creating_branch;
                        if this.creating_branch {
                            this.branch_menu_open = false;
                            this.new_branch_input.focus_handle(cx).focus(window, cx);
                        }
                        cx.notify();
                    })),
            )
            .child(
                Button::new("git-refresh-button")
                    .ghost()
                    .small()
                    .label("Refresh")
                    .on_click(move |_, _, cx| {
                        let _ = refresh_panel.update(cx, |this, cx| {
                            this.error = None;
                            cx.notify();
                        });
                        if let Some(shell) = refresh_shell.upgrade() {
                            shell.update(cx, |shell, cx| shell.refresh_git_status(cx));
                        }
                    }),
            );

        if self.creating_branch {
            let panel = panel_handle.clone();
            let shell = shell_handle.clone();
            left_controls = left_controls
                .child(
                    div()
                        .w(px(180.))
                        .child(Input::new(&self.new_branch_input).small()),
                )
                .child(
                    Button::new("git-new-branch-confirm")
                        .primary()
                        .small()
                        .label("Create")
                        .on_click(move |_, window, cx| {
                            run_create_branch(panel.clone(), shell.clone(), window, cx);
                        }),
                )
                .child(
                    Button::new("git-new-branch-cancel")
                        .ghost()
                        .small()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.creating_branch = false;
                            cx.notify();
                        })),
                );
        }

        let summary_text = if snapshot.files.is_empty() {
            "Clean working tree".to_owned()
        } else if snapshot.files.len() == 1 {
            "1 modified file".to_owned()
        } else {
            format!("{} modified files", snapshot.files.len())
        };
        let mut right_status = div()
            .flex()
            .items_center()
            .gap_2()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(summary_text);
        if let Some(feedback) = &self.feedback {
            right_status = right_status.child(
                div()
                    .id("git-feedback")
                    .test_support()
                    .text_color(theme.success)
                    .child(feedback.clone()),
            );
        }
        if let Some(error) = self.error.as_ref().or(snapshot.error.as_ref()) {
            right_status = right_status.child(
                div()
                    .id("git-error")
                    .test_support()
                    .text_color(theme.danger)
                    .child(error.clone()),
            );
        }

        toolbar = toolbar.child(left_controls).child(right_status);

        // Optional inline branch switcher strip when branch menu is open
        let branch_strip = self.branch_menu_open.then(|| {
            let mut list = div()
                .id("git-branch-menu")
                .test_support()
                .flex_none()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .px_2p5()
                .py_1p5()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.muted.alpha(0.35))
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground)
                        .child("Branches:"),
                );
            for (index, branch) in snapshot.branches.iter().enumerate() {
                let name = branch.name.clone();
                let is_current = branch.is_current;
                let panel = panel_handle.clone();
                let shell = shell_handle.clone();
                let mut btn =
                    Button::new(("git-branch-option", index))
                        .small()
                        .label(if is_current {
                            format!("✓ {name}")
                        } else {
                            name.clone()
                        });
                btn = if is_current {
                    btn.primary()
                } else {
                    btn.outline()
                };
                list = list.child(btn.disabled(is_current).on_click(move |_, window, cx| {
                    run_switch_branch(panel.clone(), shell.clone(), name.clone(), window, cx);
                }));
            }
            list
        });

        // Left pane: changed files + commit box
        let staged_count = snapshot.staged_count();
        let has_unstaged = snapshot.files.iter().any(GitFileEntry::is_unstaged);
        let has_staged = staged_count > 0;

        let mut changes_header = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.muted_foreground)
                    .child(format!("CHANGES ({})", snapshot.files.len())),
            );

        let mut stage_actions = div().flex().items_center().gap_1();
        if has_unstaged {
            let panel = panel_handle.clone();
            let shell = shell_handle.clone();
            stage_actions = stage_actions.child(
                Button::new("git-stage-all")
                    .ghost()
                    .xsmall()
                    .label("Stage All")
                    .on_click(move |_, _, cx| {
                        let Some(shell) = shell.upgrade() else {
                            return;
                        };
                        let res = shell.update(cx, |shell, cx| shell.git_stage_all(cx));
                        let _ = panel.update(cx, |this, cx| {
                            this.error = res.err();
                            cx.notify();
                        });
                    }),
            );
        }
        if has_staged {
            let panel = panel_handle.clone();
            let shell = shell_handle.clone();
            stage_actions = stage_actions.child(
                Button::new("git-unstage-all")
                    .ghost()
                    .xsmall()
                    .label("Unstage All")
                    .on_click(move |_, _, cx| {
                        let Some(shell) = shell.upgrade() else {
                            return;
                        };
                        let res = shell.update(cx, |shell, cx| shell.git_unstage_all(cx));
                        let _ = panel.update(cx, |this, cx| {
                            this.error = res.err();
                            cx.notify();
                        });
                    }),
            );
        }
        changes_header = changes_header.child(stage_actions);

        let mut file_rows = div()
            .id("git-file-list-scroll")
            .flex()
            .flex_col()
            .gap_0p5()
            .p_1()
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .left_0()
            .overflow_y_scroll()
            .restrict_scroll_to_axis();

        if snapshot.files.is_empty() {
            file_rows = file_rows.child(
                div()
                    .px_2()
                    .py_3()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("No modified files."),
            );
        } else {
            let repo_root = snapshot.repo_root.as_deref();
            for (index, entry) in snapshot.files.iter().enumerate() {
                let selected = self.selected_path.as_deref() == Some(entry.path.as_str());
                let path_for_select = entry.path.clone();
                let path_for_stage = entry.path.clone();
                let path_for_open = entry.path.clone();
                let entry_for_discard = entry.clone();
                let status = entry.primary_status();
                let status_color = match status {
                    GitStatusKind::Added | GitStatusKind::Untracked => theme.success,
                    GitStatusKind::Deleted | GitStatusKind::Conflicted => theme.danger,
                    GitStatusKind::Modified
                    | GitStatusKind::Renamed
                    | GitStatusKind::TypeChanged => theme.info,
                };
                let is_openable = repo_root.is_some_and(|root| {
                    let target = git::normalize_cache_path(&root.join(&entry.path));
                    self.shared
                        .documents
                        .borrow()
                        .iter()
                        .any(|doc| git::normalize_cache_path(&doc.path) == target)
                });
                let is_staged = entry.is_staged();
                let is_unstaged = entry.is_unstaged();
                let hover_bg = theme.muted.alpha(0.5);
                let stage_panel = panel_handle.clone();
                let stage_shell = shell_handle.clone();

                let row = div()
                    .id(("git-file-row-container", index))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_1p5()
                    .py_1()
                    .rounded_sm()
                    .bg(if selected {
                        theme.selection
                    } else {
                        theme.background.alpha(0.0)
                    })
                    .hover(move |this| if selected { this } else { this.bg(hover_bg) })
                    .child(
                        Checkbox::new(("git-file-stage", index))
                            .checked(is_staged)
                            .tooltip(if is_staged {
                                "Staged · Click to unstage"
                            } else {
                                "Unstaged · Click to stage"
                            })
                            .on_click(move |checked, _, cx| {
                                let Some(shell) = stage_shell.upgrade() else {
                                    return;
                                };
                                let res = if *checked {
                                    shell.update(cx, |shell, cx| {
                                        shell.git_stage_file(&path_for_stage, cx)
                                    })
                                } else {
                                    shell.update(cx, |shell, cx| {
                                        shell.git_unstage_file(&path_for_stage, cx)
                                    })
                                };
                                let _ = stage_panel.update(cx, |this, cx| {
                                    this.error = res.err();
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        div()
                            .w(px(14.))
                            .flex_none()
                            .text_xs()
                            .font_semibold()
                            .text_color(status_color)
                            .child(status.code()),
                    )
                    .child(
                        div()
                            .id(("git-file-row", index))
                            .test_support()
                            .aria_label(entry.path.clone())
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_xs()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select_file(path_for_select.clone(), cx);
                            }))
                            .child(entry.path.clone()),
                    )
                    .when(is_openable, |this| {
                        this.child(
                            Button::new(("git-file-open", index))
                                .ghost()
                                .xsmall()
                                .label("Open")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let shell = this.shell.clone();
                                    let path = path_for_open.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = shell.update(cx, |shell, cx| {
                                            shell.git_open_repo_file(&path, window, cx);
                                        });
                                    });
                                })),
                        )
                    })
                    .when(is_unstaged, |this| {
                        this.child(
                            Button::new(("git-file-discard", index))
                                .ghost()
                                .xsmall()
                                .label("Discard")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let shell = this.shell.clone();
                                    let entry = entry_for_discard.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = shell.update(cx, |shell, cx| {
                                            shell.confirm_git_discard_file(entry, window, cx);
                                        });
                                    });
                                })),
                        )
                    });
                file_rows = file_rows.child(row);
            }
        }

        let file_scroll_region = div()
            .id("git-file-list")
            .test_support()
            .flex_1()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .child(file_rows.smooth_scroll(&self.file_list_scroll))
            .vertical_scrollbar(self.file_list_scroll.scroll_handle());

        let commit_message_empty = self.commit_input.read(cx).value().trim().is_empty();
        let can_commit = !snapshot.files.is_empty() && !commit_message_empty;
        let commit_label = if staged_count > 0 {
            format!("Commit ({staged_count} staged)")
        } else if !snapshot.files.is_empty() {
            format!("Commit All ({})", snapshot.files.len())
        } else {
            "Commit".to_owned()
        };

        let commit_panel = panel_handle.clone();
        let commit_shell = shell_handle.clone();
        let commit_box = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_1p5()
            .p_2()
            .border_t_1()
            .border_color(theme.border)
            .child(
                div()
                    .id("git-commit-input-wrap")
                    .test_support()
                    .child(Input::new(&self.commit_input).small()),
            )
            .child(
                Button::new("git-commit-submit")
                    .primary()
                    .small()
                    .w_full()
                    .label(commit_label)
                    .disabled(!can_commit)
                    .on_click(move |_, window, cx| {
                        run_commit(commit_panel.clone(), commit_shell.clone(), window, cx);
                    }),
            );

        let left_pane = div()
            .w(px(320.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(theme.border)
            .child(changes_header)
            .child(file_scroll_region)
            .child(commit_box);

        // Right pane: Diff viewer
        let selected_entry = self
            .selected_path
            .as_deref()
            .and_then(|path| snapshot.files.iter().find(|entry| entry.path == path));

        let right_pane = if let Some(entry) = selected_entry {
            let has_both = entry.is_staged() && entry.is_unstaged();
            let diff_header = div()
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_2p5()
                .py_1()
                .border_b_1()
                .border_color(theme.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(
                            div()
                                .id("git-diff-selected-path")
                                .test_support()
                                .text_xs()
                                .font_semibold()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(entry.path.clone()),
                        )
                        .child(div().text_xs().text_color(theme.muted_foreground).child(
                            if self.viewing_staged_diff {
                                "Staged"
                            } else {
                                entry.primary_status().label()
                            },
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .when(has_both, |this| {
                            this.child(
                                Button::new("git-diff-unstaged")
                                    .xsmall()
                                    .when(!self.viewing_staged_diff, |btn| btn.primary())
                                    .when(self.viewing_staged_diff, |btn| btn.outline())
                                    .label("Unstaged")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_viewing_staged(false, cx);
                                    })),
                            )
                            .child(
                                Button::new("git-diff-staged")
                                    .xsmall()
                                    .when(self.viewing_staged_diff, |btn| btn.primary())
                                    .when(!self.viewing_staged_diff, |btn| btn.outline())
                                    .label("Staged")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_viewing_staged(true, cx);
                                    })),
                            )
                        })
                        .child(
                            Button::new("git-diff-mode-unified")
                                .xsmall()
                                .when(self.diff_mode == DiffMode::Unified, |btn| btn.primary())
                                .when(self.diff_mode != DiffMode::Unified, |btn| btn.outline())
                                .label("Unified")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_diff_mode(DiffMode::Unified, cx);
                                })),
                        )
                        .child(
                            Button::new("git-diff-mode-split")
                                .xsmall()
                                .when(self.diff_mode == DiffMode::Split, |btn| btn.primary())
                                .when(self.diff_mode != DiffMode::Split, |btn| btn.outline())
                                .label("Split")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_diff_mode(DiffMode::Split, cx);
                                })),
                        ),
                );

            let diff_body = if let Some(empty_msg) = &self.diff_empty_message {
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(empty_msg.clone())
                    .into_any_element()
            } else {
                div()
                    .id("git-diff-viewer")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        Diff::new(&self.diff_state)
                            .size_full()
                            .header_visible(false)
                            .line_number(true)
                            .syntax_highlight(true)
                            .change_indicator(DiffChangeIndicator::Signs)
                            .hover_highlight(DiffHoverHighlight::Line),
                    )
                    .into_any_element()
            };

            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .child(diff_header)
                .child(diff_body)
        } else {
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(if snapshot.files.is_empty() {
                    "Working tree clean — no diffs to display."
                } else {
                    "Select a modified file to inspect its diff."
                })
        };

        div()
            .id("git-panel-root")
            .test_support()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.background)
            .child(toolbar)
            .children(branch_strip)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .child(left_pane)
                    .child(right_pane),
            )
            .into_any_element()
    }
}

fn run_commit(
    panel: WeakEntity<GitPanel>,
    shell: WeakEntity<WorkspaceShell>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(panel_entity) = panel.upgrade() else {
        return;
    };
    let message = panel_entity
        .read(cx)
        .commit_input
        .read(cx)
        .value()
        .to_string();
    if message.trim().is_empty() {
        panel_entity.update(cx, |this, cx| {
            this.error = Some("Enter a commit message.".to_owned());
            cx.notify();
        });
        return;
    }
    let Some(shell) = shell.upgrade() else {
        return;
    };
    let result = shell.update(cx, |shell, cx| shell.git_commit(&message, cx));
    panel_entity.update(cx, |this, cx| {
        match result {
            Ok(summary) => {
                this.error = None;
                this.feedback = Some(summary);
                this.commit_input.update(cx, |input, cx| {
                    input.set_value(String::new(), window, cx);
                });
            }
            Err(error) => {
                this.feedback = None;
                this.error = Some(error);
            }
        }
        cx.notify();
    });
}

fn run_create_branch(
    panel: WeakEntity<GitPanel>,
    shell: WeakEntity<WorkspaceShell>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(panel_entity) = panel.upgrade() else {
        return;
    };
    let name = panel_entity
        .read(cx)
        .new_branch_input
        .read(cx)
        .value()
        .to_string();
    let Some(shell) = shell.upgrade() else {
        return;
    };
    let result = shell.update(cx, |shell, cx| shell.git_create_branch(&name, cx));
    panel_entity.update(cx, |this, cx| {
        match result {
            Ok(()) => {
                this.error = None;
                this.feedback = Some(format!("Created and switched to branch '{}'.", name.trim()));
                this.creating_branch = false;
                this.branch_menu_open = false;
                this.new_branch_input.update(cx, |input, cx| {
                    input.set_value(String::new(), window, cx);
                });
            }
            Err(error) => {
                this.feedback = None;
                this.error = Some(error);
            }
        }
        cx.notify();
    });
}

fn run_switch_branch(
    panel: WeakEntity<GitPanel>,
    shell: WeakEntity<WorkspaceShell>,
    name: String,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(panel_entity) = panel.upgrade() else {
        return;
    };
    panel_entity.update(cx, |this, cx| {
        this.branch_menu_open = false;
        cx.notify();
    });
    let Some(shell) = shell.upgrade() else {
        return;
    };
    let result = shell.update(cx, |shell, cx| shell.git_switch_branch(&name, window, cx));
    panel_entity.update(cx, |this, cx| {
        match result {
            Ok(()) => {
                this.error = None;
                this.feedback = Some(format!("Switched to branch '{name}'."));
            }
            Err(error) => {
                this.feedback = None;
                this.error = Some(error);
            }
        }
        cx.notify();
    });
}

fn make_diff_highlighter(
    is_dark: bool,
) -> impl Fn(&str, &str) -> Vec<(std::ops::Range<usize>, HighlightStyle)> + Send + Sync + 'static {
    let palette = if is_dark {
        SyntaxPalette::default()
    } else {
        SyntaxPalette::light()
    };
    move |language: &str, code: &str| highlight_code_block_with_palette(language, code, palette)
}

fn diff_language_for_path(path: &str) -> Option<&'static str> {
    let ext = Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())?
        .to_ascii_lowercase();
    match ext.as_str() {
        "luc" => Some("lucid"),
        "acf" => Some("acf"),
        "xdc" => Some("xdc"),
        "pcf" => Some("pcf"),
        "sdc" => Some("sdc"),
        "sv" | "svh" | "v" | "vh" => Some("systemverilog"),
        "py" => Some("python"),
        _ => None,
    }
}
