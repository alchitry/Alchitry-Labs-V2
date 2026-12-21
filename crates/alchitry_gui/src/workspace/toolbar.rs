use super::{
    actions::{
        NewAcfFile, NewLucidFile, NewProject, NewPythonTestbench, NewSystemVerilogFile,
        OpenProject, OpenSettings, SaveFiles, SaveProjectCopy,
    },
    alchitry_dialog::titlebar_close_button,
    shell::WorkspaceShell,
};
use crate::jobs::LoadTarget;
use crate::svg_image::svg_image;
use alchitry_boards::{BOARDS, Board, FpgaFamily};
use alchitry_library::mig_project;
use gpui_kit::{
    App,
    component::{
        ActiveTheme, Colorize, Icon, TitleBar,
        button::{Button, ButtonCustomVariant, ButtonRounded, ButtonVariants},
        menu::{DropdownMenu, PopupMenuItem},
    },
    prelude::FluentBuilder as _,
    px, *,
};

/// A toolbar button that fills the toolbar's height with a 1:1 aspect ratio
/// and shows only an icon. The given text is displayed as a tooltip on hover,
/// and the button gets a subtle background with square corners while hovered.
/// The returned button can be disabled by its caller.
fn toolbar_icon_button(
    cx: &App,
    id: impl Into<ElementId>,
    icon_path: &'static str,
    tooltip: impl Into<SharedString>,
) -> Button {
    let theme = cx.theme();
    let foreground = theme.foreground;
    let (hover, active) = toolbar_button_colors(theme.title_bar, foreground);
    toolbar_icon_button_with_colors(
        cx,
        id,
        Icon::default().path(icon_path),
        0.5,
        tooltip,
        hover,
        active,
        foreground,
    )
    .text_color(theme.muted_foreground.alpha(0.5))
}

fn toolbar_action_button(
    cx: &App,
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    tooltip: impl Into<SharedString>,
) -> Button {
    let theme = cx.theme();
    let foreground = theme.foreground;
    let (hover, active) = toolbar_button_colors(theme.title_bar, foreground);
    toolbar_icon_button_with_colors(cx, id, icon, 0.7, tooltip, hover, active, foreground)
}

fn toolbar_button_colors(title_bar: Hsla, foreground: Hsla) -> (Hsla, Hsla) {
    (
        title_bar.mix(foreground, 0.05),
        title_bar.mix(foreground, 0.1),
    )
}

trait BoardHardwareExt {
    fn supports_ram_loading(self) -> bool;
}

impl BoardHardwareExt for Board {
    fn supports_ram_loading(self) -> bool {
        self.family() != FpgaFamily::Ice40
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn toolbar_icon_button_with_colors(
    cx: &App,
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    icon_scale: f32,
    tooltip: impl Into<SharedString>,
    hover: Hsla,
    active: Hsla,
    foreground: Hsla,
) -> Button {
    let tooltip = tooltip.into();
    Button::new(id)
        .custom(
            ButtonCustomVariant::new(cx)
                .foreground(foreground)
                .hover_foreground(foreground)
                .hover(hover)
                .active(active),
        )
        .rounded(ButtonRounded::None)
        .flex_shrink_0()
        .h_full()
        .w_auto()
        .aspect_square()
        .p_0()
        .child(icon.into().size(relative(icon_scale)))
        .accessibility_label(tooltip.clone())
        .tooltip(tooltip)
}

impl WorkspaceShell {
    pub(super) fn render_titlebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.shared.session.borrow();
        let project_open = session.is_some();
        let current_board = session.as_ref().and_then(|session| session.info.board);
        let has_regenerable_ip_cores = session.as_ref().is_some_and(|session| {
            session
                .info
                .ip_cores
                .iter()
                .any(|core| core.xci.as_ref().is_some_and(|path| path.is_file()))
        });
        drop(session);
        let compatible_boards = self.compatible_boards();
        let job_running = self.active_job.is_some();
        let view = cx.entity();
        let component_library_button = toolbar_action_button(
            cx,
            "component-library",
            Icon::default().path("alchitry/icons/component.svg"),
            "Component Library",
        )
        .h_10()
        .w_10();
        let component_library_button = if let Some(board) =
            current_board.filter(|board| board.family() == FpgaFamily::Artix7)
        {
            let view = view.clone();
            component_library_button
                .dropdown_menu(move |menu, window, _cx| {
                    menu.item(PopupMenuItem::new("Component Library").on_click(
                        window.listener_for(&view, |this, _, window, cx| {
                            this.open_component_library(window, cx);
                        }),
                    ))
                    .item(
                        PopupMenuItem::new("Vivado IP Catalog")
                            .disabled(!project_open || job_running)
                            .on_click(window.listener_for(&view, |this, _, window, cx| {
                                this.open_vivado_ip_catalog(window, cx);
                            })),
                    )
                    .item(
                        PopupMenuItem::new("Generate MIG Core (DDR)")
                            .disabled(!project_open || job_running || mig_project(board).is_none())
                            .on_click(window.listener_for(&view, |this, _, window, cx| {
                                this.request_mig_core(window, cx);
                            })),
                    )
                    .item(
                        PopupMenuItem::new("Regenerate IP Cores")
                            .disabled(!project_open || job_running || !has_regenerable_ip_cores)
                            .on_click(window.listener_for(&view, |this, _, window, cx| {
                                this.regenerate_all_ip_cores(window, cx);
                            })),
                    )
                    .item(
                        PopupMenuItem::new("Sync IP Cores")
                            .disabled(!project_open || job_running)
                            .on_click(window.listener_for(&view, |this, _, window, cx| {
                                this.sync_ip_cores(window, cx);
                            })),
                    )
                })
                .into_any_element()
        } else {
            component_library_button
                .on_click(
                    cx.listener(|this, _, window, cx| this.open_component_library(window, cx)),
                )
                .into_any_element()
        };
        TitleBar::new()
            .h_10()
            .border_b_0()
            .pl_0()
            .bg(cx.theme().title_bar)
            .window_controls(false)
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_1()
                    .h_full()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_1()
                            .h_full()
                            .child({
                                #[cfg(target_os = "macos")]
                                let width = px(80.);
                                #[cfg(not(target_os = "macos"))]
                                let width = px(12.);
                                div().w(width).flex_shrink_0()
                            })
                            .child(
                                div()
                                    .id("alchitry-logo")
                                    .h_full()
                                    .aspect_square()
                                    .flex_shrink_0()
                                    .test_support()
                                    .flex()
                                    .items_center()
                                    .child(
                                        svg_image(
                                            include_bytes!("../../assets/icons/alchitry_icon.svg")
                                                .as_slice(),
                                        )
                                        .size(relative(0.8)),
                                    ),
                            )
                            .child(
                                toolbar_action_button(
                                    cx,
                                    "application-menu",
                                    Icon::default().path("alchitry/icons/menu.svg"),
                                    "Menu",
                                )
                                .h_10()
                                .w_10()
                                .dropdown_menu(
                                    move |menu, window, cx| {
                                        let compatible_boards = compatible_boards.clone();
                                        let view = view.clone();
                                        menu.menu("New Project", Box::new(NewProject))
                                            .menu("Open Project", Box::new(OpenProject))
                                            .menu("Save Files", Box::new(SaveFiles))
                                            .menu("Save Project As", Box::new(SaveProjectCopy))
                                            .separator()
                                            .menu("New Lucid File", Box::new(NewLucidFile))
                                            .menu(
                                                "New SystemVerilog File",
                                                Box::new(NewSystemVerilogFile),
                                            )
                                            .menu("New ACF File", Box::new(NewAcfFile))
                                            .menu(
                                                "New Python Testbench",
                                                Box::new(NewPythonTestbench),
                                            )
                                            .separator()
                                            .submenu(
                                                "Board",
                                                window,
                                                cx,
                                                move |submenu, window, _cx| {
                                                    BOARDS.into_iter().fold(
                                                        submenu,
                                                        |submenu, board| {
                                                            submenu.item(
                                                                PopupMenuItem::new(board.name())
                                                                    .checked(
                                                                        current_board == Some(board),
                                                                    )
                                                                    .disabled(
                                                                        !project_open
                                                                            || !compatible_boards
                                                                            .contains(&board),
                                                                    )
                                                                    .on_click(window.listener_for(
                                                                        &view,
                                                                        move |this, _, window, cx| {
                                                                            this.request_board_change(
                                                                                board, window, cx,
                                                                            );
                                                                        },
                                                                    )),
                                                            )
                                                        },
                                                    )
                                                },
                                            )
                                            .separator()
                                            .menu("Settings…", Box::new(OpenSettings))
                                    },
                                ),
                            )
                            .child(component_library_button)
                            .child(if job_running {
                                toolbar_action_button(
                                    cx,
                                    "cancel-job",
                                    Icon::default().path("alchitry/icons/cancel.svg"),
                                    "Cancel",
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.cancel_job(cx)))
                                .into_any_element()
                            } else {
                                toolbar_action_button(
                                    cx,
                                    "build-project",
                                    Icon::default().path("alchitry/icons/build.svg"),
                                    "Build",
                                )
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.start_build(window, cx)),
                                )
                                .into_any_element()
                            })
                            .child(
                                toolbar_action_button(
                                    cx,
                                    "load-flash",
                                    Icon::default().path("alchitry/icons/load.svg"),
                                    "Load to Flash",
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.start_load(LoadTarget::Flash, window, cx)
                                    },
                                )),
                            )
                            .when(
                                current_board.is_none_or(BoardHardwareExt::supports_ram_loading),
                                |toolbar| {
                                    toolbar.child(
                                        toolbar_action_button(
                                            cx,
                                            "load-ram",
                                            Icon::default().path("alchitry/icons/load_temp.svg"),
                                            "Load to RAM (Temporary)",
                                        )
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.start_load(LoadTarget::Ram, window, cx)
                                            }),
                                        ),
                                    )
                                },
                            )
                            .child(
                                toolbar_action_button(
                                    cx,
                                    "erase",
                                    Icon::default().path("alchitry/icons/erase.svg"),
                                    "Erase Flash",
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.start_load(LoadTarget::Erase, window, cx)
                                    },
                                )),
                            )
                            .child(
                                toolbar_action_button(
                                    cx,
                                    "serial-terminal",
                                    Icon::default().path("alchitry/icons/terminal.svg"),
                                    "Serial Terminal",
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.open_serial_terminal(window, cx);
                                    },
                                )),
                            ),
                    )
                    .child(
                        div()
                            .id("titlebar-title")
                            .test_support()
                            .flex_shrink_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .px_2()
                            .text_base()
                            .child(format!("Alchitry Labs - {}", env!("CARGO_PKG_VERSION"))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .flex_1()
                            .h_full()
                            .child(
                                toolbar_icon_button(
                                    cx,
                                    "minimize-window",
                                    "alchitry/icons/minimize.svg",
                                    "Minimize",
                                )
                                .on_click(|_, window, _| window.minimize_window()),
                            )
                            .child(
                                toolbar_icon_button(
                                    cx,
                                    "maximize-window",
                                    "alchitry/icons/maximize.svg",
                                    "Maximize",
                                )
                                .on_click(|_, window, _| window.zoom_window()),
                            )
                            .child(titlebar_close_button(cx, "close-window").on_click(
                                cx.listener(|this, _, window, cx| {
                                    if this.request_close(window, cx) {
                                        window.remove_window();
                                    }
                                }),
                            )),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::toolbar_button_colors;
    use gpui_kit::{Hsla, component::Colorize, rgb};

    #[test]
    fn toolbar_colors_are_subtle_in_the_dark_theme() {
        let title_bar: Hsla = rgb(0x232323).into();
        let foreground: Hsla = rgb(0xffffff).into();
        let (hover, active) = toolbar_button_colors(title_bar, foreground);

        assert_eq!(hover, title_bar.mix(foreground, 0.05));
        assert_eq!(active, title_bar.mix(foreground, 0.1));
        assert!(hover.l > title_bar.l);
        assert!(active.l > hover.l);
    }

    #[test]
    fn toolbar_colors_are_subtle_in_the_light_theme() {
        let title_bar: Hsla = rgb(0xf0f0f0).into();
        let foreground: Hsla = rgb(0x000000).into();
        let (hover, active) = toolbar_button_colors(title_bar, foreground);

        assert_eq!(hover, title_bar.mix(foreground, 0.05));
        assert_eq!(active, title_bar.mix(foreground, 0.1));
        assert!(hover.l < title_bar.l);
        assert!(active.l < hover.l);
    }
}
