//! Probe Setup tab (`debug.json` signal tree, clock/reset pickers, and probe
//! configuration controls) for the Hardware Debugger panel.

use std::collections::{HashMap, HashSet};

use alchitry_project::{DebugProbeSignal, DebugProfileChoice, ResolvedDebugProfile};
use gpui_kit::{
    base::{Disableable as _, StyledExt as _, TestSupportExt as _},
    component::{
        ActiveTheme, Icon, IconName, Selectable as _, Sizable,
        menu::PopupMenuItem,
        resizable::{h_resizable, resizable_panel},
        scroll::{ScrollableElement, ScrollbarAxis},
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    DebuggerViewTab, HardwareDebuggerPanel, SignalTreeWidthTier,
    constraints_cache::{
        build_timing_summary, format_clock_freq_hz, profile_max_probe_bits,
        resolve_selected_clock_freq_hz,
    },
    debugger_toolbar_height,
    signal_tree::{
        ClockCandidate, ResetCandidate, VisibleSignalTreeRow, collect_clock_candidates,
        collect_reset_candidates, collect_signal_widths, count_tree_signals,
        flatten_visible_signal_tree,
    },
};
use crate::{
    ui::{
        BoundsObserver, LabsButtonExt, LabsCheckbox as Checkbox, LabsDropdownMenu,
        MultiSliderOption, SmoothScrollExt, dropdown_button, ghost_button, icon_button,
        labs_tooltip, multi_slider, popup_shadow, primary_button, sash_handle_appearance,
        secondary_button, text_input,
    },
    workspace::actions::BuildProject,
};

const RAM_DEPTH_OPTIONS: &[u32] = &[256, 512, 1024, 2048, 4096, 8192, 16384, 32768];
const FULL_CAPTURE_WARN_BITS: u32 = 128;

impl HardwareDebuggerPanel {
    pub(super) fn render_clock_picker_popover(
        &mut self,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.clock_picker_open || self.active_tab != DebuggerViewTab::ProbeSetup {
            return None;
        }
        let theme = cx.theme().clone();
        let trigger = self.clock_picker_bounds.get();
        let current_clock = self.current_clock_signal();
        let (live_constraints, native_clocks, top_ports, has_native_constraint_files) =
            self.live_constraints();
        let last_build = self.shared.last_build.borrow();
        let build_timing = build_timing_summary(last_build.as_ref());
        let query = self.clock_search_query.trim().to_ascii_lowercase();
        let clock_candidates = self
            .cached_signal_tree
            .as_ref()
            .map(collect_clock_candidates)
            .unwrap_or_default();
        let filtered: Vec<&ClockCandidate> = clock_candidates
            .iter()
            .filter(|c| query.is_empty() || c.full_path.to_ascii_lowercase().contains(&query))
            .collect();
        let detected: Vec<&ClockCandidate> = filtered
            .iter()
            .copied()
            .filter(|c| c.likely_clock)
            .collect();
        let others: Vec<&ClockCandidate> = filtered
            .iter()
            .copied()
            .filter(|c| !c.likely_clock)
            .collect();

        let hover_bg = theme.muted.alpha(0.45);
        let mut list = div().flex().flex_col().gap_0p5().p_1().w_full();
        let mut opt_idx = 0usize;

        for (title, items) in [
            ("Detected Clocks", &detected),
            ("Other 1-bit Design Signals", &others),
        ] {
            if items.is_empty() {
                continue;
            }
            list = list.child(
                div()
                    .px_2()
                    .pt_1p5()
                    .pb_0p5()
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.muted_foreground)
                    .child(title),
            );
            for cand in items {
                let idx = opt_idx;
                opt_idx += 1;
                let active = cand.full_path == current_clock;
                let path = cand.full_path.clone();
                let kind_label = cand.kind_label;
                let cand_freq = resolve_selected_clock_freq_hz(
                    &cand.full_path,
                    live_constraints.as_ref().as_ref(),
                    native_clocks.as_slice(),
                    top_ports.as_ref().as_ref(),
                    has_native_constraint_files,
                    build_timing,
                );
                let row_tooltip = match cand_freq {
                    Some(hz) => format!("{} ({})", cand.full_path, format_clock_freq_hz(hz)),
                    None => format!(
                        "{} — timing unknown (not constrained in .acf/.xdc/.sdc or last build timing report)",
                        cand.full_path
                    ),
                };
                let timing_badge: AnyElement = match cand_freq {
                    Some(hz) => div()
                        .id(("dbg-clock-option-freq", idx))
                        .test_support()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(theme.muted.alpha(0.45))
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .whitespace_nowrap()
                        .text_color(theme.muted_foreground)
                        .child(format_clock_freq_hz(hz))
                        .into_any_element(),
                    None => div()
                        .id(("dbg-clock-option-unknown", idx))
                        .test_support()
                        .flex()
                        .items_center()
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .xsmall()
                                .text_color(theme.warning),
                        )
                        .into_any_element(),
                };
                list = list.child(
                    div()
                        .id(("dbg-clock-option", idx))
                        .test_support()
                        .w_full()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .tooltip(move |window, cx| labs_tooltip(row_tooltip.clone(), window, cx))
                        .when(active, |el| {
                            el.bg(theme.primary.alpha(0.16))
                                .text_color(theme.primary)
                                .font_semibold()
                        })
                        .when(!active, |el| {
                            el.text_color(theme.popover_foreground)
                                .hover(move |row| row.bg(hover_bg))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_clock_signal(path.clone(), cx);
                            this.clock_picker_open = false;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .min_w_0()
                                .truncate()
                                .child(cand.full_path.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .flex_shrink_0()
                                .child(timing_badge)
                                .child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(theme.background)
                                        .border_1()
                                        .border_color(theme.border)
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .flex_shrink_0()
                                        .child(kind_label),
                                ),
                        ),
                );
            }
        }
        drop(last_build);

        if opt_idx == 0 {
            list = list.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("No matching 1-bit signals"),
            );
        }

        let card = div()
            .id("dbg-clock-popover")
            .test_support()
            .w(px(320.))
            .occlude()
            .flex()
            .flex_col()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius)
            .shadow(popup_shadow(theme.is_dark()))
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                if !trigger.contains(&event.position) {
                    this.clock_picker_open = false;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .p_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(text_input(&self.clock_search_input).id("dbg-clock-search")),
            )
            .child(
                div()
                    .relative()
                    .max_h(px(240.))
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("dbg-clock-options-scroll")
                            .max_h(px(240.))
                            .w_full()
                            .overflow_y_scroll()
                            .child(list)
                            .smooth_scroll(&self.clock_picker_scroll),
                    )
                    .vertical_scrollbar(self.clock_picker_scroll.scroll_handle()),
            );

        Some(
            deferred(
                anchored()
                    .attach(trigger, Anchor::BottomLeft)
                    .anchor(Anchor::TopLeft)
                    .child(div().pt_1().child(card)),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    pub(super) fn render_probe_setup_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.refresh_project_signal_tree();
        let theme = cx.theme().clone();
        let project_info = self.current_project_info();
        let project_board = project_info.as_ref().and_then(|(_, b)| *b);
        let resolved_profile = project_board
            .map(|b| self.config.profile.resolve_for_board(b))
            .unwrap_or_else(|| match self.config.profile {
                DebugProfileChoice::Simple => ResolvedDebugProfile::Simple,
                DebugProfileChoice::Full => ResolvedDebugProfile::Full,
                DebugProfileChoice::Auto | DebugProfileChoice::Balanced => {
                    ResolvedDebugProfile::Balanced
                }
            });
        let auto_profile_for_board = project_board
            .map(|b| DebugProfileChoice::Auto.resolve_for_board(b))
            .unwrap_or(ResolvedDebugProfile::Balanced);
        let max_bits = profile_max_probe_bits(resolved_profile);

        // Build width lookup from design hierarchy so Selected Probes shows resolved bit widths.
        let mut width_map: HashMap<String, u32> = HashMap::new();
        if let Some(root) = self.cached_signal_tree.as_ref() {
            collect_signal_widths(root, &mut width_map);
        }

        let selected_signals: Vec<DebugProbeSignal> = self
            .config
            .domains
            .first()
            .map(|d| d.signals.clone())
            .unwrap_or_default();
        let selected_paths: HashSet<String> =
            selected_signals.iter().map(|s| s.path.clone()).collect();

        let mut has_unknown_width = false;
        let total_selected_bits: u32 = selected_signals
            .iter()
            .map(
                |sig| match sig.width.or_else(|| width_map.get(&sig.path).copied()) {
                    Some(w) => w,
                    None => {
                        has_unknown_width = true;
                        0
                    }
                },
            )
            .sum();
        let exceeds_cap = total_selected_bits > max_bits;
        let full_capture_warn = resolved_profile == ResolvedDebugProfile::Full
            && !exceeds_cap
            && total_selected_bits > FULL_CAPTURE_WARN_BITS;

        let filter_lower = self.signal_filter.trim().to_ascii_lowercase();
        let mut visible_tree_rows = Vec::new();
        let total_project_signals = self
            .cached_signal_tree
            .as_ref()
            .map_or(0, count_tree_signals);
        if let Some(root) = self.cached_signal_tree.as_ref() {
            flatten_visible_signal_tree(
                root,
                0,
                &filter_lower,
                &self.expanded_tree_nodes,
                &selected_paths,
                &mut visible_tree_rows,
            );
        }

        // 1. Rich searchable Clock picker button (popover anchored below)
        let current_clock = self.current_clock_signal();
        let selected_clock_freq_hz = if project_info.is_some() && !current_clock.is_empty() {
            self.resolve_clock_freq_hz(&current_clock)
        } else {
            None
        };
        let clock_timing_unknown =
            project_info.is_some() && !current_clock.is_empty() && selected_clock_freq_hz.is_none();
        let clock_label = if current_clock.is_empty() {
            "Select clock…".to_owned()
        } else {
            format!("Clk: {current_clock}")
        };
        let clock_tooltip = match selected_clock_freq_hz {
            Some(hz) => format!(
                "Capture clock: {current_clock} ({}) — click to select from 1-bit design signals",
                format_clock_freq_hz(hz)
            ),
            None if clock_timing_unknown => format!(
                "Capture clock: {current_clock} (timing unknown) — constrain in .acf/.xdc/.sdc or build to detect PLL/generated clocks"
            ),
            None => "Select capture clock from 1-bit signals in the design".to_owned(),
        };
        let clock_disabled = project_info.is_none();
        let clock_bounds = self.clock_picker_bounds.clone();
        let clock_picker = div()
            .relative()
            .flex_shrink_0()
            .child(BoundsObserver::new(move |bounds| {
                clock_bounds.set(bounds);
            }))
            .child(
                dropdown_button("dbg-clock-picker", clock_label, cx)
                    .flex_shrink_0()
                    .when(clock_timing_unknown, |btn| {
                        btn.icon(Icon::new(IconName::TriangleAlert).text_color(theme.warning))
                    })
                    .selected(self.clock_picker_open)
                    .disabled_flat(clock_disabled)
                    .tooltip(clock_tooltip)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.clock_picker_open = !this.clock_picker_open;
                        if this.clock_picker_open {
                            this.clock_search_query.clear();
                            this.clock_search_input.update(cx, |input, cx| {
                                input.set_value("", window, cx);
                            });
                            let handle = this.clock_search_input.read(cx).focus_handle(cx);
                            window.focus(&handle, cx);
                        }
                        cx.notify();
                    })),
            );

        // 2. Optional Reset signal selector dropdown (`DebugProbeDomain.reset`)
        let current_reset = self.current_reset_signal();
        let reset_label = match current_reset.as_deref() {
            Some(rst) => format!("Rst: {rst}"),
            None => "Rst: None".to_owned(),
        };
        let reset_tooltip = match current_reset.as_deref() {
            Some(rst) => format!(
                "Active-high capture domain reset: {rst} — click to change or clear (None uses auto reset)"
            ),
            None => {
                "Optional active-high capture domain reset signal (use conditioned rst, not raw active-low rst_n; None runs without tapping a reset)"
                    .to_owned()
            }
        };
        let reset_candidates = self
            .cached_signal_tree
            .as_ref()
            .map(collect_reset_candidates)
            .unwrap_or_default();
        let current_reset_for_menu = current_reset.clone();
        let panel_for_reset = cx.entity();
        let reset_picker = dropdown_button("dbg-reset-picker", reset_label, cx)
            .small()
            .flex_shrink_0()
            .disabled_flat(clock_disabled)
            .tooltip(reset_tooltip)
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu.max_h(px(320.0)).scrollable(true);
                let panel_clear = panel_for_reset.clone();
                menu = menu.item(
                    PopupMenuItem::new("None (auto)")
                        .checked(current_reset_for_menu.is_none())
                        .on_click(move |_, _, cx| {
                            panel_clear.update(cx, |this, cx| {
                                this.set_reset_signal(None, cx);
                            });
                        }),
                );

                let detected: Vec<&ResetCandidate> =
                    reset_candidates.iter().filter(|c| c.likely_reset).collect();
                let others: Vec<&ResetCandidate> = reset_candidates
                    .iter()
                    .filter(|c| !c.likely_reset)
                    .collect();

                if !detected.is_empty() {
                    menu = menu
                        .separator()
                        .item(PopupMenuItem::new("Detected Resets (active-high)").disabled(true));
                    for cand in detected {
                        let panel = panel_for_reset.clone();
                        let path = cand.full_path.clone();
                        let is_selected = current_reset_for_menu.as_deref() == Some(path.as_str());
                        menu = menu.item(
                            PopupMenuItem::new(format!(
                                "{}  ({})",
                                cand.full_path, cand.kind_label
                            ))
                            .checked(is_selected)
                            .on_click(move |_, _, cx| {
                                panel.update(cx, |this, cx| {
                                    this.set_reset_signal(Some(path.clone()), cx);
                                });
                            }),
                        );
                    }
                }

                if !others.is_empty() {
                    menu = menu
                        .separator()
                        .item(PopupMenuItem::new("Other 1-bit Signals").disabled(true));
                    for cand in others {
                        let panel = panel_for_reset.clone();
                        let path = cand.full_path.clone();
                        let is_selected = current_reset_for_menu.as_deref() == Some(path.as_str());
                        menu = menu.item(
                            PopupMenuItem::new(format!(
                                "{}  ({})",
                                cand.full_path, cand.kind_label
                            ))
                            .checked(is_selected)
                            .on_click(move |_, _, cx| {
                                panel.update(cx, |this, cx| {
                                    this.set_reset_signal(Some(path.clone()), cx);
                                });
                            }),
                        );
                    }
                }

                menu
            });

        // 3. RAM Depth single-select dropdown (NOT a multi-slider)
        let current_ram_depth = self.config.ram_depth;
        let panel_for_depth = cx.entity();
        let ram_depth_picker = dropdown_button(
            "dbg-ram-depth-picker",
            format!("RAM: {current_ram_depth}"),
            cx,
        )
        .flex_shrink_0()
        .tooltip("Capture buffer depth in BRAM words")
        .dropdown_menu(move |mut menu, _, _| {
            for &depth in RAM_DEPTH_OPTIONS {
                let panel = panel_for_depth.clone();
                menu = menu.item(
                    PopupMenuItem::new(format!("{depth} words"))
                        .checked(depth == current_ram_depth)
                        .on_click(move |_, _, cx| {
                            panel.update(cx, |this, cx| {
                                if this.config.ram_depth != depth {
                                    this.config.ram_depth = depth;
                                    this.save_debug_config(cx);
                                }
                            });
                        }),
                );
            }
            menu
        });

        // 4. Profile MultiSlider with tradeoff tooltips (Auto tooltip shows board resolution)
        let auto_tooltip = match project_board {
            Some(b) => format!(
                "Automatically picks the best profile for {} (resolves to {:?}). Cu → Simple, Au → Balanced, Au+/Pt → Full.",
                b.name(),
                auto_profile_for_board
            ),
            None => "Automatically picks the best profile for the project board (Cu → Simple, Au → Balanced, Au+/Pt → Full).".to_owned(),
        };
        let panel_for_profile = cx.weak_entity();
        let profile_slider = multi_slider(
            "dbg-prof-slider",
            vec![
                MultiSliderOption::new(DebugProfileChoice::Auto, "Auto", "dbg-prof-auto")
                    .tooltip(auto_tooltip),
                MultiSliderOption::new(DebugProfileChoice::Simple, "Simple", "dbg-prof-simple")
                    .tooltip("Lowest LUT usage. Fixed BRAM depth, up to 255 probe bits, basic triggers. No runtime signal masking or RLE. Best for tight iCE40 / Cu designs."),
                MultiSliderOption::new(
                    DebugProfileChoice::Balanced,
                    "Balanced",
                    "dbg-prof-balanced",
                )
                .tooltip("Moderate LUT usage. Up to 128 probe bits with runtime signal masking (power-of-2 depth boost) and RLE compression. Ideal for Artix-7 Au (35T)."),
                MultiSliderOption::new(DebugProfileChoice::Full, "Full", "dbg-prof-full")
                    .tooltip("Highest LUT usage. Up to 256 probe bits (128 active per capture), bit-exact packing, paged RLE + delta compression, and advanced triggers. Ideal for Au+ / Pt V2."),
            ],
            self.config.profile,
            window,
            cx,
            move |choice, _window, cx| {
                let _ = panel_for_profile.update(cx, |this, cx| {
                    if this.config.profile != choice {
                        this.config.profile = choice;
                        this.save_debug_config(cx);
                    }
                });
            },
        );

        let build_disabled = project_info.is_none()
            || !self.config.enabled
            || selected_signals.is_empty()
            || exceeds_cap;

        let leading_controls =
            self.render_toolbar_leading_controls(project_info.is_some(), window, cx);
        let setup_toolbar_content = div()
            .flex_none()
            .min_w_full()
            .h_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_1p5()
            .pr_2()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(clock_picker)
                    .child(ram_depth_picker)
                    .child(profile_slider),
            )
            .child(
                primary_button("dbg-build-project", "Build", cx)
                    .flex_shrink_0()
                    .disabled_flat(build_disabled)
                    .icon(Icon::default().path("alchitry/icons/build.svg"))
                    .on_click(cx.listener(|_, _, window, cx| {
                        window.dispatch_action(Box::new(BuildProject), cx);
                    })),
            );
        let config_bar = div()
            .id("hardware-debugger-toolbar")
            .test_support()
            .relative()
            .w_full()
            .h(debugger_toolbar_height(window))
            .flex_none()
            .flex()
            .flex_row()
            .overflow_hidden()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .font_family(theme.font_family.clone())
            .child(leading_controls)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("dbg-setup-toolbar-scroll")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_row()
                            .overflow_x_scroll()
                            .restrict_scroll_to_axis()
                            .child(setup_toolbar_content)
                            .smooth_scroll(&self.setup_toolbar_scroll)
                            .map_vertical_wheel_to_horizontal(),
                    )
                    .horizontal_scrollbar(self.setup_toolbar_scroll.scroll_handle()),
            );

        let clock_timing_warning_banner = clock_timing_unknown.then(|| {
            div()
                .id("dbg-setup-clock-freq-warning")
                .test_support()
                .flex_none()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .bg(theme.warning.alpha(0.14))
                .border_b_1()
                .border_color(theme.warning.alpha(0.35))
                .child(
                    Icon::new(IconName::TriangleAlert)
                        .xsmall()
                        .flex_shrink_0()
                        .text_color(theme.warning),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .text_xs()
                        .text_color(theme.warning)
                        .child(format!(
                            "Clock timing for '{current_clock}' is unknown — constrain it in .acf/.xdc/.sdc (or build to detect PLL/generated clocks), otherwise captures will display in cycles."
                        )),
                )
        });

        let error_banner = self.config_error.clone().map(|msg| {
            div()
                .flex_none()
                .px_3()
                .py_1p5()
                .border_b_1()
                .border_color(theme.danger.alpha(0.35))
                .bg(theme.danger.alpha(0.12))
                .text_xs()
                .text_color(theme.danger)
                .child(msg)
        });

        // Left Pane: Project Signals Tree
        let has_expanded = !self.expanded_tree_nodes.is_empty() && filter_lower.is_empty();
        let width_tier = self.signal_tree_width_tier.get();
        let mut tree_rows = if visible_tree_rows.is_empty() {
            div().flex().flex_col().gap_0p5().p_2().w_full()
        } else {
            div()
                .flex_none()
                .min_w_full()
                .flex()
                .flex_col()
                .gap_0p5()
                .p_2()
        };
        let selected_clock = self.current_clock_signal();
        let selected_reset = current_reset.clone();

        if visible_tree_rows.is_empty() {
            tree_rows = tree_rows.child(
                div()
                    .p_4()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(if project_info.is_none() {
                        "Open a project to browse signals."
                    } else {
                        "No matching signals in the current design hierarchy."
                    }),
            );
        } else {
            let hover_bg = theme.muted.alpha(0.35);
            let mut node_idx = 0usize;
            let mut sig_idx = 0usize;
            for row in visible_tree_rows {
                match row {
                    VisibleSignalTreeRow::Module {
                        node_id,
                        instance_label,
                        module_name,
                        depth,
                        expanded,
                        signal_count,
                        child_count,
                        probed_count,
                        unsupported_reason,
                    } => {
                        let idx = node_idx;
                        node_idx += 1;
                        let toggle_id = node_id.clone();
                        let has_distinct_type =
                            !module_name.is_empty() && instance_label != module_name;
                        let show_type =
                            has_distinct_type && !matches!(width_tier, SignalTreeWidthTier::Narrow);
                        let show_summary = matches!(width_tier, SignalTreeWidthTier::Full);
                        let summary = match (signal_count, child_count) {
                            (s, 0) => format!("{s} sig"),
                            (0, c) => format!("{c} inst"),
                            (s, c) => format!("{s} sig · {c} inst"),
                        };
                        let row_tooltip = if let Some(reason) = unsupported_reason {
                            Some(reason.to_owned())
                        } else if !show_summary || (has_distinct_type && !show_type) {
                            let header = if has_distinct_type {
                                format!("{instance_label} : {module_name}")
                            } else {
                                instance_label.clone()
                            };
                            Some(format!("{header} · {summary}"))
                        } else {
                            None
                        };
                        let show_right =
                            probed_count > 0 || unsupported_reason.is_some() || show_summary;
                        let mut module_row = div()
                            .id(("dbg-tree-node", idx))
                            .test_support()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .pl(px(depth as f32 * 16.0 + 4.0))
                            .pr_2()
                            .py_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(move |el| el.bg(hover_bg))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_tree_node_expanded(&toggle_id, cx);
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .flex_shrink_0()
                                    .child(
                                        Icon::new(if expanded {
                                            IconName::ChevronDown
                                        } else {
                                            IconName::ChevronRight
                                        })
                                        .xsmall()
                                        .flex_shrink_0()
                                        .text_color(theme.muted_foreground),
                                    )
                                    .child(
                                        div()
                                            .font_family(theme.mono_font_family.clone())
                                            .text_xs()
                                            .font_semibold()
                                            .whitespace_nowrap()
                                            .text_color(if unsupported_reason.is_some() {
                                                theme.muted_foreground
                                            } else {
                                                theme.foreground
                                            })
                                            .child(instance_label),
                                    )
                                    .when(show_type, |el| {
                                        el.child(
                                            div()
                                                .font_family(theme.mono_font_family.clone())
                                                .text_xs()
                                                .whitespace_nowrap()
                                                .text_color(theme.muted_foreground)
                                                .child(format!(": {module_name}")),
                                        )
                                    }),
                            )
                            .when(show_right, |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .flex_shrink_0()
                                        .when(unsupported_reason.is_some(), |el| {
                                            el.child(
                                                div()
                                                    .px_1p5()
                                                    .rounded_sm()
                                                    .bg(theme.warning.alpha(0.14))
                                                    .text_xs()
                                                    .whitespace_nowrap()
                                                    .text_color(theme.warning)
                                                    .child("unsupported"),
                                            )
                                        })
                                        .when(probed_count > 0, |el| {
                                            el.child(
                                                div()
                                                    .px_1p5()
                                                    .rounded_sm()
                                                    .bg(theme.primary.alpha(0.16))
                                                    .text_xs()
                                                    .font_semibold()
                                                    .whitespace_nowrap()
                                                    .text_color(theme.primary)
                                                    .child(format!("{probed_count} probed")),
                                            )
                                        })
                                        .when(show_summary, |el| {
                                            el.child(
                                                div()
                                                    .text_xs()
                                                    .whitespace_nowrap()
                                                    .text_color(theme.muted_foreground)
                                                    .child(summary),
                                            )
                                        }),
                                )
                            });
                        if let Some(tip) = row_tooltip {
                            module_row = module_row
                                .tooltip(move |window, cx| labs_tooltip(tip.clone(), window, cx));
                        }
                        tree_rows = tree_rows.child(module_row);
                    }
                    VisibleSignalTreeRow::Signal {
                        local_name,
                        full_path,
                        kind_label,
                        width_hint,
                        depth,
                        checked,
                        unsupported_reason,
                    } => {
                        let idx = sig_idx;
                        sig_idx += 1;
                        let is_clock = full_path == selected_clock;
                        let is_reset = selected_reset.as_deref() == Some(full_path.as_str());
                        let is_disabled = unsupported_reason.is_some() && !checked;
                        let check_path = full_path.clone();
                        let row_path = full_path;
                        let mut signal_row = div()
                            .id(("dbg-signal-row", idx))
                            .test_support()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .pl(px(depth as f32 * 16.0 + 20.0))
                            .pr_2()
                            .py_0p5()
                            .rounded_sm()
                            .when(is_disabled, |el| el.opacity(0.55))
                            .when(!is_disabled, |el| {
                                el.cursor_pointer()
                                    .hover(move |el| el.bg(hover_bg))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.set_probe_signal_selected(&row_path, !checked, cx);
                                    }))
                            })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .flex_shrink_0()
                                    .child(
                                        Checkbox::new(("dbg-signal-check", idx))
                                            .checked(checked)
                                            .disabled(is_disabled)
                                            .accessibility_label(format!(
                                                "Probe signal {check_path}"
                                            ))
                                            .on_click(cx.listener(
                                                move |this, next_checked: &bool, _, cx| {
                                                    cx.stop_propagation();
                                                    if !is_disabled || !*next_checked {
                                                        this.set_probe_signal_selected(
                                                            &check_path,
                                                            *next_checked,
                                                            cx,
                                                        );
                                                    }
                                                },
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .flex_shrink_0()
                                            .font_family(theme.mono_font_family.clone())
                                            .text_xs()
                                            .child(
                                                div()
                                                    .whitespace_nowrap()
                                                    .text_color(if unsupported_reason.is_some() {
                                                        theme.muted_foreground
                                                    } else if checked {
                                                        theme.primary
                                                    } else {
                                                        theme.foreground
                                                    })
                                                    .child(local_name),
                                            )
                                            .children(width_hint.map(|w| {
                                                div()
                                                    .whitespace_nowrap()
                                                    .text_color(theme.muted_foreground)
                                                    .child(w)
                                            })),
                                    )
                                    .when(is_clock, |el| {
                                        let badge_color = if clock_timing_unknown {
                                            theme.warning
                                        } else {
                                            theme.primary
                                        };
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .px_1()
                                                .rounded_sm()
                                                .bg(badge_color.alpha(0.14))
                                                .text_xs()
                                                .whitespace_nowrap()
                                                .text_color(badge_color)
                                                .child("clock"),
                                        )
                                    })
                                    .when(is_reset, |el| {
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .px_1()
                                                .rounded_sm()
                                                .bg(theme.info.alpha(0.14))
                                                .text_xs()
                                                .whitespace_nowrap()
                                                .text_color(theme.info)
                                                .child("reset"),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .px_1()
                                    .rounded_sm()
                                    .bg(theme.muted.alpha(0.55))
                                    .text_xs()
                                    .whitespace_nowrap()
                                    .text_color(theme.muted_foreground)
                                    .flex_shrink_0()
                                    .child(kind_label),
                            );
                        if let Some(reason) = unsupported_reason {
                            signal_row = signal_row.tooltip(move |window, cx| {
                                labs_tooltip(reason.to_owned(), window, cx)
                            });
                        }
                        tree_rows = tree_rows.child(signal_row);
                    }
                }
            }
        }

        let panel_for_tree_resize = cx.entity().downgrade();
        let tree_width_tier_cell = self.signal_tree_width_tier.clone();
        let tree_width_observer = canvas(
            move |bounds, window, cx| {
                let width_px = f32::from(bounds.size.width);
                let rem_px = f32::from(window.rem_size()).max(12.0);
                if width_px > 1.0 {
                    let next_tier = SignalTreeWidthTier::from_rems(width_px / rem_px);
                    if tree_width_tier_cell.get() != next_tier {
                        tree_width_tier_cell.set(next_tier);
                        let panel = panel_for_tree_resize.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = panel.update(cx, |_, cx| cx.notify());
                        });
                    }
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();

        let left_pane =
            div()
                .id("dbg-setup-signals-pane")
                .test_support()
                .size_full()
                .flex()
                .flex_col()
                .min_h_0()
                .overflow_hidden()
                .child(
                    div()
                        .flex_none()
                        .min_h(window.rem_size() * 2.75)
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .py_1p5()
                        .border_b_1()
                        .border_color(theme.border)
                        .bg(theme.secondary.alpha(0.2))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .min_w_0()
                                .child(
                                    div().text_xs().font_semibold().whitespace_nowrap().child(
                                        format!("Project Signals ({total_project_signals})"),
                                    ),
                                )
                                .when(has_expanded, |el| {
                                    el.child(
                                        ghost_button("dbg-tree-collapse-all", "Collapse All")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.expanded_tree_nodes.clear();
                                                cx.notify();
                                            })),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(120.))
                                .max_w(px(200.))
                                .child(text_input(&self.signal_filter_input)),
                        ),
                )
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_hidden()
                        .child(tree_width_observer)
                        .child(
                            div()
                                .id("dbg-signal-tree-scroll")
                                .size_full()
                                .flex()
                                .flex_row()
                                .items_start()
                                .overflow_scroll()
                                .child(tree_rows)
                                .smooth_scroll(&self.signal_tree_scroll),
                        )
                        .scrollbar(self.signal_tree_scroll.scroll_handle(), ScrollbarAxis::Both),
                );

        // Right Pane: Selected Probes (no radix here — moved to Capture!)
        let mut selected_rows = div().flex().flex_col().gap_1().p_2().w_full();
        if selected_signals.is_empty() {
            selected_rows = selected_rows.child(
                div()
                    .p_4()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("Check signals in Project Signals or enter a probe expression above (e.g. mem[0], pkt.hdr, bus[7:0], bus[0 +: 4])."),
            );
        } else {
            for (idx, sig) in selected_signals.iter().enumerate() {
                let width_label = match sig.width.or_else(|| width_map.get(&sig.path).copied()) {
                    Some(w) => format!("[{w}b]"),
                    None => "[?b]".to_owned(),
                };
                selected_rows = selected_rows.child(
                    div()
                        .id(("dbg-selected-probe", idx))
                        .test_support()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2p5()
                        .py_1()
                        .rounded_sm()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.secondary.alpha(0.28))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_xs()
                                        .text_color(theme.foreground)
                                        .min_w_0()
                                        .truncate()
                                        .child(sig.path.clone()),
                                )
                                .child(
                                    div()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .flex_shrink_0()
                                        .child(width_label),
                                ),
                        )
                        .child(
                            icon_button(
                                ("dbg-cfg-remove", idx),
                                Icon::default().path("alchitry/icons/close.svg"),
                                "Remove Probe",
                            )
                            .small()
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.remove_probe_signal(idx, cx);
                                },
                            )),
                        ),
                );
            }
        }

        let limit_notice = if exceeds_cap {
            Some(
                div()
                    .id("dbg-probe-limit-error")
                    .test_support()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(theme.danger.alpha(0.14))
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.danger)
                    .child(format!("Exceeds {max_bits}b {resolved_profile:?} limit")),
            )
        } else if full_capture_warn {
            Some(
                div()
                    .id("dbg-probe-limit-warning")
                    .test_support()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(theme.warning.alpha(0.16))
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.warning)
                    .child("Max 128b active per capture"),
            )
        } else {
            None
        };

        let manual_add_disabled =
            project_info.is_none() || self.manual_probe_expr.trim().is_empty();
        let right_pane = div()
            .id("dbg-setup-selected-pane")
            .test_support()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .overflow_hidden()
            .child(
                div()
                    .flex_none()
                    .min_h(window.rem_size() * 2.75)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1p5()
                    .border_b_1()
                    .border_color(theme.border)
                    .bg(theme.secondary.alpha(0.2))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(div().text_xs().font_semibold().child("Selected Probes"))
                            .child(
                                div()
                                    .id("dbg-selected-summary")
                                    .test_support()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(if has_unknown_width {
                                        format!(
                                            "({})[{total_selected_bits}+b]",
                                            selected_signals.len()
                                        )
                                    } else {
                                        format!(
                                            "({})[{total_selected_bits}b]",
                                            selected_signals.len()
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .children(limit_notice)
                            .when(!selected_signals.is_empty(), |el| {
                                el.child(ghost_button("dbg-clear-probes", "Clear").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.clear_all_probes(cx);
                                    }),
                                ))
                            }),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2p5()
                    .py_1p5()
                    .border_b_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .child(reset_picker)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(text_input(&self.manual_probe_input)),
                    )
                    .child(
                        secondary_button("dbg-add-manual-probe", "Add", cx)
                            .small()
                            .disabled_flat(manual_add_disabled)
                            .tooltip("Add a hierarchical signal or SV slice/member expression (e.g. mem[0], pkt.hdr, bus[7:0], bus[0 +: 4])")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit_manual_probe_expr(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("dbg-selected-probes-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .child(selected_rows)
                            .smooth_scroll(&self.selected_probes_scroll),
                    )
                    .vertical_scrollbar(self.selected_probes_scroll.scroll_handle()),
            );

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(config_bar)
            .children(clock_timing_warning_banner)
            .children(error_banner)
            .child(
                div().flex_1().min_h_0().w_full().overflow_hidden().child(
                    h_resizable("dbg-setup-split")
                        .with_state(&self.setup_split_state)
                        .with_handle_appearance(sash_handle_appearance())
                        .child(
                            resizable_panel()
                                .size(px(460.0))
                                .size_range(px(240.0)..px(1200.0))
                                .child(left_pane),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(240.0)..Pixels::MAX)
                                .child(right_pane),
                        ),
                ),
            )
            .into_any_element()
    }
}
