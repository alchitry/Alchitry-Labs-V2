use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use alchitry_project::NewFileKind;
use gpui_kit::{
    base::{Disableable, StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
        kbd::Kbd,
        scroll::ScrollableElement,
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::{
    services::settings::{KeymapPreset, RecentProject},
    theme::LabsTheme,
    ui::{
        SmoothScrollExt, SmoothScrollHandle, card,
        svg_image::{SvgSource, svg_image},
    },
    workspace::{
        SharedWorkspace, WorkspaceShell,
        shortcuts::{effective_keystrokes, shortcut_by_id},
    },
};

static WELCOME_LOGO_SVG: LazyLock<SvgSource> = LazyLock::new(|| {
    SvgSource::from(include_bytes!("../../assets/icons/alchitry_icon.svg").as_slice())
});

const QUICK_REFERENCE_SHORTCUTS: &[(&str, &str)] = &[
    ("file.new_project", "New Project"),
    ("file.open_project", "Open Project"),
    ("build.build_project", "Build"),
    ("build.run_simulation", "Run Simulation"),
    ("app.open_settings", "Settings"),
];

pub(crate) struct EmptyEditorPanel {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) shared: SharedWorkspace,
    pub(crate) shell: WeakEntity<WorkspaceShell>,
    scroll: SmoothScrollHandle,
    missing_notice: Option<PathBuf>,
}

impl EmptyEditorPanel {
    pub(crate) fn new(
        focus_handle: FocusHandle,
        shared: SharedWorkspace,
        shell: WeakEntity<WorkspaceShell>,
    ) -> Self {
        Self {
            focus_handle,
            shared,
            shell,
            scroll: SmoothScrollHandle::default(),
            missing_notice: None,
        }
    }
}

impl EventEmitter<PanelEvent> for EmptyEditorPanel {}

impl Focusable for EmptyEditorPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for EmptyEditorPanel {
    fn panel_name(&self) -> &'static str {
        "EmptyEditorPanel"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for EmptyEditorPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Welcome"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

struct ActiveProjectSummary {
    name: String,
    path: PathBuf,
    board: Option<String>,
    has_top_file: bool,
}

impl Render for EmptyEditorPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_project =
            self.shared
                .session
                .borrow()
                .as_ref()
                .map(|session| ActiveProjectSummary {
                    name: session.info.name.clone(),
                    path: session.info.path.clone(),
                    board: session.info.board.map(|board| board.name().to_owned()),
                    has_top_file: session.info.top_file.is_some() || !session.info.files.is_empty(),
                });

        let (recent_projects, keymap, shortcut_overrides): (
            Vec<RecentProject>,
            KeymapPreset,
            BTreeMap<String, Option<String>>,
        ) = self
            .shell
            .upgrade()
            .map(|shell| {
                let settings = shell.read(cx).settings_store.settings();
                (
                    settings.recent_projects.clone(),
                    settings.keymap,
                    settings.shortcuts.clone(),
                )
            })
            .unwrap_or_default();

        if let Some(missing_path) = &self.missing_notice
            && !recent_projects
                .iter()
                .any(|entry| &entry.path == missing_path)
        {
            self.missing_notice = None;
        }

        let theme = cx.theme();
        let is_light_theme = !theme.is_dark();
        let dark_title_bar: Hsla = rgb(LabsTheme::dark().title_bar).into();
        let os = cx.platform_info().os;
        let has_project = active_project.is_some();

        let header =
            self.render_header(active_project.as_ref(), is_light_theme, dark_title_bar, cx);
        let actions = self.render_actions(active_project.as_ref(), has_project);
        let recent_card = self.render_recent_projects(
            &recent_projects,
            active_project
                .as_ref()
                .map(|project| project.path.as_path()),
            cx,
        );
        let shortcuts_footer = self.render_shortcuts_footer(keymap, &shortcut_overrides, os, cx);

        div()
            .id("welcome-panel")
            .test_support()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .relative()
            .child(
                div()
                    .id("welcome-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .w_full()
                            .min_h_full()
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .px_6()
                            .py_8()
                            .child(
                                div()
                                    .w_full()
                                    .max_w(px(640.))
                                    .flex()
                                    .flex_col()
                                    .gap_5()
                                    .child(header)
                                    .child(actions)
                                    .child(recent_card)
                                    .child(shortcuts_footer),
                            ),
                    )
                    .smooth_scroll(&self.scroll),
            )
            .vertical_scrollbar(self.scroll.scroll_handle())
    }
}

impl EmptyEditorPanel {
    fn render_header(
        &self,
        active_project: Option<&ActiveProjectSummary>,
        is_light_theme: bool,
        dark_title_bar: Hsla,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let logo = div()
            .id("welcome-logo")
            .test_support()
            .size(px(56.))
            .flex_shrink_0()
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .when(is_light_theme, |el| el.bg(dark_title_bar))
            .when(!is_light_theme, |el| {
                el.bg(theme.title_bar).border_1().border_color(theme.border)
            })
            .child(svg_image(WELCOME_LOGO_SVG.clone()).size(px(44.)));

        let subtitle = match active_project {
            Some(project) => format!(
                "{} is open — pick a file in the project tree or choose a quick action below.",
                project.name
            ),
            None => "FPGA development environment for Lucid, SystemVerilog, and Alchitry boards."
                .to_owned(),
        };

        div().flex().items_center().gap_4().child(logo).child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xl()
                                .font_semibold()
                                .text_color(theme.foreground)
                                .child("Alchitry Labs"),
                        )
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded_full()
                                .bg(theme.muted)
                                .border_1()
                                .border_color(theme.border)
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(welcome_version_badge()),
                        )
                        .when_some(
                            active_project.and_then(|project| project.board.as_ref()),
                            |row, board| {
                                row.child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_full()
                                        .bg(theme.primary.alpha(0.18))
                                        .border_1()
                                        .border_color(theme.primary.alpha(0.45))
                                        .text_xs()
                                        .text_color(theme.foreground)
                                        .child(board.clone()),
                                )
                            },
                        ),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(subtitle),
                ),
        )
    }

    fn render_actions(
        &self,
        active_project: Option<&ActiveProjectSummary>,
        has_project: bool,
    ) -> impl IntoElement {
        let shell_for_new = self.shell.clone();
        let shell_for_open = self.shell.clone();
        let shell_for_top = self.shell.clone();
        let shell_for_lucid = self.shell.clone();
        let shell_for_library = self.shell.clone();

        let new_project_btn = {
            let btn = Button::new("welcome-new-project")
                .icon(Icon::default().path("alchitry/icons/add.svg"))
                .label("New Project…")
                .on_click(move |_, window, cx| {
                    let shell = shell_for_new.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = shell.update(cx, |shell, cx| {
                            shell.begin_create_project(window, cx);
                        });
                    });
                });
            if has_project {
                btn.outline()
            } else {
                btn.primary()
            }
        };

        let open_project_btn = Button::new("welcome-open-project")
            .outline()
            .icon(Icon::default().path("alchitry/icons/open.svg"))
            .label("Open Project…")
            .on_click(move |_, window, cx| {
                let shell = shell_for_open.clone();
                window.defer(cx, move |window, cx| {
                    let _ = shell.update(cx, |shell, cx| {
                        shell.open_project(window, cx);
                    });
                });
            });

        div()
            .flex()
            .flex_col()
            .gap_2p5()
            .when_some(active_project, |col, project| {
                col.child(
                    div()
                        .id("welcome-project-actions")
                        .test_support()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            Button::new("welcome-open-top-module")
                                .primary()
                                .label("Open Top Module")
                                .disabled(!project.has_top_file)
                                .on_click(move |_, window, cx| {
                                    let shell = shell_for_top.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = shell.update(cx, |shell, cx| {
                                            shell.open_top_module(window, cx);
                                        });
                                    });
                                }),
                        )
                        .child(
                            Button::new("welcome-new-lucid-file")
                                .outline()
                                .icon(Icon::default().path("alchitry/icons/add.svg"))
                                .label("New Lucid File…")
                                .on_click(move |_, window, cx| {
                                    let shell = shell_for_lucid.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = shell.update(cx, |shell, cx| {
                                            shell.create_new_file(NewFileKind::Lucid, window, cx);
                                        });
                                    });
                                }),
                        )
                        .child(
                            Button::new("welcome-component-library")
                                .outline()
                                .icon(Icon::default().path("alchitry/icons/component.svg"))
                                .label("Component Library")
                                .on_click(move |_, window, cx| {
                                    let shell = shell_for_library.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = shell.update(cx, |shell, cx| {
                                            shell.open_component_library(window, cx);
                                        });
                                    });
                                }),
                        ),
                )
            })
            .child(
                div()
                    .id("welcome-primary-actions")
                    .test_support()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(new_project_btn)
                    .child(open_project_btn),
            )
    }

    fn render_recent_projects(
        &self,
        recent_projects: &[RecentProject],
        active_project_path: Option<&Path>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let shell_for_clear = self.shell.clone();

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_semibold()
                    .text_color(theme.foreground)
                    .child("Recent Projects"),
            )
            .when(!recent_projects.is_empty(), |row| {
                row.child(
                    Button::new("welcome-clear-recent-projects")
                        .ghost()
                        .small()
                        .label("Clear")
                        .on_click(move |_, window, cx| {
                            let shell = shell_for_clear.clone();
                            window.defer(cx, move |_, cx| {
                                let _ = shell.update(cx, |shell, cx| {
                                    shell.clear_recent_projects(cx);
                                });
                            });
                        }),
                )
            });

        let missing_banner = self.missing_notice.as_ref().map(|missing_path| {
            let remove_path = missing_path.clone();
            let shell_for_remove = self.shell.clone();
            div()
                .id("welcome-missing-project-notice")
                .test_support()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .px_3()
                .py_2()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.warning.alpha(0.55))
                .bg(theme.warning.alpha(0.12))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(format!(
                            "Project file not found at {}. It may have been moved or deleted.",
                            shorten_path(missing_path)
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Button::new("welcome-missing-remove")
                                .outline()
                                .small()
                                .label("Remove")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.missing_notice = None;
                                    let shell = shell_for_remove.clone();
                                    let path = remove_path.clone();
                                    window.defer(cx, move |_, cx| {
                                        let _ = shell.update(cx, |shell, cx| {
                                            shell.remove_recent_project(&path, cx);
                                        });
                                    });
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("welcome-missing-dismiss")
                                .ghost()
                                .small()
                                .label("Dismiss")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.missing_notice = None;
                                    cx.notify();
                                })),
                        ),
                )
        });

        let list = if recent_projects.is_empty() {
            div()
                .id("welcome-recent-empty")
                .test_support()
                .py_3()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(
                    "No recent projects yet. Create a new project or open an existing .alp file to get started.",
                )
                .into_any_element()
        } else {
            let mut rows = div().flex().flex_col().gap_1();
            for (index, entry) in recent_projects.iter().enumerate() {
                rows = rows.child(self.render_recent_row(index, entry, active_project_path, cx));
            }
            rows.into_any_element()
        };

        card(cx)
            .id("welcome-recent-projects")
            .test_support()
            .bg(theme.muted.alpha(0.35))
            .gap_2p5()
            .child(header)
            .children(missing_banner)
            .child(list)
    }

    fn render_recent_row(
        &self,
        index: usize,
        entry: &RecentProject,
        active_project_path: Option<&Path>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let exists = entry.path.is_file();
        let is_current = active_project_path.is_some_and(|active| active == entry.path.as_path());
        let group_name = SharedString::from(format!("welcome-recent-row-{index}"));
        let display_path = shorten_path(&entry.path);
        let row_hover_bg = if exists {
            theme.list_hover
        } else {
            theme.muted.alpha(0.55)
        };
        let remove_hover_bg = theme.foreground.alpha(0.1);
        let remove_active_bg = theme.foreground.alpha(0.2);
        let remove_fg = theme.muted_foreground;
        let remove_hover_fg = theme.foreground;

        let open_path = entry.path.clone();
        let remove_path = entry.path.clone();
        let shell_for_open = self.shell.clone();
        let shell_for_remove = self.shell.clone();
        let project_name = entry.name.clone();

        let remove_button = Button::new(format!("welcome-recent-remove-{index}"))
            .icon(IconName::Close)
            .small()
            .custom(
                ButtonCustomVariant::new(cx)
                    .foreground(remove_hover_fg)
                    .hover_foreground(remove_hover_fg)
                    .hover(remove_hover_bg)
                    .active(remove_active_bg),
            )
            .text_color(remove_fg)
            .size_6()
            .p_0()
            .rounded_full()
            .tab_stop(false)
            .tooltip("Remove from Recent Projects")
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                if this.missing_notice.as_deref() == Some(remove_path.as_path()) {
                    this.missing_notice = None;
                }
                let shell = shell_for_remove.clone();
                let path = remove_path.clone();
                window.defer(cx, move |_, cx| {
                    let _ = shell.update(cx, |shell, cx| {
                        shell.remove_recent_project(&path, cx);
                    });
                });
                cx.notify();
            }));

        div()
            .id(format!("welcome-recent-project-{index}"))
            .test_support()
            .aria_label(if exists {
                format!("Open recent project {}", entry.name)
            } else {
                format!("Missing recent project {}", entry.name)
            })
            .group(group_name.clone())
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .px_3()
            .py_2()
            .rounded(theme.radius)
            .cursor_pointer()
            .hover(move |style| style.bg(row_hover_bg))
            .on_click(cx.listener(move |this, _, window, cx| {
                let shell = shell_for_open.clone();
                let path = open_path.clone();
                if exists {
                    this.missing_notice = None;
                } else {
                    this.missing_notice = Some(path.clone());
                }
                window.defer(cx, move |window, cx| {
                    let _ = shell.update(cx, |shell, cx| {
                        shell.open_recent_project(path, window, cx);
                    });
                });
                cx.notify();
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_sm()
                                    .font_medium()
                                    .text_color(if exists {
                                        theme.foreground
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .child(project_name),
                            )
                            .when(is_current, |row| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded_full()
                                        .bg(theme.primary.alpha(0.2))
                                        .text_xs()
                                        .text_color(theme.foreground)
                                        .child("Open"),
                                )
                            })
                            .when(!exists, |row| {
                                row.child(
                                    div()
                                        .id(format!("welcome-recent-missing-{index}"))
                                        .test_support()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded_full()
                                        .bg(theme.muted)
                                        .border_1()
                                        .border_color(theme.border)
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child("Missing"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id(format!("welcome-recent-path-{index}"))
                            .test_support()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(display_path),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when_some(entry.board.as_ref(), |right, board| {
                        right.child(
                            div()
                                .id(format!("welcome-recent-board-{index}"))
                                .test_support()
                                .px_2()
                                .py_0p5()
                                .rounded_full()
                                .bg(theme.muted)
                                .border_1()
                                .border_color(theme.border)
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(board.clone()),
                        )
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .opacity(if exists { 0.0 } else { 0.8 })
                            .group_hover(group_name, |style| style.opacity(1.0))
                            .child(remove_button),
                    ),
            )
    }

    fn render_shortcuts_footer(
        &self,
        keymap: KeymapPreset,
        overrides: &BTreeMap<String, Option<String>>,
        os: OperatingSystem,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let mut items = Vec::with_capacity(QUICK_REFERENCE_SHORTCUTS.len());

        for &(id, label) in QUICK_REFERENCE_SHORTCUTS {
            let keystrokes = shortcut_by_id(id)
                .map(|spec| effective_keystrokes(spec, keymap, overrides, os))
                .unwrap_or_default();
            let formatted = if keystrokes.is_empty() {
                "Not set".to_owned()
            } else {
                Kbd::format(&keystrokes[0])
            };
            let key_badge = if let Some(first) = keystrokes.into_iter().next() {
                Kbd::new(first).into_any_element()
            } else {
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("Not set")
                    .into_any_element()
            };
            items.push(
                div()
                    .id(format!("welcome-shortcut-{id}"))
                    .test_support()
                    .aria_label(format!("{label}: {formatted}"))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(label),
                    )
                    .child(key_badge),
            );
        }

        div()
            .id("welcome-shortcuts-footer")
            .test_support()
            .pt_3()
            .border_t_1()
            .border_color(theme.border.alpha(0.6))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap_x_4()
            .gap_y_2()
            .children(items)
    }
}

pub(crate) fn shorten_path(path: &Path) -> String {
    let home = dirs::home_dir();
    shorten_path_with_home(path, home.as_deref())
}

fn shorten_path_with_home(path: &Path, home: Option<&Path>) -> String {
    let (prefix, tail_path) = match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(relative) => (Some("~"), relative),
        None => (None, path),
    };

    let parts: Vec<String> = tail_path
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();

    if let Some(tilde) = prefix {
        if parts.is_empty() {
            return tilde.to_owned();
        }
        if parts.len() > 4 {
            let tail = &parts[parts.len() - 3..];
            return format!("{tilde}/…/{}", tail.join("/"));
        }
        return format!("{tilde}/{}", parts.join("/"));
    }

    if parts.len() > 5 {
        let root_prefix = if path.is_absolute() && !cfg!(windows) {
            "/"
        } else {
            ""
        };
        let tail = &parts[parts.len() - 3..];
        return format!("{root_prefix}…/{}", tail.join("/"));
    }

    path.display().to_string()
}

fn welcome_version_badge() -> String {
    let version = alchitry_analytics::app_version(env!("CARGO_PKG_VERSION"));
    format_welcome_version_badge(
        &version,
        alchitry_analytics::release_channel().as_deref(),
        alchitry_analytics::build_date().as_deref(),
    )
}

fn format_welcome_version_badge(
    version: &str,
    channel: Option<&str>,
    build_date: Option<&str>,
) -> String {
    let clean_date = build_date.map(str::trim).filter(|value| !value.is_empty());
    match channel.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) if value.eq_ignore_ascii_case("nightly") => match clean_date {
            Some(date) => format!("v{version} Nightly ({date})"),
            None => format!("v{version} Nightly"),
        },
        Some(value) if value.eq_ignore_ascii_case("beta") => format!("v{version} Beta"),
        _ => format!("v{version}"),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{format_welcome_version_badge, shorten_path_with_home};

    #[test]
    fn welcome_version_badge_formats_channel_and_nightly_date() {
        assert_eq!(
            format_welcome_version_badge("2.1.0", Some("stable"), Some("2026-12-28")),
            "v2.1.0"
        );
        assert_eq!(
            format_welcome_version_badge("2.1.0", Some("beta"), Some("2026-12-28")),
            "v2.1.0 Beta"
        );
        assert_eq!(
            format_welcome_version_badge("2.1.0.42", Some("nightly"), Some("2026-12-28")),
            "v2.1.0.42 Nightly (2026-12-28)"
        );
        assert_eq!(
            format_welcome_version_badge("2.1.0.42", Some("NIGHTLY"), None),
            "v2.1.0.42 Nightly"
        );
        assert_eq!(format_welcome_version_badge("2.1.0", None, None), "v2.1.0");
    }

    #[test]
    fn shorten_path_replaces_home_and_condenses_deep_paths() {
        let home = Path::new("/home/alice");
        assert_eq!(
            shorten_path_with_home(
                Path::new("/home/alice/alchitry/Blinky/Blinky.alp"),
                Some(home),
            ),
            "~/alchitry/Blinky/Blinky.alp"
        );
        assert_eq!(
            shorten_path_with_home(
                Path::new("/home/alice/a/b/c/d/Blinky/Blinky.alp"),
                Some(home),
            ),
            "~/…/d/Blinky/Blinky.alp"
        );
        assert_eq!(
            shorten_path_with_home(Path::new("/tmp/ws/Demo/Demo.alp"), Some(home)),
            PathBuf::from("/tmp/ws/Demo/Demo.alp").display().to_string()
        );
        assert_eq!(
            shorten_path_with_home(Path::new("/a/b/c/d/e/Demo/Demo.alp"), Some(home)),
            if cfg!(windows) {
                "…/e/Demo/Demo.alp"
            } else {
                "/…/e/Demo/Demo.alp"
            }
        );
    }
}
