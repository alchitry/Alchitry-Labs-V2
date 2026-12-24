pub(crate) mod layout;
pub(crate) mod model;

use std::{cell::Cell, rc::Rc};

use alchitry_boards::{Board, BoardSide};
use alchitry_diagnostics::FileId;
use alchitry_project::constraints::PortDirection;
use gpui_kit::{
    base::TestSupportExt,
    component::{
        ActiveTheme, Sizable,
        button::{Button, ButtonVariants},
        dock::{BasePanel, Panel, PanelControl, PanelEvent, TabGroup},
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu, PopupMenuItem},
        resizable::{ResizableState, h_resizable, resizable_panel},
        scroll::ScrollableElement,
        tooltip::Tooltip,
    },
    prelude::FluentBuilder as _,
    *,
};
use text_size::TextRange;

use crate::{
    panels::board_simulation::geometry::BoardVisualSpec,
    theme::embedded_asset_bytes,
    ui::{
        SmoothScrollExt, SmoothScrollHandle, card, fading_tab_close_button, sash_handle_appearance,
        svg_image::{SvgSource, svg_image},
        tab_close_button,
    },
    workspace::{SharedWorkspace, WorkspaceShell},
};

use layout::{ConnectorRow, PhysicalPinSlot, PinPillStyle};
use model::{
    BoardBankGroup, PhysicalPinEntry, PinAssignment, PinBankKind, PinFilter, PinPlannerSnapshot,
    PinStatus, PortRow, PortRowStatus, assign_pin_in_acf, build_pin_planner_snapshot,
    collect_acf_files, default_standard_for_board, unassign_pin_in_acf,
};

pub(crate) struct PinPlannerPanel {
    focus_handle: FocusHandle,
    shared: SharedWorkspace,
    shell: WeakEntity<WorkspaceShell>,
    tab_group: Option<WeakEntity<TabGroup>>,
    pub(crate) title_hovered: Rc<Cell<bool>>,
    split_state: Entity<ResizableState>,
    search_input: Entity<InputState>,
    _search_subscription: Subscription,
    map_scroll: SmoothScrollHandle,
    table_scroll: SmoothScrollHandle,
    pub(crate) filter: PinFilter,
    pub(crate) selected_pin: Option<String>,
    pub(crate) selected_signal: Option<String>,
    pub(crate) pending_assign_signal: Option<String>,
    pub(crate) converter_index: usize,
    show_ddr_pins: bool,
    status_notice: Option<String>,
}

impl EventEmitter<PanelEvent> for PinPlannerPanel {}

impl Focusable for PinPlannerPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for PinPlannerPanel {
    fn panel_name(&self) -> &'static str {
        "PinPlannerPanel"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }

    fn on_added_to(&mut self, group: WeakEntity<TabGroup>, _: &mut Window, _: &mut Context<Self>) {
        self.tab_group = Some(group);
    }
}

impl Panel for PinPlannerPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let snap = self.snapshot();
        let entity_id = cx.entity_id();
        let close_visible = self.title_hovered.get();
        let shell = self.shell.clone();

        let dot_color = if snap.conflict_pin_count > 0 || snap.invalid_pin_count > 0 {
            Some(theme.danger)
        } else if snap.unassigned_port_count > 0 {
            Some(theme.warning)
        } else if snap.board.is_some() && snap.assigned_pin_count > 0 {
            Some(theme.success)
        } else {
            None
        };

        div()
            .id("pin-planner-tab-title")
            .flex()
            .items_center()
            .gap(rems(0.45))
            .children(dot_color.map(|color| {
                div()
                    .w(px(7.0))
                    .h(px(7.0))
                    .rounded_full()
                    .bg(color)
                    .into_any_element()
            }))
            .child("Pin Planner")
            .child(fading_tab_close_button(
                ("pin-planner-tab-close-fade", entity_id.as_u64()),
                close_visible,
                tab_close_button(("close-pin-planner-tab", entity_id.as_u64()), cx).on_click(
                    cx.listener(move |_, _, window, cx| {
                        cx.stop_propagation();
                        let shell = shell.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                shell.close_pin_planner_panel(entity_id, window, cx);
                            });
                        });
                    }),
                ),
            ))
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }
}

impl PinPlannerPanel {
    pub(crate) fn new(
        shared: SharedWorkspace,
        shell: WeakEntity<WorkspaceShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let split_state = cx.new(|_| ResizableState::default());
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter ports, pins, files…"));
        let search_subscription =
            cx.subscribe_in(&search_input, window, |_, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            });
        Self {
            focus_handle: cx.focus_handle(),
            shared,
            shell,
            tab_group: None,
            title_hovered: Rc::new(Cell::new(false)),
            split_state,
            search_input,
            _search_subscription: search_subscription,
            map_scroll: SmoothScrollHandle::default(),
            table_scroll: SmoothScrollHandle::default(),
            filter: PinFilter::All,
            selected_pin: None,
            selected_signal: None,
            pending_assign_signal: None,
            converter_index: 0,
            show_ddr_pins: false,
            status_notice: None,
        }
    }

    pub(crate) fn notify_tab_group(&self, cx: &mut App) {
        if let Some(group) = &self.tab_group {
            let _ = group.update(cx, |_, cx| cx.notify());
        }
    }

    /// Builds a live snapshot of board pins, top-level ports, and ACF constraints.
    pub(crate) fn snapshot(&self) -> PinPlannerSnapshot {
        let session_ref = self.shared.session.borrow();
        let Some(session) = session_ref.as_ref() else {
            return PinPlannerSnapshot::empty();
        };
        let board = session.info.board;
        let project_root = session.info.path.parent();
        let top_ports = session.analysis.top_ports();
        let mig_present = session
            .info
            .ip_cores
            .iter()
            .any(|ip| ip.name == "mig_7series_0");
        let documents = self.shared.documents.borrow();
        let acf_files = collect_acf_files(&documents, project_root);
        build_pin_planner_snapshot(
            board,
            top_ports.as_ref(),
            &acf_files,
            mig_present,
            self.converter_index,
        )
    }

    pub(crate) fn set_filter(&mut self, filter: PinFilter, cx: &mut Context<Self>) {
        self.filter = filter;
        cx.notify();
    }

    pub(crate) fn begin_pick_pin_for(&mut self, signal: String, cx: &mut Context<Self>) {
        if self.pending_assign_signal.as_deref() == Some(signal.as_str()) {
            self.pending_assign_signal = None;
        } else {
            self.selected_signal = Some(signal.clone());
            self.pending_assign_signal = Some(signal);
            self.status_notice = None;
        }
        cx.notify();
    }

    pub(crate) fn assign_signal_to_pin(
        &mut self,
        signal: &str,
        pin_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let snap = self.snapshot();
        // Protect read-only library constraints: if this signal is ONLY assigned in a read-only
        // library file and has no writable assignment yet, refuse to silently duplicate it unless
        // the user is explicitly reassigning a writable mapping or assigning an unassigned port.
        let existing_writable_file = snap
            .port_rows
            .iter()
            .filter(|row| row.signal == signal)
            .find_map(|row| {
                row.assignment
                    .as_ref()
                    .filter(|a| !a.read_only)
                    .map(|a| a.file)
            });
        let has_only_readonly_mapping = existing_writable_file.is_none()
            && snap
                .port_rows
                .iter()
                .any(|row| row.signal == signal && row.read_only);
        if has_only_readonly_mapping {
            self.status_notice = Some(format!(
                "\"{signal}\" is constrained in a read-only library ACF file."
            ));
            self.pending_assign_signal = None;
            cx.notify();
            return;
        }

        let target_file = existing_writable_file.or_else(|| snap.primary_writable_acf());
        let board = snap.board;
        let side = snap.converter_side;
        let non_default_pinout = (snap.converter_index > 0).then_some(snap.converter_version);
        let default_standard = default_standard_for_board(board);
        let signal_owned = signal.to_owned();
        let pin_owned = pin_name.to_owned();

        self.pending_assign_signal = None;
        self.selected_pin = Some(pin_owned.clone());
        self.selected_signal = Some(signal_owned.clone());
        self.status_notice = Some(format!("Assigned {signal_owned} → {pin_owned}"));

        let shell = self.shell.clone();
        let panel_entity = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| {
                let Some(file_id) =
                    target_file.or_else(|| shell.ensure_writable_acf_file(window, cx))
                else {
                    let _ = panel_entity.update(cx, |panel, cx| {
                        panel.status_notice = Some(
                            "Could not find or create a writable .acf file in this project."
                                .to_owned(),
                        );
                        cx.notify();
                    });
                    return;
                };
                let existing_text = {
                    let docs = shell.shared.documents.borrow();
                    let Some(doc) = docs.get(file_id) else {
                        return;
                    };
                    if doc.read_only {
                        let _ = panel_entity.update(cx, |panel, cx| {
                            panel.status_notice =
                                Some("Cannot edit read-only library constraint file.".to_owned());
                            cx.notify();
                        });
                        return;
                    }
                    doc.text.clone()
                };
                let new_text = assign_pin_in_acf(
                    &existing_text,
                    &signal_owned,
                    &pin_owned,
                    default_standard,
                    side,
                    non_default_pinout,
                );
                let status = format!("Mapped {signal_owned} to {pin_owned}");
                shell.apply_acf_document_edit(file_id, new_text, status, window, cx);
                let _ = panel_entity.update(cx, |panel, cx| {
                    panel.notify_tab_group(cx);
                    cx.notify();
                });
            });
        });
        cx.notify();
    }

    pub(crate) fn unassign_signal(
        &mut self,
        signal: &str,
        file: FileId,
        range: TextRange,
        read_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if read_only {
            self.status_notice = Some(format!(
                "Cannot unassign \"{signal}\": defined in a read-only library ACF file."
            ));
            cx.notify();
            return;
        }
        let signal_owned = signal.to_owned();
        self.status_notice = Some(format!("Unassigned {signal_owned}"));
        let shell = self.shell.clone();
        let panel_entity = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| {
                let current_text = {
                    let docs = shell.shared.documents.borrow();
                    let Some(doc) = docs.get(file) else {
                        return;
                    };
                    if doc.read_only {
                        return;
                    }
                    doc.text.clone()
                };
                let Some(new_text) = unassign_pin_in_acf(&current_text, &signal_owned, Some(range))
                else {
                    return;
                };
                let status = format!("Unassigned {signal_owned}");
                shell.apply_acf_document_edit(file, new_text, status, window, cx);
                let _ = panel_entity.update(cx, |panel, cx| {
                    panel.notify_tab_group(cx);
                    cx.notify();
                });
            });
        });
        cx.notify();
    }

    pub(crate) fn jump_to_acf(
        &self,
        file: FileId,
        range: TextRange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shell = self.shell.clone();
        let offset = usize::from(range.start());
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| {
                shell.open_file_at_offset(file, offset, window, cx);
            });
        });
    }

    fn create_writable_acf(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shell = self.shell.clone();
        let panel_entity = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| {
                if shell.ensure_writable_acf_file(window, cx).is_some() {
                    let _ = panel_entity.update(cx, |panel, cx| {
                        panel.status_notice =
                            Some("Created constraint/custom.acf for project pin edits.".to_owned());
                        cx.notify();
                    });
                }
            });
        });
    }

    fn render_header(&self, snap: &PinPlannerSnapshot, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let view = cx.entity();
        let board_label = snap
            .board
            .map(|board| format!("{} · {}", board.name(), board.fpga_part()))
            .unwrap_or_else(|| "No Board Selected".to_owned());

        let has_writable = !snap.writable_acf_files.is_empty();
        let writable_label = snap
            .writable_acf_files
            .first()
            .map(|(_, label)| format!("Target: {label}"))
            .unwrap_or_else(|| {
                if let Some((_, lib_label)) = snap.readonly_acf_files.first() {
                    format!("{lib_label} (Read-only)")
                } else {
                    "No writable ACF file".to_owned()
                }
            });

        div()
            .id("pin-planner-header")
            .test_support()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("pin-planner-board-badge")
                            .test_support()
                            .px_2()
                            .py_0p5()
                            .rounded(theme.radius)
                            .bg(theme.muted)
                            .border_1()
                            .border_color(theme.border)
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(board_label),
                    )
                    .when(snap.available_converters.len() > 1, |row| {
                        let converters = snap.available_converters.clone();
                        let current_label = snap.converter_label.clone();
                        let view = view.clone();
                        row.child(
                            Button::new("pin-planner-converter-select")
                                .xsmall()
                                .outline()
                                .label(current_label)
                                .dropdown_menu(move |mut menu, window, _| {
                                    for (idx, label) in &converters {
                                        let idx = *idx;
                                        let view = view.clone();
                                        menu =
                                            menu.item(PopupMenuItem::new(label.clone()).on_click(
                                                window.listener_for(
                                                    &view,
                                                    move |this, _, _, cx| {
                                                        this.converter_index = idx;
                                                        this.selected_pin = None;
                                                        cx.notify();
                                                    },
                                                ),
                                            ));
                                    }
                                    menu
                                }),
                        )
                    })
                    .child(metric_pill(
                        "pin-metric-assigned",
                        format!(
                            "{}/{} pins assigned",
                            snap.assigned_pin_count, snap.total_pins
                        ),
                        theme.success,
                        theme,
                    ))
                    .child(metric_pill(
                        "pin-metric-free",
                        format!("{} free", snap.free_pin_count),
                        theme.muted_foreground,
                        theme,
                    ))
                    .when(snap.unassigned_port_count > 0, |row| {
                        row.child(metric_pill(
                            "pin-metric-unassigned",
                            format!("{} unassigned ports", snap.unassigned_port_count),
                            theme.warning,
                            theme,
                        ))
                    })
                    .when(
                        snap.conflict_pin_count > 0 || snap.invalid_pin_count > 0,
                        |row| {
                            let count = snap.conflict_pin_count + snap.invalid_pin_count;
                            row.child(metric_pill(
                                "pin-metric-conflicts",
                                format!("{count} {}", if count == 1 { "issue" } else { "issues" }),
                                theme.danger,
                                theme,
                            ))
                        },
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("pin-planner-target-acf")
                            .test_support()
                            .text_xs()
                            .text_color(if has_writable {
                                theme.muted_foreground
                            } else {
                                theme.warning
                            })
                            .child(writable_label),
                    )
                    .when(!has_writable && snap.board.is_some(), |row| {
                        row.child(
                            Button::new("pin-planner-create-acf")
                                .xsmall()
                                .primary()
                                .label("Create custom.acf")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.create_writable_acf(window, cx);
                                })),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_board_map_pane(
        &self,
        snap: &PinPlannerSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let pending_signal = self.pending_assign_signal.clone();

        let board_preview = render_board_preview_card(snap, cx);

        let pending_banner = pending_signal.as_ref().map(|signal| {
            let signal_text = signal.clone();
            div()
                .id("pin-planner-assign-banner")
                .test_support()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_3()
                .py_2()
                .rounded(theme.radius)
                .bg(theme.primary.alpha(0.16))
                .border_1()
                .border_color(theme.primary)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(format!(
                            "Assigning {signal_text} — click any free IO pin pill below"
                        )),
                )
                .child(
                    Button::new("pin-planner-cancel-assign")
                        .xsmall()
                        .outline()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pending_assign_signal = None;
                            cx.notify();
                        })),
                )
        });

        let notice_banner = self.status_notice.as_ref().map(|notice| {
            div()
                .id("pin-planner-status-notice")
                .test_support()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_2p5()
                .py_1p5()
                .rounded(theme.radius)
                .bg(theme.muted)
                .border_1()
                .border_color(theme.border)
                .text_xs()
                .text_color(theme.foreground)
                .child(notice.clone())
                .child(
                    Button::new("pin-planner-dismiss-notice")
                        .xsmall()
                        .ghost()
                        .label("Dismiss")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.status_notice = None;
                            cx.notify();
                        })),
                )
        });

        let invalid_banner = (!snap.invalid_assignments.is_empty()).then(|| {
            let items: Vec<String> = snap
                .invalid_assignments
                .iter()
                .map(|a| {
                    format!(
                        "{} → {} ({}:{})",
                        a.signal, a.pin_name, a.file_label, a.line
                    )
                })
                .collect();
            div()
                .id("pin-planner-invalid-pins")
                .test_support()
                .flex()
                .flex_col()
                .gap_1()
                .px_3()
                .py_2()
                .rounded(theme.radius)
                .bg(theme.danger.alpha(0.14))
                .border_1()
                .border_color(theme.danger)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.danger)
                        .child(format!(
                            "Invalid / Unknown Pins ({})",
                            snap.invalid_assignments.len()
                        )),
                )
                .children(items.into_iter().map(|line| {
                    div()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(line)
                }))
        });

        let bottom_side_callout = (snap.converter_side == BoardSide::Bottom).then(|| {
            div()
                .px_3()
                .py_1p5()
                .rounded(theme.radius)
                .bg(theme.warning.alpha(0.12))
                .border_l_2()
                .border_color(theme.warning)
                .text_xs()
                .text_color(theme.foreground)
                .child("Bottom side pin numbers are bank numbers; corresponding connector footprints may be mirrored.")
        });

        // Physical header connectors arranged matching the board & Alchitry reference layout:
        // - V2 boards: Bank A & Bank B side-by-side (80-pin), Control centered below (50-pin).
        // - V1 boards: Bank A & Bank B on top row, Bank C & Bank D on bottom row (2x2 physical layout).
        let header_section = self.render_physical_connectors_section(snap, cx);

        let mut peripheral_cards = Vec::new();
        for bank in snap
            .banks
            .iter()
            .filter(|bank| bank.connector_rows.is_none())
        {
            if bank.kind == PinBankKind::Ddr3 {
                let has_activity = bank.assigned_count > 0 || bank.conflict_count > 0;
                let expanded = self.show_ddr_pins || has_activity;
                peripheral_cards.push(self.render_ddr_bank_card(bank, expanded, cx));
            } else {
                peripheral_cards.push(self.render_bank_card(bank, cx));
            }
        }

        let scroll_content = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .w_full()
            .child(board_preview)
            .children(pending_banner)
            .children(notice_banner)
            .children(invalid_banner)
            .children(bottom_side_callout)
            .children(header_section)
            .children(peripheral_cards);

        div()
            .id("pin-planner-map-pane")
            .test_support()
            .size_full()
            .min_w_0()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .child(
                div()
                    .id("pin-planner-map-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .restrict_scroll_to_axis()
                    .child(scroll_content)
                    .smooth_scroll(&self.map_scroll),
            )
            .vertical_scrollbar(self.map_scroll.scroll_handle())
            .into_any_element()
    }

    fn render_physical_connectors_section(
        &self,
        snap: &PinPlannerSnapshot,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let header_banks: Vec<&BoardBankGroup> = snap
            .banks
            .iter()
            .filter(|bank| bank.connector_rows.is_some())
            .collect();
        if header_banks.is_empty() {
            return None;
        }

        if snap.is_v2_layout {
            let primary_pair: Vec<AnyElement> = header_banks
                .iter()
                .filter(|bank| matches!(bank.kind, PinBankKind::HeaderA | PinBankKind::HeaderB))
                .map(|bank| self.render_physical_bank_card(bank, cx))
                .collect();
            let control_cards: Vec<AnyElement> = header_banks
                .iter()
                .filter(|bank| bank.kind == PinBankKind::Control)
                .map(|bank| self.render_physical_bank_card(bank, cx))
                .collect();

            let container = div()
                .flex()
                .flex_col()
                .gap_3()
                .w_full()
                .when(!primary_pair.is_empty(), |col| {
                    col.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .justify_center()
                            .items_start()
                            .gap_2()
                            .w_full()
                            .children(primary_pair),
                    )
                })
                .when(!control_cards.is_empty(), |col| {
                    col.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .justify_center()
                            .items_start()
                            .gap_2()
                            .w_full()
                            .children(control_cards),
                    )
                });
            Some(container.into_any_element())
        } else {
            // V1 boards: Bank A (top-left) & Bank B (top-right) above Bank C (bottom-left) & Bank D (bottom-right).
            let top_pair: Vec<AnyElement> = header_banks
                .iter()
                .filter(|bank| matches!(bank.kind, PinBankKind::HeaderA | PinBankKind::HeaderB))
                .map(|bank| self.render_physical_bank_card(bank, cx))
                .collect();
            let bottom_pair: Vec<AnyElement> = header_banks
                .iter()
                .filter(|bank| matches!(bank.kind, PinBankKind::HeaderC | PinBankKind::HeaderD))
                .map(|bank| self.render_physical_bank_card(bank, cx))
                .collect();

            let container = div()
                .flex()
                .flex_col()
                .gap_3()
                .w_full()
                .when(!top_pair.is_empty(), |col| {
                    col.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .justify_center()
                            .items_start()
                            .gap_2()
                            .w_full()
                            .children(top_pair),
                    )
                })
                .when(!bottom_pair.is_empty(), |col| {
                    col.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .justify_center()
                            .items_start()
                            .gap_2()
                            .w_full()
                            .children(bottom_pair),
                    )
                });
            Some(container.into_any_element())
        }
    }

    fn render_physical_bank_card(
        &self,
        bank: &BoardBankGroup,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let bank_id = format!("pin-bank-{}", sanitize_id(bank.short_title));
        let rows = bank.connector_rows.as_deref().unwrap_or(&[]);
        let used = bank.assigned_count + bank.conflict_count;
        let subtitle = match bank.pin_count {
            Some(total_phys) => format!("{total_phys}-pin · {used}/{} IO used", bank.pins.len()),
            None => format!("{used}/{} used", bank.pins.len()),
        };

        let header = div()
            .flex()
            .flex_col()
            .items_center()
            .gap_0p5()
            .pb_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.foreground)
                            .child(bank.title),
                    )
                    .when(bank.conflict_count > 0, |row| {
                        row.child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_full()
                                .bg(theme.danger.alpha(0.18))
                                .text_size(px(10.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.danger)
                                .child(format!("{} conflict", bank.conflict_count)),
                        )
                    }),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme.muted_foreground)
                    .child(subtitle),
            );

        let table_rows = div().flex().flex_col().gap(px(4.0)).children(
            rows.iter()
                .map(|row| self.render_connector_row(bank, row, cx)),
        );

        card(cx)
            .id(bank_id)
            .test_support()
            .p_2()
            .gap_1p5()
            .flex_shrink_0()
            .items_center()
            .child(header)
            .child(table_rows)
            .into_any_element()
    }

    fn render_connector_row(
        &self,
        bank: &BoardBankGroup,
        row: &ConnectorRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let left_entry = row
            .left
            .board_pin
            .as_deref()
            .and_then(|name| bank.find_pin(name));
        let right_entry = row
            .right
            .board_pin
            .as_deref()
            .and_then(|name| bank.find_pin(name));

        let left_selected = row
            .left
            .board_pin
            .as_deref()
            .is_some_and(|name| self.selected_pin.as_deref() == Some(name));
        let right_selected = row
            .right
            .board_pin
            .as_deref()
            .is_some_and(|name| self.selected_pin.as_deref() == Some(name));

        let left_pill = self.render_connector_pill(bank.short_title, &row.left, left_entry, cx);
        let right_pill = self.render_connector_pill(bank.short_title, &row.right, right_entry, cx);

        let theme = cx.theme();
        let center_numbers = div()
            .flex()
            .items_center()
            .rounded(px(4.0))
            .bg(theme.muted.alpha(0.32))
            .border_1()
            .border_color(theme.border.alpha(0.5))
            .child(render_connector_pin_number(
                row.left.connector_pin,
                left_selected,
                theme,
            ))
            .child(div().w(px(1.0)).h(px(14.0)).bg(theme.border.alpha(0.7)))
            .child(render_connector_pin_number(
                row.right.connector_pin,
                right_selected,
                theme,
            ));

        div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(left_pill)
            .child(center_numbers)
            .child(right_pill)
            .into_any_element()
    }

    fn render_connector_pill(
        &self,
        bank_short: &'static str,
        slot: &PhysicalPinSlot,
        entry: Option<&PhysicalPinEntry>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let is_assign_mode = self.pending_assign_signal.is_some();

        // Non-assignable physical connector pins (GND, +3.3V, VDD, CONFIG, NC, etc.).
        let Some(pin) = entry else {
            let tooltip_text = format_fixed_slot_tooltip(bank_short, slot);
            let slot_id = format!(
                "pin-fixed-{}-{}",
                sanitize_id(bank_short),
                slot.connector_pin
            );
            let mut pill = div()
                .id(slot_id)
                .w(px(96.0))
                .h(px(21.0))
                .px_1p5()
                .rounded_full()
                .bg(slot.style.background())
                .flex()
                .items_center()
                .justify_center()
                .overflow_hidden()
                .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(10.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(slot.style.text_color())
                        .child(slot.label),
                );
            if slot.style == PinPillStyle::Ground {
                pill = pill.border_1().border_color(theme.border.alpha(0.45));
            }
            if is_assign_mode {
                pill = pill.opacity(0.62);
            }
            return pill.into_any_element();
        };

        let is_selected = self.selected_pin.as_deref() == Some(pin.name.as_str());
        let tooltip_text = format_pin_tooltip(pin);
        let pin_name = pin.name.clone();
        let chip_id = format!("pin-chip-{}", sanitize_id(&pin.name));

        let mut pill = div()
            .id(chip_id)
            .test_support()
            .w(px(96.0))
            .h(px(21.0))
            .px_1p5()
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .gap_1()
            .overflow_hidden()
            .cursor_pointer()
            .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(pending) = this.pending_assign_signal.clone() {
                    this.assign_signal_to_pin(&pending, &pin_name, window, cx);
                } else {
                    this.selected_pin = Some(pin_name.clone());
                    this.status_notice = None;
                    cx.notify();
                }
            }));

        match &pin.status {
            PinStatus::Free => {
                let hover_border = if is_assign_mode {
                    theme.primary
                } else {
                    theme.foreground.alpha(0.75)
                };
                pill = pill
                    .bg(slot.style.background())
                    .border_color(if is_selected {
                        theme.foreground
                    } else if is_assign_mode {
                        theme.foreground.alpha(0.45)
                    } else {
                        theme.transparent
                    })
                    .hover(move |s| s.border_color(hover_border))
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(slot.style.text_color())
                            .child(slot.label),
                    );
                pill = if is_selected {
                    pill.border_2()
                } else {
                    pill.border_1()
                };
            }
            PinStatus::Assigned(assignment) => {
                let tint = if assignment.read_only {
                    theme.primary
                } else {
                    theme.success
                };
                let hover_bg = tint.alpha(0.28);
                pill = pill
                    .bg(tint.alpha(0.18))
                    .border_2()
                    .border_color(if is_selected { theme.foreground } else { tint })
                    .hover(move |s| s.bg(hover_bg))
                    .child(
                        div()
                            .w(px(7.0))
                            .h(px(7.0))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(slot.style.primary_color()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .font_family(theme.mono_font_family.clone())
                            .text_size(px(10.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.foreground)
                            .child(assignment.signal.clone()),
                    );
            }
            PinStatus::Conflict(items) => {
                let first = items
                    .first()
                    .map(|a| a.signal.as_str())
                    .unwrap_or("conflict");
                let label = format!("! {first} (+{})", items.len().saturating_sub(1));
                let hover_bg = theme.danger.alpha(0.32);
                pill = pill
                    .bg(theme.danger.alpha(0.22))
                    .border_2()
                    .border_color(if is_selected {
                        theme.foreground
                    } else {
                        theme.danger
                    })
                    .hover(move |s| s.bg(hover_bg))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .font_family(theme.mono_font_family.clone())
                            .text_size(px(10.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.danger)
                            .child(label),
                    );
            }
        }

        pill.into_any_element()
    }

    fn render_ddr_bank_card(
        &self,
        bank: &BoardBankGroup,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(bank.title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "{}/{} used",
                                bank.assigned_count + bank.conflict_count,
                                bank.pins.len()
                            )),
                    ),
            )
            .child(
                Button::new("pin-planner-toggle-ddr")
                    .xsmall()
                    .outline()
                    .label(if expanded { "Hide DDR3" } else { "Show DDR3" })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_ddr_pins = !this.show_ddr_pins;
                        cx.notify();
                    })),
            );

        let mut container = card(cx).id("pin-bank-ddr3").test_support().child(header);
        if expanded {
            container = container.child(self.render_pin_grid(bank, cx));
        }
        container.into_any_element()
    }

    fn render_bank_card(&self, bank: &BoardBankGroup, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let bank_id = format!("pin-bank-{}", sanitize_id(bank.short_title));
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(bank.title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "{}/{} used",
                                bank.assigned_count + bank.conflict_count,
                                bank.pins.len()
                            )),
                    ),
            )
            .when(bank.conflict_count > 0, |row| {
                row.child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded(theme.radius)
                        .bg(theme.danger.alpha(0.18))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.danger)
                        .child(format!("{} conflict", bank.conflict_count)),
                )
            });

        card(cx)
            .id(bank_id)
            .test_support()
            .child(header)
            .child(self.render_pin_grid(bank, cx))
            .into_any_element()
    }

    fn render_pin_grid(&self, bank: &BoardBankGroup, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_wrap()
            .gap_1p5()
            .children(bank.pins.iter().map(|pin| self.render_pin_chip(pin, cx)))
    }

    fn render_pin_chip(&self, pin: &PhysicalPinEntry, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let is_selected = self.selected_pin.as_deref() == Some(pin.name.as_str());
        let is_assign_mode = self.pending_assign_signal.is_some();

        let (bg, border, label_color, sub_label) = match &pin.status {
            PinStatus::Conflict(items) => {
                let first = items
                    .first()
                    .map(|a| a.signal.as_str())
                    .unwrap_or("conflict");
                (
                    theme.danger.alpha(0.20),
                    theme.danger,
                    theme.danger,
                    format!("! {first} (+{})", items.len().saturating_sub(1)),
                )
            }
            PinStatus::Assigned(assignment) => {
                let tint = if assignment.read_only {
                    theme.primary
                } else {
                    theme.success
                };
                (
                    tint.alpha(0.15),
                    tint.alpha(0.6),
                    theme.foreground,
                    assignment.signal.clone(),
                )
            }
            PinStatus::Free => (
                theme.muted.alpha(0.45),
                if is_assign_mode {
                    theme.primary.alpha(0.55)
                } else {
                    theme.border
                },
                theme.muted_foreground,
                "free".to_owned(),
            ),
        };

        let hover_bg = if is_assign_mode && matches!(pin.status, PinStatus::Free) {
            theme.primary.alpha(0.24)
        } else {
            theme.accent
        };

        let tooltip_text = format_pin_tooltip(pin);
        let pin_name = pin.name.clone();
        let chip_id = format!("pin-chip-{}", sanitize_id(&pin.name));

        let mut chip = div()
            .id(chip_id)
            .test_support()
            .w(px(92.0))
            .px_1p5()
            .py_1()
            .rounded(theme.radius)
            .bg(bg)
            .border_color(if is_selected { theme.primary } else { border })
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(pending) = this.pending_assign_signal.clone() {
                    this.assign_signal_to_pin(&pending, &pin_name, window, cx);
                } else {
                    this.selected_pin = Some(pin_name.clone());
                    this.status_notice = None;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .children(pin.capability_style.map(|style| {
                                div()
                                    .w(px(6.0))
                                    .h(px(6.0))
                                    .rounded_full()
                                    .bg(style.primary_color())
                            }))
                            .child(
                                div()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.foreground)
                                    .child(pin.name.clone()),
                            ),
                    )
                    .child(
                        div()
                            .font_family(theme.mono_font_family.clone())
                            .text_size(px(10.0))
                            .text_color(theme.muted_foreground)
                            .child(pin.fpga_pin.clone()),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(11.0))
                    .text_color(label_color)
                    .child(sub_label),
            );

        chip = if is_selected {
            chip.border_2()
        } else {
            chip.border_1()
        };

        chip.into_any_element()
    }

    fn render_right_pane(&self, snap: &PinPlannerSnapshot, cx: &mut Context<Self>) -> AnyElement {
        let inspector = self.render_pin_inspector(snap, cx);
        let filter_bar = self.render_filter_bar(snap, cx);
        let query = self.search_input.read(cx).value().to_string();
        let rows = snap.filtered_rows(self.filter, &query);
        let free_pins: Vec<String> = snap
            .free_pins()
            .into_iter()
            .map(|pin| pin.name.clone())
            .collect();

        let table_header = {
            let theme = cx.theme();
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.title_bar)
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(div().w(px(118.0)).flex_shrink_0().child("Signal"))
                .child(div().w(px(74.0)).flex_shrink_0().child("Pin"))
                .child(div().flex_1().min_w_0().child("Status / ACF"))
                .child(
                    div()
                        .w(px(164.0))
                        .flex_shrink_0()
                        .text_right()
                        .child("Actions"),
                )
        };

        let table_body = if rows.is_empty() {
            div()
                .id("pin-planner-table-empty")
                .test_support()
                .p_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("No ports or pin mappings match the active filter.")
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .w_full()
                .children(
                    rows.into_iter()
                        .map(|row| self.render_port_row(row, &free_pins, cx)),
                )
                .into_any_element()
        };

        div()
            .id("pin-planner-right-pane")
            .test_support()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(inspector)
            .child(filter_bar)
            .child(table_header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .relative()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("pin-planner-table-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .restrict_scroll_to_axis()
                            .child(table_body)
                            .smooth_scroll(&self.table_scroll),
                    )
                    .vertical_scrollbar(self.table_scroll.scroll_handle()),
            )
            .into_any_element()
    }

    fn render_pin_inspector(
        &self,
        snap: &PinPlannerSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self
            .selected_pin
            .as_deref()
            .and_then(|name| snap.find_pin(name));

        let content = match selected {
            None => div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("Select any pin on the board map or a port row below to inspect details, jump to its ACF line, or assign a pin.")
                .into_any_element(),
            Some(pin) => {
                let vcco_str = if pin.vcco.is_empty() {
                    "—".to_owned()
                } else {
                    format!("{} V", pin.vcco.join(" / "))
                };
                let details = match &pin.status {
                    PinStatus::Free => {
                        let unassigned: Vec<String> = snap
                            .unassigned_signals()
                            .into_iter()
                            .map(str::to_owned)
                            .collect();
                        let pin_name = pin.name.clone();
                        let view = cx.entity();
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Pin is unassigned and available."),
                            )
                            .when(!unassigned.is_empty(), |row| {
                                row.child(
                                    Button::new("pin-inspector-assign-port")
                                        .xsmall()
                                        .primary()
                                        .label("Assign Port…")
                                        .dropdown_menu(move |mut menu, window, _| {
                                            for sig in unassigned.iter().take(32) {
                                                let sig_clone = sig.clone();
                                                let pin_clone = pin_name.clone();
                                                let view = view.clone();
                                                menu = menu.item(
                                                    PopupMenuItem::new(sig.clone()).on_click(
                                                        window.listener_for(
                                                            &view,
                                                            move |this, _, window, cx| {
                                                                this.assign_signal_to_pin(
                                                                    &sig_clone,
                                                                    &pin_clone,
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        ),
                                                    ),
                                                );
                                            }
                                            menu
                                        }),
                                )
                            })
                            .into_any_element()
                    }
                    PinStatus::Assigned(assignment) => {
                        self.render_inspector_assignment(assignment, 0, cx)
                    }
                    PinStatus::Conflict(assignments) => div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .children(assignments.iter().enumerate().map(|(idx, assignment)| {
                            self.render_inspector_assignment(assignment, idx, cx)
                        }))
                        .into_any_element(),
                };

                let theme = cx.theme();
                let status_badge = match &pin.status {
                    PinStatus::Free => badge("Free", theme.muted_foreground, theme),
                    PinStatus::Assigned(_) => badge("Assigned", theme.success, theme),
                    PinStatus::Conflict(items) => {
                        badge(&format!("Conflict ({})", items.len()), theme.danger, theme)
                    }
                };
                let cap_pill = pin
                    .capability_label
                    .zip(pin.capability_style)
                    .map(|(label, style)| {
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_full()
                            .bg(style.background())
                            .text_size(px(10.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(style.text_color())
                            .child(label)
                    });

                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .font_family(theme.mono_font_family.clone())
                                            .text_sm()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(theme.foreground)
                                            .child(pin.name.clone()),
                                    )
                                    .children(cap_pill)
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(format!(
                                                "FPGA {} · Bank {} · VCCO {}",
                                                pin.fpga_pin, pin.fpga_bank, vcco_str
                                            )),
                                    ),
                            )
                            .child(status_badge),
                    )
                    .children(pin.capability_description.map(|desc| {
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.muted_foreground)
                            .child(desc)
                    }))
                    .child(details)
                    .into_any_element()
            }
        };

        let theme = cx.theme();
        div()
            .id("pin-planner-inspector")
            .test_support()
            .px_3()
            .py_2p5()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.muted.alpha(0.35))
            .child(content)
            .into_any_element()
    }

    fn render_inspector_assignment(
        &self,
        assignment: &PinAssignment,
        index: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let file = assignment.file;
        let range = assignment.range;
        let read_only = assignment.read_only;
        let signal = assignment.signal.clone();
        let attrs = assignment.attribute_badges();

        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2()
            .py_1()
            .rounded(theme.radius)
            .bg(theme.background)
            .border_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(assignment.signal.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("{}:{}", assignment.file_label, assignment.line)),
                    )
                    .when(read_only, |row| {
                        row.child(badge("Library · Read-only", theme.primary, theme))
                    })
                    .children(attrs.into_iter().map(|tag| {
                        div()
                            .px_1()
                            .rounded(px(3.0))
                            .bg(theme.muted)
                            .text_size(px(10.0))
                            .text_color(theme.muted_foreground)
                            .child(tag)
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new(("pin-inspector-jump", index))
                            .xsmall()
                            .outline()
                            .label("Jump to ACF")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.jump_to_acf(file, range, window, cx);
                            })),
                    )
                    .when(!read_only, |row| {
                        row.child(
                            Button::new(("pin-inspector-unassign", index))
                                .xsmall()
                                .danger()
                                .label("Unassign")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.unassign_signal(
                                        &signal, file, range, read_only, window, cx,
                                    );
                                })),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_filter_bar(&self, snap: &PinPlannerSnapshot, cx: &mut Context<Self>) -> AnyElement {
        let total = snap.port_rows.len();
        let assigned = snap
            .port_rows
            .iter()
            .filter(|row| row.status == PortRowStatus::Assigned)
            .count();
        let unassigned = snap
            .port_rows
            .iter()
            .filter(|row| row.status == PortRowStatus::Unassigned)
            .count();
        let conflicts = snap
            .port_rows
            .iter()
            .filter(|row| {
                matches!(
                    row.status,
                    PortRowStatus::Conflict | PortRowStatus::InvalidPin
                )
            })
            .count();

        let border_color = cx.theme().border;
        let chips = vec![
            self.render_filter_chip(
                "pin-filter-all",
                format!("All ({total})"),
                PinFilter::All,
                cx,
            ),
            self.render_filter_chip(
                "pin-filter-assigned",
                format!("Assigned ({assigned})"),
                PinFilter::Assigned,
                cx,
            ),
            self.render_filter_chip(
                "pin-filter-unassigned",
                format!("Unassigned ({unassigned})"),
                PinFilter::Unassigned,
                cx,
            ),
            self.render_filter_chip(
                "pin-filter-conflicts",
                format!("Conflicts ({conflicts})"),
                PinFilter::Conflicts,
                cx,
            ),
        ];

        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(border_color)
            .child(
                div()
                    .w(px(210.0))
                    .flex_shrink_0()
                    .child(Input::new(&self.search_input).xsmall().cleanable(true)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .children(chips),
            )
            .into_any_element()
    }

    fn render_filter_chip(
        &self,
        id: &'static str,
        label: String,
        target: PinFilter,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = self.filter == target;
        let theme = cx.theme();
        div()
            .id(id)
            .test_support()
            .px_2()
            .py_0p5()
            .rounded(theme.radius)
            .border_1()
            .border_color(if active { theme.primary } else { theme.border })
            .bg(if active {
                theme.primary.alpha(0.18)
            } else {
                theme.background
            })
            .text_xs()
            .font_weight(if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .text_color(if active {
                theme.foreground
            } else {
                theme.muted_foreground
            })
            .cursor_pointer()
            .hover(move |s| s.bg(theme.accent))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set_filter(target, cx);
            }))
            .child(label)
            .into_any_element()
    }

    fn render_port_row(
        &self,
        row: &PortRow,
        free_pins: &[String],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let is_selected = self.selected_signal.as_deref() == Some(row.signal.as_str());
        let is_picking = self.pending_assign_signal.as_deref() == Some(row.signal.as_str());
        let row_id = format!("pin-row-{}", sanitize_id(&row.id));
        let signal_key = sanitize_id(&row.signal);
        let signal_for_select = row.signal.clone();
        let pin_for_select = row
            .assignment
            .as_ref()
            .filter(|a| a.valid_pin)
            .map(|a| a.pin_name.clone());

        let dir_badge = row.direction.map(|dir| {
            let (label, color) = match dir {
                PortDirection::Input => ("IN", theme.info),
                PortDirection::Output => ("OUT", theme.success),
                PortDirection::InOut => ("IO", theme.warning),
            };
            div()
                .px_1()
                .rounded(px(3.0))
                .bg(color.alpha(0.16))
                .text_size(px(10.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color)
                .child(label)
        });

        let pin_cell = match &row.assignment {
            Some(assignment) => {
                let pin_color = match row.status {
                    PortRowStatus::Conflict | PortRowStatus::InvalidPin => theme.danger,
                    PortRowStatus::Assigned => theme.foreground,
                    PortRowStatus::Unassigned => theme.muted_foreground,
                };
                div()
                    .w(px(74.0))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pin_color)
                            .child(assignment.pin_name.clone()),
                    )
                    .children(assignment.fpga_pin.as_ref().map(|fpga| {
                        div()
                            .font_family(theme.mono_font_family.clone())
                            .text_size(px(10.0))
                            .text_color(theme.muted_foreground)
                            .child(fpga.clone())
                    }))
            }
            None => div()
                .w(px(74.0))
                .flex_shrink_0()
                .text_xs()
                .text_color(theme.warning)
                .child("Unassigned"),
        };

        let status_cell = match row.status {
            PortRowStatus::Conflict => {
                let peers = if row.conflict_peers.is_empty() {
                    "Duplicate mapping".to_owned()
                } else {
                    format!("Conflict with {}", row.conflict_peers.join(", "))
                };
                let src = row
                    .assignment
                    .as_ref()
                    .map(|a| format!("{}:{}", a.file_label, a.line))
                    .unwrap_or_default();
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.danger)
                            .child(peers),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .overflow_hidden()
                            .text_size(px(11.0))
                            .text_color(theme.muted_foreground)
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(src),
                            )
                            .when(row.read_only, |d| {
                                d.child(badge("Read-only", theme.primary, theme))
                            }),
                    )
            }
            PortRowStatus::InvalidPin => {
                let src = row
                    .assignment
                    .as_ref()
                    .map(|a| format!("{}:{}", a.file_label, a.line))
                    .unwrap_or_default();
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.danger)
                            .child("Unknown board pin"),
                    )
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(11.0))
                            .text_color(theme.muted_foreground)
                            .child(src),
                    )
            }
            PortRowStatus::Assigned => {
                let assignment = row.assignment.as_ref();
                let src = assignment
                    .map(|a| format!("{}:{}", a.file_label, a.line))
                    .unwrap_or_default();
                let tags = assignment
                    .map(PinAssignment::attribute_badges)
                    .unwrap_or_default();
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(src),
                    )
                    .when(row.read_only, |d| {
                        d.child(badge("Read-only", theme.primary, theme))
                    })
                    .children(tags.into_iter().take(2).map(|tag| {
                        div()
                            .px_1()
                            .rounded(px(3.0))
                            .bg(theme.muted)
                            .text_size(px(10.0))
                            .text_color(theme.muted_foreground)
                            .child(tag)
                    }))
            }
            PortRowStatus::Unassigned => div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("Not constrained in ACF"),
        };

        let mut actions = div()
            .w(px(164.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_end()
            .gap_1();

        if !row.read_only {
            let signal_for_pick = row.signal.clone();
            let pick_btn = Button::new(format!("pin-pick-map-{signal_key}"))
                .xsmall()
                .map(|btn| {
                    if is_picking {
                        btn.primary()
                    } else {
                        btn.outline()
                    }
                })
                .label(if is_picking { "Click Pin…" } else { "Pick" })
                .tooltip(if is_picking {
                    "Click any free pin pill on the board map"
                } else {
                    "Pick a pin on the visual board map"
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.begin_pick_pin_for(signal_for_pick.clone(), cx);
                }));
            actions = actions.child(pick_btn);

            if !free_pins.is_empty() {
                let signal_for_menu = row.signal.clone();
                let menu_pins = free_pins.to_vec();
                let view = cx.entity();
                let dropdown_btn = Button::new(format!("pin-dropdown-{signal_key}"))
                    .xsmall()
                    .outline()
                    .label("Assign")
                    .dropdown_menu(move |mut menu, window, _| {
                        for pin_name in menu_pins.iter().take(48) {
                            let sig = signal_for_menu.clone();
                            let pin = pin_name.clone();
                            let view = view.clone();
                            menu = menu.item(PopupMenuItem::new(pin_name.clone()).on_click(
                                window.listener_for(&view, move |this, _, window, cx| {
                                    this.assign_signal_to_pin(&sig, &pin, window, cx);
                                }),
                            ));
                        }
                        menu
                    });
                actions = actions.child(dropdown_btn);
            }
        }

        if let Some(assignment) = &row.assignment {
            let file = assignment.file;
            let range = assignment.range;
            let jump_btn = Button::new(format!("pin-jump-acf-{signal_key}"))
                .xsmall()
                .ghost()
                .label("ACF")
                .tooltip(format!(
                    "Jump to {}:{}",
                    assignment.file_label, assignment.line
                ))
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.jump_to_acf(file, range, window, cx);
                }));
            actions = actions.child(jump_btn);

            if !row.read_only {
                let sig = row.signal.clone();
                let unassign_btn = Button::new(format!("pin-unassign-{signal_key}"))
                    .xsmall()
                    .ghost()
                    .label("×")
                    .tooltip(format!("Unassign {}", row.signal))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.unassign_signal(&sig, file, range, false, window, cx);
                    }));
                actions = actions.child(unassign_btn);
            }
        }

        div()
            .id(row_id)
            .test_support()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(theme.border.alpha(0.6))
            .bg(if is_picking {
                theme.primary.alpha(0.14)
            } else if is_selected {
                theme.accent
            } else {
                theme.background
            })
            .cursor_pointer()
            .hover(move |s| s.bg(theme.table_hover))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected_signal = Some(signal_for_select.clone());
                if let Some(pin_name) = &pin_for_select {
                    this.selected_pin = Some(pin_name.clone());
                }
                cx.notify();
            }))
            .child(
                div()
                    .w(px(118.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .overflow_hidden()
                    .children(dir_badge)
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(row.signal.clone()),
                    ),
            )
            .child(pin_cell)
            .child(status_cell)
            .child(actions)
            .into_any_element()
    }
}

impl Render for PinPlannerPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snap = self.snapshot();

        if snap.board.is_none() {
            let theme = cx.theme();
            return div()
                .id("pin-planner-region")
                .test_support()
                .track_focus(&self.focus_handle)
                .size_full()
                .bg(theme.background)
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .p_6()
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child("Visual Pin Planner"),
                )
                .child(div().text_sm().text_color(theme.muted_foreground).child(
                    "Open a project with an Alchitry board to inspect and edit ACF pin mappings.",
                ))
                .into_any_element();
        }

        let header = self.render_header(&snap, cx);
        let left_pane = self.render_board_map_pane(&snap, cx);
        let right_pane = self.render_right_pane(&snap, cx);
        let bg = cx.theme().background;

        div()
            .id("pin-planner-region")
            .test_support()
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(bg)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(
                div().flex_1().min_h_0().w_full().overflow_hidden().child(
                    h_resizable("pin-planner-split")
                        .with_state(&self.split_state)
                        .with_handle_appearance(sash_handle_appearance())
                        .child(
                            resizable_panel()
                                .size(px(578.0))
                                .size_range(px(290.0)..px(1100.0))
                                .child(left_pane),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(340.0)..Pixels::MAX)
                                .child(right_pane),
                        ),
                ),
            )
            .into_any_element()
    }
}

fn render_connector_pin_number(
    pin_num: u16,
    is_selected: bool,
    theme: &gpui_kit::component::Theme,
) -> Div {
    div()
        .w(px(20.0))
        .h(px(19.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.0))
        .when(is_selected, |cell| cell.bg(theme.primary.alpha(0.24)))
        .font_family(theme.mono_font_family.clone())
        .text_size(px(10.0))
        .font_weight(if is_selected {
            FontWeight::BOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(if is_selected {
            theme.primary
        } else {
            theme.muted_foreground
        })
        .child(pin_num.to_string())
}

fn render_board_preview_card(snap: &PinPlannerSnapshot, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let spec = BoardVisualSpec::for_board(snap.board, Some(snap.converter_version));
    let svg_source = embedded_asset_bytes(spec.asset_path)
        .map(SvgSource::from)
        .unwrap_or_else(|| SvgSource::from(spec.asset_path));

    let bank_callout = |kind: PinBankKind| -> Div {
        let bank = snap.banks.iter().find(|b| b.kind == kind);
        let label = bank.map_or(kind.short_title(), |b| b.short_title);
        let used = bank.map_or(0, |b| b.assigned_count + b.conflict_count);
        let conflicts = bank.map_or(0, |b| b.conflict_count);
        let accent = if conflicts > 0 {
            theme.danger
        } else {
            rgb(0xfaac1f).into()
        };
        div()
            .px_1p5()
            .py(px(1.0))
            .rounded(px(3.0))
            .bg(accent.alpha(0.16))
            .border_1()
            .border_color(accent.alpha(0.65))
            .flex()
            .items_center()
            .gap_1()
            .text_size(px(10.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.foreground)
            .child(label)
            .when(used > 0, |row| {
                row.child(
                    div()
                        .font_family(theme.mono_font_family.clone())
                        .text_size(px(9.5))
                        .text_color(accent)
                        .child(used.to_string()),
                )
            })
    };

    // Position bank labels around the board SVG matching the physical connector edges:
    // - V2 boards: Control (top-left), Bank A (top-right), Bank B (bottom-right).
    // - V1 boards: Bank A (top-left), Bank B (top-right), Bank C (bottom-left), Bank D (bottom-right).
    let top_edge_labels = if snap.is_v2_layout {
        div()
            .w(px(172.0))
            .flex()
            .items_center()
            .justify_between()
            .pl(px(18.0))
            .pr(px(10.0))
            .child(bank_callout(PinBankKind::Control))
            .child(bank_callout(PinBankKind::HeaderA))
    } else {
        div()
            .w(px(172.0))
            .flex()
            .items_center()
            .justify_between()
            .px(px(8.0))
            .child(bank_callout(PinBankKind::HeaderA))
            .child(bank_callout(PinBankKind::HeaderB))
    };

    let bottom_edge_labels = if snap.is_v2_layout {
        div()
            .w(px(172.0))
            .flex()
            .items_center()
            .justify_end()
            .pr(px(10.0))
            .child(bank_callout(PinBankKind::HeaderB))
    } else {
        div()
            .w(px(172.0))
            .flex()
            .items_center()
            .justify_between()
            .px(px(8.0))
            .child(bank_callout(PinBankKind::HeaderC))
            .child(bank_callout(PinBankKind::HeaderD))
    };

    let orientation_hint = if snap.is_v2_layout {
        "Pin 1 of each connector is at the bottom left."
    } else {
        "50-pin V1 headers: pins 1–25 sit opposite pins 50–26."
    };

    let board_diagram = div()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .items_center()
        .gap_1()
        .child(top_edge_labels)
        .child(
            div()
                .w(px(172.0))
                .h(px(116.0))
                .rounded(theme.radius)
                .bg(theme.muted.alpha(0.35))
                .p_1p5()
                .child(svg_image(svg_source).size_full()),
        )
        .child(bottom_edge_labels);

    let type_legend = div().flex().flex_wrap().items_center().gap_1().children(
        snap.legend_styles
            .iter()
            .copied()
            .enumerate()
            .map(|(i, style)| {
                let mut swatch = div()
                    .id(("pin-legend-type", i))
                    .px_1p5()
                    .py(px(1.5))
                    .rounded_full()
                    .bg(style.background())
                    .text_size(px(9.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(style.text_color())
                    .tooltip(move |window, cx| {
                        Tooltip::new(style.legend_tooltip()).build(window, cx)
                    })
                    .child(style.legend_label());
                if style == PinPillStyle::Ground {
                    swatch = swatch.border_1().border_color(theme.border.alpha(0.5));
                }
                swatch
            }),
    );

    card(cx)
        .id("pin-planner-board-preview")
        .test_support()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(board_diagram)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(200.0))
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(snap.board.map(Board::name).unwrap_or("Alchitry Board")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!(
                                    "{orientation_hint} Click any IO pill to inspect, or click Pick on a port row and click a free pin."
                                )),
                        )
                        .child(type_legend)
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .pt_0p5()
                                .child(status_legend_item("Assigned", theme.success, theme))
                                .child(status_legend_item("Library", theme.primary, theme))
                                .child(status_legend_item("Conflict", theme.danger, theme)),
                        ),
                ),
        )
        .into_any_element()
}

fn status_legend_item(label: &'static str, color: Hsla, theme: &gpui_kit::component::Theme) -> Div {
    div()
        .flex()
        .items_center()
        .gap_1()
        .child(
            div()
                .w(px(12.0))
                .h(px(8.0))
                .rounded_full()
                .bg(color.alpha(0.22))
                .border_1()
                .border_color(color),
        )
        .child(
            div()
                .text_size(px(10.5))
                .text_color(theme.muted_foreground)
                .child(label),
        )
}

fn metric_pill(
    id: &'static str,
    label: String,
    color: Hsla,
    theme: &gpui_kit::component::Theme,
) -> AnyElement {
    div()
        .id(id)
        .test_support()
        .px_2()
        .py_0p5()
        .rounded(theme.radius)
        .bg(color.alpha(0.14))
        .border_1()
        .border_color(color.alpha(0.35))
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .child(label)
        .into_any_element()
}

fn badge(label: &str, color: Hsla, theme: &gpui_kit::component::Theme) -> Div {
    div()
        .px_1p5()
        .py_0p5()
        .rounded(theme.radius)
        .bg(color.alpha(0.16))
        .text_size(px(10.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .child(label.to_owned())
}

fn format_fixed_slot_tooltip(bank_short: &str, slot: &PhysicalPinSlot) -> String {
    format!(
        "{bank_short} Pin {} · {}\n{}",
        slot.connector_pin, slot.label, slot.description
    )
}

fn format_pin_tooltip(pin: &PhysicalPinEntry) -> String {
    let vcco = if pin.vcco.is_empty() {
        String::new()
    } else {
        format!(" · VCCO {} V", pin.vcco.join("/"))
    };
    let mut lines = vec![format!(
        "{} · FPGA {} (Bank {}{vcco})",
        pin.name, pin.fpga_pin, pin.fpga_bank
    )];
    if let Some(cap_label) = pin.capability_label {
        if let Some(cap_desc) = pin.capability_description {
            lines.push(format!("Type: {cap_label} — {cap_desc}"));
        } else {
            lines.push(format!("Type: {cap_label}"));
        }
    }
    match &pin.status {
        PinStatus::Free => lines.push("Status: Free".to_owned()),
        PinStatus::Assigned(a) => {
            lines.push(format!("Signal: {}", a.signal));
            lines.push(format!(
                "Source: {}:{}{}",
                a.file_label,
                a.line,
                if a.read_only { " (Read-only)" } else { "" }
            ));
            let attrs = a.attribute_badges();
            if !attrs.is_empty() {
                lines.push(format!("Attributes: {}", attrs.join(", ")));
            }
        }
        PinStatus::Conflict(items) => {
            lines.push(format!("CONFLICT ({} signals):", items.len()));
            for a in items {
                lines.push(format!("• {} ({}:{})", a.signal, a.file_label, a.line));
            }
        }
    }
    lines.join("\n")
}

fn sanitize_id(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}
