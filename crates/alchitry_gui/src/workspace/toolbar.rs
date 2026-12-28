use std::sync::LazyLock;

use super::{
    actions::{
        BuildHighEffort, FindInProject, ImportFiles, LaunchInteractiveSimulation, NewAcfFile,
        NewLucidFile, NewPcfFile, NewProject, NewPythonTestbench, NewSdcFile, NewSystemVerilogFile,
        NewSystemVerilogTestbench, NewXdcFile, OpenCommandPalette, OpenHardwareDebugger,
        OpenPinPlanner, OpenProject, OpenSettings, OpenTimingAnalyzer,
        PreviewGeneratedSystemVerilog, QuickOpen,
        ReplaceInProject, RunSimulation, SaveFiles, SaveProjectCopy, SwitchToLoader,
    },
    shell::WorkspaceShell,
};
use crate::services::jobs::LoadTarget;
use crate::theme::LabsTheme;
use crate::ui::{
    svg_image::{SvgSource, svg_image},
    titlebar_close_button, toolbar_action_button, toolbar_icon_button,
};

static LOGO_SVG: LazyLock<SvgSource> = LazyLock::new(|| {
    SvgSource::from(include_bytes!("../../assets/icons/alchitry_icon.svg").as_slice())
});
use alchitry_boards::{Board, FpgaFamily};
use alchitry_library::mig_project;
use gpui_kit::{
    component::{
        ActiveTheme, Icon, TitleBar,
        menu::{DropdownMenu, PopupMenuItem},
    },
    prelude::FluentBuilder as _,
    px, *,
};

trait BoardHardwareExt {
    fn supports_ram_loading(self) -> bool;
}

impl BoardHardwareExt for Board {
    fn supports_ram_loading(self) -> bool {
        self.family() != FpgaFamily::Ice40
    }
}

fn toolbar_divider(color: Hsla) -> Div {
    div()
        .w(px(1.))
        .h(px(20.))
        .mx(px(4.))
        .flex_shrink_0()
        .bg(color)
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
        let job_running = self.active_job.is_some();
        let is_light_theme = !cx.theme().is_dark();
        let divider_color = cx.theme().title_bar_border;
        let dark_title_bar: Hsla = rgb(LabsTheme::dark().title_bar).into();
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
                                    .justify_center()
                                    .child(if is_light_theme {
                                        div()
                                            .id("alchitry-logo-badge")
                                            .test_support()
                                            .size(relative(0.88))
                                            .rounded_full()
                                            .bg(dark_title_bar)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(svg_image(LOGO_SVG.clone()).size(relative(0.9)))
                                            .into_any_element()
                                    } else {
                                        svg_image(LOGO_SVG.clone())
                                            .size(relative(0.8))
                                            .into_any_element()
                                    }),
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
                                        let recent_projects =
                                            view.read(cx).settings_store.recent_projects().to_vec();
                                        let view_for_recent = view.clone();
                                        let menu_max_h =
                                            (window.viewport_size().height - px(96.)).max(px(240.));
                                        let mut menu = menu
                                            .max_h(menu_max_h)
                                            .menu("New Project", Box::new(NewProject))
                                            .menu("Open Project", Box::new(OpenProject))
                                            .submenu(
                                                "Open Recent",
                                                window,
                                                cx,
                                                move |mut submenu, window, _cx| {
                                                    if recent_projects.is_empty() {
                                                        submenu = submenu.item(
                                                            PopupMenuItem::new(
                                                                "No Recent Projects",
                                                            )
                                                            .disabled(true),
                                                        );
                                                    } else {
                                                        for entry in &recent_projects {
                                                            let missing = !entry.path.is_file();
                                                            let label = if missing {
                                                                format!("{} (Missing)", entry.name)
                                                            } else if let Some(board) = &entry.board
                                                            {
                                                                format!("{} ({board})", entry.name)
                                                            } else {
                                                                entry.name.clone()
                                                            };
                                                            let path = entry.path.clone();
                                                            submenu = submenu.item(
                                                                PopupMenuItem::new(label)
                                                                    .on_click(window.listener_for(
                                                                    &view_for_recent,
                                                                    move |this, _, window, cx| {
                                                                        this.open_recent_project(
                                                                            path.clone(),
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    },
                                                                )),
                                                            );
                                                        }
                                                        submenu = submenu.separator().item(
                                                            PopupMenuItem::new(
                                                                "Clear Recent Projects",
                                                            )
                                                            .on_click(window.listener_for(
                                                                &view_for_recent,
                                                                |this, _, _, cx| {
                                                                    this.clear_recent_projects(cx);
                                                                },
                                                            )),
                                                        );
                                                    }
                                                    submenu
                                                },
                                            )
                                            .menu("Save Files", Box::new(SaveFiles))
                                            .menu("Save Project As", Box::new(SaveProjectCopy))
                                            .separator()
                                            .menu("New Lucid File", Box::new(NewLucidFile))
                                            .menu(
                                                "New SystemVerilog File",
                                                Box::new(NewSystemVerilogFile),
                                            )
                                            .menu("New ACF File", Box::new(NewAcfFile));
                                        match current_board.map(Board::family) {
                                            Some(FpgaFamily::Artix7) => {
                                                menu =
                                                    menu.menu("New XDC File", Box::new(NewXdcFile));
                                            }
                                            Some(FpgaFamily::Ice40) => {
                                                menu = menu
                                                    .menu("New PCF File", Box::new(NewPcfFile))
                                                    .menu("New SDC File", Box::new(NewSdcFile));
                                            }
                                            None => {}
                                        }
                                        menu.menu(
                                            "New Python Testbench",
                                            Box::new(NewPythonTestbench),
                                        )
                                        .menu(
                                            "New SystemVerilog Testbench",
                                            Box::new(NewSystemVerilogTestbench),
                                        )
                                        .separator()
                                        .menu("Import Files", Box::new(ImportFiles))
                                        .separator()
                                        .submenu("Navigate & Search", window, cx, |sub, _, _| {
                                            sub.menu("Quick Open…", Box::new(QuickOpen))
                                                .menu(
                                                    "Command Palette…",
                                                    Box::new(OpenCommandPalette),
                                                )
                                                .menu("Find in Project…", Box::new(FindInProject))
                                                .menu(
                                                    "Replace in Project…",
                                                    Box::new(ReplaceInProject),
                                                )
                                        })
                                        .menu(
                                            "Preview Generated SystemVerilog",
                                            Box::new(PreviewGeneratedSystemVerilog),
                                        )
                                        .separator()
                                        .menu("Run Simulations", Box::new(RunSimulation))
                                        .menu(
                                            "Interactive Simulator",
                                            Box::new(LaunchInteractiveSimulation),
                                        )
                                        .item(
                                            PopupMenuItem::new("Open Simulation Results")
                                                .disabled(!project_open)
                                                .on_click(window.listener_for(
                                                    &view,
                                                    |this, _, window, cx| {
                                                        this.open_simulation_panel(window, cx);
                                                    },
                                                )),
                                        )
                                        .menu("Pin Planner", Box::new(OpenPinPlanner))
                                        .submenu("Timing", window, cx, |sub, _, _| {
                                            sub.menu(
                                                "Timing Analyzer",
                                                Box::new(OpenTimingAnalyzer),
                                            )
                                            .menu("Build (High Effort)", Box::new(BuildHighEffort))
                                        })
                                        .menu("Hardware Debugger", Box::new(OpenHardwareDebugger))
                                        .separator()
                                        .menu("Settings…", Box::new(OpenSettings))
                                        .separator()
                                        .menu("Switch to Alchitry Loader", Box::new(SwitchToLoader))
                                    },
                                ),
                            )
                            .child(component_library_button)
                            .child(toolbar_divider(divider_color))
                            .child(
                                toolbar_action_button(
                                    cx,
                                    "run-simulation",
                                    Icon::default().path("alchitry/icons/simulate.svg"),
                                    "Run Testbenches",
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.start_simulation(window, cx);
                                    },
                                )),
                            )
                            .child(
                                toolbar_action_button(
                                    cx,
                                    "interactive-simulation",
                                    Icon::default().path("alchitry/icons/board_sim.svg"),
                                    "Interactive Simulator",
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.start_interactive_simulation(window, cx);
                                    },
                                )),
                            )
                            .child(toolbar_divider(divider_color))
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
                            .child(toolbar_divider(divider_color))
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
                            )
                            .child(
                                toolbar_action_button(
                                    cx,
                                    "register-interface",
                                    Icon::default().path("alchitry/icons/memory.svg"),
                                    "Register Interface",
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.open_register_interface(window, cx);
                                    },
                                )),
                            )
                            .child(
                                toolbar_action_button(
                                    cx,
                                    "hardware-debugger",
                                    Icon::default().path("alchitry/icons/debug.svg"),
                                    "Hardware Debugger",
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.open_hardware_debugger(window, cx);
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
                            .child(main_window_title()),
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

pub(crate) fn app_window_title(app_name: &str) -> String {
    let version = alchitry_analytics::app_version(env!("CARGO_PKG_VERSION"));
    format_app_window_title(
        app_name,
        &version,
        alchitry_analytics::release_channel().as_deref(),
        alchitry_analytics::build_date().as_deref(),
        cfg!(debug_assertions),
    )
}

fn main_window_title() -> String {
    app_window_title("Alchitry Labs")
}

fn format_app_window_title(
    app_name: &str,
    version: &str,
    channel: Option<&str>,
    build_date: Option<&str>,
    debug_assertions: bool,
) -> String {
    let clean_date = build_date.map(str::trim).filter(|value| !value.is_empty());
    let suffix = match channel.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) if value.eq_ignore_ascii_case("beta") => Some("Beta".to_owned()),
        Some(value) if value.eq_ignore_ascii_case("nightly") => match clean_date {
            Some(date) => Some(format!("Nightly ({date})")),
            None => Some("Nightly".to_owned()),
        },
        Some(value)
            if matches!(
                value.to_ascii_lowercase().as_str(),
                "stable" | "release" | "production" | "prod"
            ) =>
        {
            None
        }
        Some(_) => Some("Dev".to_owned()),
        None if debug_assertions => Some("Dev".to_owned()),
        None => None,
    };

    match suffix {
        Some(label) => format!("{app_name} - {version} {label}"),
        None => format!("{app_name} - {version}"),
    }
}

#[cfg(test)]
fn format_main_window_title(
    version: &str,
    channel: Option<&str>,
    build_date: Option<&str>,
    debug_assertions: bool,
) -> String {
    format_app_window_title(
        "Alchitry Labs",
        version,
        channel,
        build_date,
        debug_assertions,
    )
}

#[cfg(test)]
mod tests {
    use super::format_main_window_title;

    #[test]
    fn main_window_title_appends_beta_nightly_or_dev_suffix() {
        assert_eq!(
            format_main_window_title("2.1.0", Some("stable"), Some("2026-12-28"), false),
            "Alchitry Labs - 2.1.0"
        );
        assert_eq!(
            format_main_window_title("2.1.0", Some("beta"), Some("2026-12-28"), false),
            "Alchitry Labs - 2.1.0 Beta"
        );
        assert_eq!(
            format_main_window_title("2.1.0", Some("BETA"), None, true),
            "Alchitry Labs - 2.1.0 Beta"
        );
        assert_eq!(
            format_main_window_title("2.1.0.42", Some("nightly"), Some("2026-12-28"), false),
            "Alchitry Labs - 2.1.0.42 Nightly (2026-12-28)"
        );
        assert_eq!(
            format_main_window_title("2.1.0.42", Some("NIGHTLY"), Some(" 2026-12-28 "), true),
            "Alchitry Labs - 2.1.0.42 Nightly (2026-12-28)"
        );
        assert_eq!(
            format_main_window_title("2.1.0.42", Some("nightly"), None, false),
            "Alchitry Labs - 2.1.0.42 Nightly"
        );
        assert_eq!(
            format_main_window_title("2.1.0.42", Some("nightly"), Some("   "), false),
            "Alchitry Labs - 2.1.0.42 Nightly"
        );
        assert_eq!(
            format_main_window_title("2.1.0", Some("dev"), None, false),
            "Alchitry Labs - 2.1.0 Dev"
        );
        assert_eq!(
            format_main_window_title("2.1.0", Some("debug"), None, false),
            "Alchitry Labs - 2.1.0 Dev"
        );
        assert_eq!(
            format_main_window_title("2.1.0", None, None, true),
            "Alchitry Labs - 2.1.0 Dev"
        );
        assert_eq!(
            format_main_window_title("2.1.0", None, None, false),
            "Alchitry Labs - 2.1.0"
        );
    }
}
