use std::{sync::LazyLock, time::Duration};

use super::{
    actions::{
        BuildHighEffort, FindInProject, ImportFiles, LaunchInteractiveSimulation, NewAcfFile,
        NewLucidFile, NewPcfFile, NewProject, NewPythonTestbench, NewSdcFile, NewSystemVerilogFile,
        NewSystemVerilogTestbench, NewXdcFile, OpenCommandPalette, OpenHardwareDebugger,
        OpenPinPlanner, OpenProject, OpenSettings, OpenTimingAnalyzer,
        PreviewGeneratedSystemVerilog, QuickOpen, ReplaceInProject, RunSimulation, SaveFiles,
        SaveProjectCopy, SwitchToLoader,
    },
    shell::WorkspaceShell,
};
use crate::services::{board_connections::BoardSnapshot, jobs::LoadTarget};
use crate::theme::LabsTheme;
use crate::ui::{
    LabsDropdownMenu,
    svg_image::{SvgSource, svg_image},
    titlebar_close_button, toolbar_action_button, toolbar_action_button_accent,
    toolbar_icon_button,
};

static LOGO_SVG: LazyLock<SvgSource> = LazyLock::new(|| {
    SvgSource::from(include_bytes!("../../assets/icons/alchitry_icon.svg").as_slice())
});
use alchitry_boards::{Board, FpgaFamily};
use alchitry_library::mig_project;
use gpui_kit::{
    base::{Disableable as _, TestSupportExt as _},
    component::{ActiveTheme, Icon, TitleBar, menu::PopupMenuItem},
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

/// Computes `(disabled, tooltip)` for a workspace board-programming action
/// (`Load to Flash`, `Load to RAM (Temporary)`, or `Erase Flash`).
pub(crate) fn load_action_state(
    target: LoadTarget,
    project_open: bool,
    current_board: Option<Board>,
    job_running: bool,
    snapshot: &BoardSnapshot,
) -> (bool, String) {
    let action_name = match target {
        LoadTarget::Flash => "Load to Flash",
        LoadTarget::Ram => "Load to RAM (Temporary)",
        LoadTarget::Erase => "Erase Flash",
    };

    if job_running {
        return (
            true,
            format!("{action_name} — Wait for the current job to finish"),
        );
    }
    if !project_open {
        return (true, format!("{action_name} — Open a project first"));
    }
    let Some(board) = current_board else {
        return (true, format!("{action_name} — Select a target board first"));
    };
    if target == LoadTarget::Ram && !board.supports_ram_loading() {
        return (
            true,
            format!("{action_name} — Not supported on {}", board.name()),
        );
    }
    if !snapshot.has_board(board) {
        if let Some(error) = &snapshot.last_error {
            return (true, format!("{action_name} — USB scan failed: {error}"));
        }
        let connected = snapshot.connected_board_names();
        let reason = if connected.is_empty() {
            format!("No {} connected", board.name())
        } else {
            format!(
                "No {} connected (connected: {})",
                board.name(),
                connected.join(", ")
            )
        };
        return (true, format!("{action_name} — {reason}"));
    }

    (false, action_name.to_owned())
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
        drop(session);
        let job_running = self.active_job.is_some();
        let board_snapshot = self.board_connections.read(cx).snapshot().clone();
        let (load_flash_disabled, load_flash_tooltip) = load_action_state(
            LoadTarget::Flash,
            project_open,
            current_board,
            job_running,
            &board_snapshot,
        );
        let (load_ram_disabled, load_ram_tooltip) = load_action_state(
            LoadTarget::Ram,
            project_open,
            current_board,
            job_running,
            &board_snapshot,
        );
        let (erase_disabled, erase_tooltip) = load_action_state(
            LoadTarget::Erase,
            project_open,
            current_board,
            job_running,
            &board_snapshot,
        );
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
            let shared_for_menu = self.shared.clone();
            component_library_button
                .dropdown_menu(move |menu, window, _cx| {
                    let has_regenerable_ip_cores =
                        shared_for_menu
                            .session
                            .borrow()
                            .as_ref()
                            .is_some_and(|session| {
                                session.info.ip_cores.iter().any(|core| {
                                    core.xci.as_ref().is_some_and(|path| path.is_file())
                                })
                            });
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
                            .child(
                                toolbar_action_button(
                                    cx,
                                    "pin-planner",
                                    Icon::default().path("alchitry/icons/pin_planner.svg"),
                                    "Pin Planner",
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.open_pin_planner(window, cx);
                                    },
                                )),
                            )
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
                            .child({
                                let interactive_sim_running = self
                                    .board_simulations
                                    .iter()
                                    .any(|panel| panel.read(cx).is_running());
                                let btn = if interactive_sim_running {
                                    toolbar_action_button_accent(
                                        cx,
                                        "interactive-simulation",
                                        marching_board_sim_icon(cx.theme().primary),
                                        "Interactive Simulator (Running)",
                                    )
                                } else {
                                    toolbar_action_button(
                                        cx,
                                        "interactive-simulation",
                                        Icon::default().path("alchitry/icons/board_sim.svg"),
                                        "Interactive Simulator",
                                    )
                                };
                                btn.on_click(cx.listener(|this, _, window, cx| {
                                    this.start_interactive_simulation(window, cx);
                                }))
                            })
                            .child({
                                let debugger_enabled = self.shared.hardware_debugger_enabled.get();
                                let btn = if debugger_enabled {
                                    toolbar_action_button_accent(
                                        cx,
                                        "hardware-debugger",
                                        walking_debug_icon(cx.theme().primary),
                                        "Hardware Debugger (Included in builds)",
                                    )
                                } else {
                                    toolbar_action_button(
                                        cx,
                                        "hardware-debugger",
                                        Icon::default().path("alchitry/icons/debug.svg"),
                                        "Hardware Debugger",
                                    )
                                };
                                btn.on_click(cx.listener(|this, _, window, cx| {
                                    this.open_hardware_debugger(window, cx);
                                }))
                            })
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
                                    load_flash_tooltip,
                                )
                                .disabled(load_flash_disabled)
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
                                            load_ram_tooltip,
                                        )
                                        .disabled(load_ram_disabled)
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
                                    erase_tooltip,
                                )
                                .disabled(erase_disabled)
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

const BOARD_SIM_VIEWBOX: f32 = 24.0;
const BOARD_SIM_STROKE_WIDTH: f32 = 2.0;
const BOARD_SIM_DASH_COUNT: usize = 8;
const BOARD_SIM_DASH_LEN: f32 = 4.6;
const BOARD_SIM_MARCH_STEP: Duration = Duration::from_millis(1600);

/// Maps arc length `s` clockwise along the 16×16 rounded-rect centerline
/// (`x, y ∈ [4, 20]`, corner radius `1.0`) matching `board_sim.svg`'s `24×24` viewBox.
fn board_sim_perimeter_point(s: f32) -> (f32, f32) {
    const STRAIGHT: f32 = 14.0;
    const RADIUS: f32 = 1.0;
    const ARC: f32 = std::f32::consts::FRAC_PI_2 * RADIUS;
    const SIDE: f32 = STRAIGHT + ARC;
    const PERIMETER: f32 = 4.0 * SIDE;

    let s = s.rem_euclid(PERIMETER);
    let q = (s / SIDE).floor().min(3.0) as u32;
    let u = s - q as f32 * SIDE;
    match q {
        0 => {
            if u <= STRAIGHT {
                (5.0 + u, 4.0)
            } else {
                let (sin_a, cos_a) = (-std::f32::consts::FRAC_PI_2 + (u - STRAIGHT)).sin_cos();
                (19.0 + RADIUS * cos_a, 5.0 + RADIUS * sin_a)
            }
        }
        1 => {
            if u <= STRAIGHT {
                (20.0, 5.0 + u)
            } else {
                let (sin_a, cos_a) = (u - STRAIGHT).sin_cos();
                (19.0 + RADIUS * cos_a, 19.0 + RADIUS * sin_a)
            }
        }
        2 => {
            if u <= STRAIGHT {
                (19.0 - u, 20.0)
            } else {
                let (sin_a, cos_a) = (std::f32::consts::FRAC_PI_2 + (u - STRAIGHT)).sin_cos();
                (5.0 + RADIUS * cos_a, 19.0 + RADIUS * sin_a)
            }
        }
        _ => {
            if u <= STRAIGHT {
                (4.0, 19.0 - u)
            } else {
                let (sin_a, cos_a) = (std::f32::consts::PI + (u - STRAIGHT)).sin_cos();
                (5.0 + RADIUS * cos_a, 5.0 + RADIUS * sin_a)
            }
        }
    }
}

/// Renders the Interactive Simulator icon with its perimeter dashes smoothly
/// marching clockwise around the box while a simulation is actively running.
fn marching_board_sim_icon(color: Hsla) -> impl IntoElement {
    div()
        .id("interactive-simulation-running-icon")
        .test_support()
        .size_full()
        .with_animation(
            "interactive-simulation-marching-dashes",
            Animation::new(BOARD_SIM_MARCH_STEP).repeat(),
            move |el, phase| el.child(render_marching_board_sim_canvas(phase, color)),
        )
}

fn render_marching_board_sim_canvas(phase: f32, color: Hsla) -> impl IntoElement {
    const PERIMETER: f32 = 4.0 * (14.0 + std::f32::consts::FRAC_PI_2);
    const PERIOD: f32 = PERIMETER / BOARD_SIM_DASH_COUNT as f32;
    const DASH_SAMPLES: usize = 10;

    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let side = width.min(height);
            if side <= 0.0 {
                return;
            }
            let scale = side / BOARD_SIM_VIEWBOX;
            let origin_x = f32::from(bounds.origin.x) + (width - side) * 0.5;
            let origin_y = f32::from(bounds.origin.y) + (height - side) * 0.5;
            let to_pt =
                |(x, y): (f32, f32)| point(px(origin_x + x * scale), px(origin_y + y * scale));

            // Center play triangle matching `board_sim.svg`: M9.5 7.5 v9 l7.2 -4.5 Z
            let mut play = PathBuilder::fill();
            play.move_to(to_pt((9.5, 7.5)));
            play.line_to(to_pt((9.5, 16.5)));
            play.line_to(to_pt((16.7, 12.0)));
            play.close();
            if let Ok(path) = play.build() {
                window.paint_path(path, color);
            }

            // 8 dashes marching clockwise around the rounded perimeter (batched into 1 stroke).
            let stroke_width = (BOARD_SIM_STROKE_WIDTH * scale).max(1.0);
            let offset = phase * PERIOD;
            let mut builder = PathBuilder::stroke(px(stroke_width)).with_style(PathStyle::Stroke(
                StrokeOptions {
                    line_width: stroke_width,
                    line_cap: LineCap::Butt,
                    line_join: LineJoin::Round,
                    ..Default::default()
                },
            ));
            for i in 0..BOARD_SIM_DASH_COUNT {
                let s0 = i as f32 * PERIOD + offset;
                builder.move_to(to_pt(board_sim_perimeter_point(s0)));
                for step in 1..=DASH_SAMPLES {
                    let s = s0 + BOARD_SIM_DASH_LEN * (step as f32 / DASH_SAMPLES as f32);
                    builder.line_to(to_pt(board_sim_perimeter_point(s)));
                }
            }
            if let Ok(path) = builder.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size_full()
}

struct BugLeg {
    pivot_x: f32,
    pivot_y: f32,
    tip_x: f32,
    tip_y: f32,
    /// `+1.0` for tripod A (FL, MR, RL), `-1.0` for tripod B (FR, ML, RR).
    tripod: f32,
    /// `+1.0` for left-side legs (CW = forward toward NE), `-1.0` for right-side legs (CCW = forward toward NE).
    side: f32,
}

const DEBUG_ICON_VIEWBOX: f32 = 25.0;
const DEBUG_LEG_STROKE_WIDTH: f32 = 2.0;
const DEBUG_WALK_CYCLE: Duration = Duration::from_millis(1600);
const DEBUG_LEG_SWING_RAD: f32 = 18.0 * std::f32::consts::PI / 180.0;

const DEBUG_LEGS: [BugLeg; 6] = [
    BugLeg {
        pivot_x: 11.417,
        pivot_y: 6.50,
        tip_x: 11.417,
        tip_y: 2.926,
        tripod: 1.0,
        side: 1.0,
    },
    BugLeg {
        pivot_x: 9.10,
        pivot_y: 9.10,
        tip_x: 6.468,
        tip_y: 6.461,
        tripod: -1.0,
        side: 1.0,
    },
    BugLeg {
        pivot_x: 6.80,
        pivot_y: 11.411,
        tip_x: 2.932,
        tip_y: 11.411,
        tripod: 1.0,
        side: 1.0,
    },
    BugLeg {
        pivot_x: 18.50,
        pivot_y: 13.582,
        tip_x: 22.074,
        tip_y: 13.582,
        tripod: -1.0,
        side: -1.0,
    },
    BugLeg {
        pivot_x: 15.90,
        pivot_y: 15.90,
        tip_x: 18.538,
        tip_y: 18.532,
        tripod: 1.0,
        side: -1.0,
    },
    BugLeg {
        pivot_x: 13.588,
        pivot_y: 18.20,
        tip_x: 13.588,
        tip_y: 22.068,
        tripod: -1.0,
        side: -1.0,
    },
];

/// Renders the Hardware Debugger bug icon with slowly walking legs in an
/// alternating tripod gait (only mounted when the debugger is enabled).
fn walking_debug_icon(color: Hsla) -> impl IntoElement {
    div()
        .id("hardware-debugger-walking-icon")
        .test_support()
        .size_full()
        .relative()
        .child(
            Icon::default()
                .path("alchitry/icons/debug_body.svg")
                .size_full()
                .text_color(color),
        )
        .child(div().absolute().inset_0().with_animation(
            "hardware-debugger-walking-legs",
            Animation::new(DEBUG_WALK_CYCLE).repeat(),
            move |el, phase| el.child(render_walking_debug_legs(phase, color)),
        ))
}

fn render_walking_debug_legs(phase: f32, color: Hsla) -> impl IntoElement {
    let gait = (phase * std::f32::consts::TAU).sin();
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let side = width.min(height);
            if side <= 0.0 {
                return;
            }
            let scale = side / DEBUG_ICON_VIEWBOX;
            let origin_x = f32::from(bounds.origin.x) + (width - side) * 0.5;
            let origin_y = f32::from(bounds.origin.y) + (height - side) * 0.5;
            let stroke_width = (DEBUG_LEG_STROKE_WIDTH * scale).max(1.0);

            let mut builder = PathBuilder::stroke(px(stroke_width)).with_style(PathStyle::Stroke(
                StrokeOptions {
                    line_width: stroke_width,
                    line_cap: LineCap::Round,
                    ..Default::default()
                },
            ));
            for leg in &DEBUG_LEGS {
                let angle = leg.side * leg.tripod * DEBUG_LEG_SWING_RAD * gait;
                let (sin_a, cos_a) = angle.sin_cos();
                let dx = leg.tip_x - leg.pivot_x;
                let dy = leg.tip_y - leg.pivot_y;
                let tip_x = leg.pivot_x + dx * cos_a - dy * sin_a;
                let tip_y = leg.pivot_y + dx * sin_a + dy * cos_a;

                builder.move_to(point(
                    px(origin_x + leg.pivot_x * scale),
                    px(origin_y + leg.pivot_y * scale),
                ));
                builder.line_to(point(
                    px(origin_x + tip_x * scale),
                    px(origin_y + tip_y * scale),
                ));
            }
            if let Ok(path) = builder.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size_full()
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
    use alchitry_boards::Board;
    use alchitry_interface::UsbBackend;

    use crate::services::{
        board_connections::{BoardSnapshot, ConnectedBoard},
        jobs::LoadTarget,
    };

    use super::{format_main_window_title, load_action_state};

    #[test]
    fn load_action_state_disables_with_clear_reason_until_matching_board_connected() {
        let empty = BoardSnapshot::empty(UsbBackend::LibUsb);
        assert_eq!(
            load_action_state(LoadTarget::Flash, false, None, false, &empty),
            (true, "Load to Flash — Open a project first".to_owned())
        );
        assert_eq!(
            load_action_state(LoadTarget::Ram, true, None, false, &empty),
            (
                true,
                "Load to RAM (Temporary) — Select a target board first".to_owned()
            )
        );
        assert_eq!(
            load_action_state(LoadTarget::Flash, true, Some(Board::Au), true, &empty),
            (
                true,
                "Load to Flash — Wait for the current job to finish".to_owned()
            )
        );
        assert_eq!(
            load_action_state(LoadTarget::Ram, true, Some(Board::Cu), false, &empty),
            (
                true,
                "Load to RAM (Temporary) — Not supported on Alchitry Cu".to_owned()
            )
        );
        assert_eq!(
            load_action_state(LoadTarget::Flash, true, Some(Board::Au), false, &empty),
            (true, "Load to Flash — No Alchitry Au connected".to_owned())
        );

        let wrong_board = BoardSnapshot::from_connected_boards(
            vec![ConnectedBoard::new(Board::CuV2, 0)],
            UsbBackend::LibUsb,
            1,
        );
        assert_eq!(
            load_action_state(LoadTarget::Ram, true, Some(Board::Au), false, &wrong_board),
            (
                true,
                "Load to RAM (Temporary) — No Alchitry Au connected (connected: Alchitry Cu V2)"
                    .to_owned()
            )
        );

        let matching = BoardSnapshot::from_connected_boards(
            vec![
                ConnectedBoard::new(Board::CuV2, 0),
                ConnectedBoard::new(Board::Au, 0),
            ],
            UsbBackend::LibUsb,
            2,
        );
        assert_eq!(
            load_action_state(LoadTarget::Flash, true, Some(Board::Au), false, &matching),
            (false, "Load to Flash".to_owned())
        );
        assert_eq!(
            load_action_state(LoadTarget::Ram, true, Some(Board::Au), false, &matching),
            (false, "Load to RAM (Temporary)".to_owned())
        );
        assert_eq!(
            load_action_state(LoadTarget::Erase, true, Some(Board::Au), false, &matching),
            (false, "Erase Flash".to_owned())
        );

        let scan_err = BoardSnapshot {
            last_error: Some("libusb permission denied".to_owned()),
            scanned: true,
            ..BoardSnapshot::empty(UsbBackend::LibUsb)
        };
        assert_eq!(
            load_action_state(LoadTarget::Flash, true, Some(Board::Au), false, &scan_err),
            (
                true,
                "Load to Flash — USB scan failed: libusb permission denied".to_owned()
            )
        );
    }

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
