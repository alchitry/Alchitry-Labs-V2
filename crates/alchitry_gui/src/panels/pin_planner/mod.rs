pub(crate) mod layout;
pub(crate) mod model;

use std::{
    cell::{Cell, RefCell},
    ops::Range,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use alchitry_boards::{Board, BoardSide};
use alchitry_diagnostics::FileId;
use alchitry_project::{Language, constraints::PortDirection};
use gpui_kit::{
    base::TestSupportExt,
    component::{
        ActiveTheme, IconName, ThemeMode, VirtualListScrollHandle,
        dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelId, TabGroup},
        input::{InputEvent, InputState},
        menu::{PopupMenu, PopupMenuItem},
        resizable::{ResizableState, h_resizable, resizable_panel},
        scroll::ScrollableElement,
        v_virtual_list,
    },
    prelude::FluentBuilder as _,
    *,
};
use text_size::TextRange;

use crate::{
    panels::board_simulation::geometry::BoardVisualSpec,
    ui::{
        LabsButtonExt, LabsDropdownMenu, MultiSliderOption, SmoothScrollExt, SmoothScrollHandle,
        SmoothUniformListExt, SmoothUniformListScrollHandle, card, dropdown_button,
        fading_tab_close_button, icon_button, multi_slider, popup_shadow, primary_button,
        sash_handle_appearance, secondary_button, subtle_danger_button,
        svg_image::{SvgSource, svg_image},
        tab_close_button, text_input, toggle_button,
    },
    workspace::{SharedWorkspace, WorkspaceShell},
};

use layout::{ConnectorRow, PhysicalPinSlot, PinPillStyle};
use model::{
    BoardBankGroup, PhysicalPinEntry, PinAssignment, PinBankKind, PinFilter, PinPlannerSnapshot,
    PinStatus, PortRow, PortRowStatus, assign_pin_in_acf, build_pin_planner_snapshot,
    collect_acf_files, default_standard_for_board, unassign_pin_in_acf,
};

pub(crate) const PIN_PLANNER_CONTEXT: &str = "PinPlanner";
const MAX_UNDO_HISTORY: usize = 100;
const PERIPHERAL_CHIP_HEIGHT_REMS: f32 = 3.75;

actions!(alchitry_pin_planner, [PinPlannerUndo, PinPlannerRedo]);

const CONNECTOR_PIN_LABELS: [&str; 81] = [
    "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16",
    "17", "18", "19", "20", "21", "22", "23", "24", "25", "26", "27", "28", "29", "30", "31", "32",
    "33", "34", "35", "36", "37", "38", "39", "40", "41", "42", "43", "44", "45", "46", "47", "48",
    "49", "50", "51", "52", "53", "54", "55", "56", "57", "58", "59", "60", "61", "62", "63", "64",
    "65", "66", "67", "68", "69", "70", "71", "72", "73", "74", "75", "76", "77", "78", "79", "80",
];

#[derive(Clone, Debug)]
struct PinPlannerUndoEntry {
    file: FileId,
    before_text: String,
    after_text: String,
    description: String,
    selected_pin_before: Option<String>,
    selected_pin_after: Option<String>,
    selected_signal_before: Option<String>,
    selected_signal_after: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SnapshotCacheKey {
    generation: u64,
    analysis_generation: u64,
    top_ports_revision: u64,
    external_state_revision: u64,
    board: Option<Board>,
    mig_present: bool,
    converter_index: usize,
    acf_revisions: Vec<(FileId, u64, bool)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TableColumnWidths {
    signal_rems: f32,
    pin_rems: f32,
    status_min_rems: f32,
    actions_rems: f32,
}

impl TableColumnWidths {
    const READ_ONLY_BADGE_REMS: f32 = 5.5;

    fn tag_rems(label: &str) -> f32 {
        label.chars().count() as f32 * 0.54 + 0.95
    }

    fn compute(snap: &PinPlannerSnapshot, indices: &[usize]) -> Self {
        let has_free_pins = !snap.free_pin_names.is_empty();
        let mut max_signal_chars: usize = 6;
        let mut max_pin_chars: usize = 4;
        let mut has_unassigned_pin = false;
        let mut max_status_rems: f32 = 5.5;
        let mut max_actions_rems: f32 = 3.8;

        for &idx in indices {
            let Some(row) = snap.port_rows.get(idx) else {
                continue;
            };
            max_signal_chars = max_signal_chars.max(row.signal.chars().count());
            match &row.assignment {
                Some(assignment) => {
                    max_pin_chars = max_pin_chars.max(assignment.pin_name.chars().count());
                    if let Some(fpga) = &assignment.fpga_pin {
                        max_pin_chars = max_pin_chars.max(fpga.chars().count());
                    }
                }
                None => {
                    has_unassigned_pin = true;
                }
            }

            let row_status_rems = match row.status {
                PortRowStatus::Assigned => {
                    let tags = row
                        .assignment
                        .as_ref()
                        .map(PinAssignment::attribute_badges)
                        .unwrap_or(&[]);
                    let mut badges_rems: f32 = 0.0;
                    let mut badge_count = 0usize;
                    if row.read_only {
                        badges_rems += Self::READ_ONLY_BADGE_REMS;
                        badge_count += 1;
                    }
                    for tag in tags {
                        if badge_count > 0 {
                            badges_rems += 0.25;
                        }
                        badges_rems += Self::tag_rems(tag.as_ref());
                        badge_count += 1;
                    }
                    if badge_count > 0 {
                        (badges_rems + 0.4).max(5.5)
                    } else {
                        5.5
                    }
                }
                PortRowStatus::Conflict => {
                    if row.read_only {
                        // Reserve room for the non-shrinking Read-only badge without pushing
                        // Conflict row actions off-screen at 1400px.
                        Self::READ_ONLY_BADGE_REMS.max(5.5)
                    } else {
                        5.5
                    }
                }
                PortRowStatus::InvalidPin | PortRowStatus::Unassigned => 5.5,
            };
            max_status_rems = max_status_rems.max(row_status_rems);

            let row_actions_rems = if !row.read_only {
                if row.assignment.is_some() {
                    // Pick/Pick… + Jump-to-ACF icon + Unassign (×) icon
                    8.8
                } else if has_free_pins {
                    // Pick/Pick… + Assign ▾
                    9.8
                } else {
                    // Pick/Pick… only
                    4.6
                }
            } else {
                // Read-only (Jump-to-ACF icon only) or no actions
                3.8
            };
            max_actions_rems = max_actions_rems.max(row_actions_rems);
        }

        // Direction badge (~2.2rem) + gap + monospace signal name, capped so a single
        // outlier signal name still ellipsizes gracefully instead of stretching forever.
        let signal_rems = (2.2 + max_signal_chars as f32 * 0.42).clamp(5.8, 14.0);
        let pin_min = if has_unassigned_pin { 4.8 } else { 3.5 };
        let pin_rems = (max_pin_chars as f32 * 0.48 + 0.5).clamp(pin_min, 7.2);
        let status_min_rems = max_status_rems;

        Self {
            signal_rems,
            pin_rems,
            status_min_rems,
            actions_rems: max_actions_rems,
        }
    }

    fn total_min_rems(self) -> f32 {
        // Horizontal padding (px_2 = 1.0rem) + 3 * gap_1p5 (1.125rem) + column widths.
        self.signal_rems + self.pin_rems + self.status_min_rems + self.actions_rems + 2.125
    }
}

struct CachedFilteredRows {
    snapshot_version: u64,
    filter: PinFilter,
    query: SharedString,
    indices: Rc<Vec<usize>>,
    columns: TableColumnWidths,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MapWidthSignature {
    connector_cols: usize,
    peripheral_cols: usize,
    preview_stacked: bool,
}

fn connector_layout_metrics(rem_size: Pixels) -> (f32, f32, f32, f32) {
    let r = f32::from(rem_size).max(12.0);
    let pad_x = (1.5 * r).ceil();
    let card_w = (16.3 * r + 14.0).ceil();
    let gap = (0.5 * r).ceil();
    (r, pad_x, card_w, gap)
}

fn compute_map_width_metrics(
    viewport_width: Pixels,
    rem_size: Pixels,
) -> (MapWidthSignature, Pixels) {
    let (r, pad_x, card_w, gap) = connector_layout_metrics(rem_size);
    let inner_w = (f32::from(viewport_width) - pad_x).max(200.0);
    let connector_cols = if inner_w >= card_w * 3.0 + gap * 2.0 {
        3
    } else if inner_w >= card_w * 2.0 + gap {
        2
    } else {
        1
    };

    let chip_w = (7.2 * r).ceil();
    let chip_gap = (0.375 * r).ceil();
    let card_inner_w = (inner_w - 1.5 * r - 2.0).max(chip_w);
    let peripheral_cols = ((card_inner_w + chip_gap) / (chip_w + chip_gap))
        .floor()
        .max(1.0) as usize;
    let preview_stacked = inner_w < (210.0 + 21.0 * r);

    (
        MapWidthSignature {
            connector_cols,
            peripheral_cols,
            preview_stacked,
        },
        px(card_w),
    )
}

fn max_connector_viewport_width(max_cols: usize, rem_size: Pixels) -> Pixels {
    let (_, pad_x, card_w, gap) = connector_layout_metrics(rem_size);
    let cols = max_cols.max(1) as f32;
    // Exact width to fit all connector banks side-by-side plus horizontal padding and scrollbar clearance.
    px(card_w * cols + gap * (cols - 1.0) + pad_x + 12.0)
}

struct PinAssignMenuState {
    position: Point<Pixels>,
    menu: Entity<PopupMenu>,
    _subscription: Subscription,
}

#[derive(Clone, Debug, PartialEq)]
struct MapLayoutKey {
    snapshot_version: u64,
    width_sig: MapWidthSignature,
    has_pending_banner: bool,
    has_invalid_banner: bool,
    has_bottom_callout: bool,
    rem_size: Pixels,
}

#[derive(Clone, Debug)]
enum MapListRow {
    /// Lightweight top padding row placed at index 0 so `v_virtual_list`'s cross-axis
    /// `measure_item` check never re-renders the SVG board preview card.
    TopSpacer,
    BoardPreview {
        stacked: bool,
    },
    PendingAssignBanner,
    InvalidPinsBanner,
    BottomSideCallout,
    ConnectorGroupHeader {
        banks: Vec<usize>,
        card_width: Pixels,
    },
    ConnectorDataRow {
        banks: Vec<usize>,
        row_idx: usize,
        card_width: Pixels,
        is_group_last: bool,
    },
    PeripheralHeader {
        bank_idx: usize,
    },
    PeripheralChipRow {
        bank_idx: usize,
        pin_start: usize,
        pin_end: usize,
        is_last: bool,
    },
}

struct CachedMapLayout {
    key: MapLayoutKey,
    rows: Vec<MapListRow>,
    item_sizes: Rc<Vec<Size<Pixels>>>,
}

#[derive(Clone, Debug, PartialEq)]
struct BoardMapRenderKey {
    snapshot_version: u64,
    selected_pin: Option<String>,
    pending_assign_signal: Option<String>,
    theme_mode: ThemeMode,
    font_size: Pixels,
}

/// Virtualized visual board map pane rendered via `v_virtual_list`.
///
/// Only the visible slice of connector rows and peripheral chip rows is built, laid out,
/// and painted per frame, keeping scrolling smooth even when 150+ pins and DDR3 are active.
struct PinPlannerBoardMapView {
    panel: WeakEntity<PinPlannerPanel>,
    map_scroll: SmoothScrollHandle,
    map_virtual_scroll: VirtualListScrollHandle,
    viewport_width: Rc<Cell<Pixels>>,
    layout_width_signature: Rc<Cell<Option<MapWidthSignature>>>,
    snapshot: Rc<PinPlannerSnapshot>,
    selected_pin: Option<String>,
    pending_assign_signal: Option<String>,
    render_key: Option<BoardMapRenderKey>,
    cached_layout: Option<CachedMapLayout>,
}

impl PinPlannerBoardMapView {
    fn new(panel: WeakEntity<PinPlannerPanel>) -> Self {
        let map_scroll = SmoothScrollHandle::default();
        let map_virtual_scroll = VirtualListScrollHandle::from(map_scroll.scroll_handle().clone());
        Self {
            panel,
            map_scroll,
            map_virtual_scroll,
            viewport_width: Rc::new(Cell::new(px(660.0))),
            layout_width_signature: Rc::new(Cell::new(None)),
            snapshot: Rc::new(PinPlannerSnapshot::empty()),
            selected_pin: None,
            pending_assign_signal: None,
            render_key: None,
            cached_layout: None,
        }
    }

    fn apply_sync(
        &mut self,
        snap: Rc<PinPlannerSnapshot>,
        key: BoardMapRenderKey,
        cx: &mut Context<Self>,
    ) {
        self.snapshot = snap;
        self.selected_pin = key.selected_pin.clone();
        self.pending_assign_signal = key.pending_assign_signal.clone();
        self.render_key = Some(key);
        cx.notify();
    }

    #[cfg(test)]
    fn scroll_to_bank(&self, kind: PinBankKind, cx: &mut Context<Self>) -> bool {
        let Some(layout) = &self.cached_layout else {
            return false;
        };
        let Some(row_ix) = layout.rows.iter().position(|row| match row {
            MapListRow::ConnectorGroupHeader { banks, .. } => banks
                .iter()
                .any(|&idx| self.snapshot.banks.get(idx).is_some_and(|b| b.kind == kind)),
            MapListRow::PeripheralHeader { bank_idx } => self
                .snapshot
                .banks
                .get(*bank_idx)
                .is_some_and(|b| b.kind == kind),
            _ => false,
        }) else {
            return false;
        };
        self.map_scroll.stop();
        let target_ix = (row_ix + 1).min(layout.rows.len().saturating_sub(1));
        self.map_virtual_scroll
            .scroll_to_item(target_ix, ScrollStrategy::Center);
        cx.notify();
        true
    }

    #[cfg(test)]
    fn scroll_to_pin(&self, pin_name: &str, cx: &mut Context<Self>) -> bool {
        let Some(layout) = &self.cached_layout else {
            return false;
        };
        let Some(row_ix) = layout.rows.iter().position(|row| match row {
            MapListRow::ConnectorDataRow { banks, row_idx, .. } => banks.iter().any(|&bank_idx| {
                self.snapshot
                    .banks
                    .get(bank_idx)
                    .and_then(|b| b.connector_rows.as_ref())
                    .and_then(|rows| rows.get(*row_idx))
                    .is_some_and(|r| {
                        r.left.board_pin.as_deref() == Some(pin_name)
                            || r.right.board_pin.as_deref() == Some(pin_name)
                    })
            }),
            MapListRow::PeripheralChipRow {
                bank_idx,
                pin_start,
                pin_end,
                ..
            } => self
                .snapshot
                .banks
                .get(*bank_idx)
                .and_then(|b| b.pins.get(*pin_start..*pin_end))
                .is_some_and(|slice| slice.iter().any(|p| p.name.as_ref() == pin_name)),
            _ => false,
        }) else {
            return false;
        };
        self.map_scroll.stop();
        self.map_virtual_scroll
            .scroll_to_item(row_ix, ScrollStrategy::Center);
        cx.notify();
        true
    }

    fn ensure_layout(&mut self, rem_size: Pixels) -> Rc<Vec<Size<Pixels>>> {
        let viewport_w = self.viewport_width.get();
        let (width_sig, card_width) = compute_map_width_metrics(viewport_w, rem_size);
        self.layout_width_signature.set(Some(width_sig));

        let key = MapLayoutKey {
            snapshot_version: self.snapshot.version,
            width_sig,
            has_pending_banner: self.pending_assign_signal.is_some(),
            has_invalid_banner: !self.snapshot.invalid_assignments.is_empty(),
            has_bottom_callout: self.snapshot.converter_side == BoardSide::Bottom,
            rem_size,
        };

        if let Some(cached) = &self.cached_layout
            && cached.key == key
        {
            return cached.item_sizes.clone();
        }

        let r = f32::from(rem_size).max(12.0);
        let section_gap = (0.75 * r).ceil();
        let mut rows = Vec::with_capacity(140);
        let mut sizes = Vec::with_capacity(140);

        let push_row = |rows: &mut Vec<MapListRow>,
                        sizes: &mut Vec<Size<Pixels>>,
                        row: MapListRow,
                        height_px: f32| {
            rows.push(row);
            sizes.push(size(px(0.0), px(height_px.ceil())));
        };

        // Index 0: tiny top padding spacer so VirtualList's cross-axis measure_item is near-free.
        push_row(&mut rows, &mut sizes, MapListRow::TopSpacer, section_gap);

        // Board preview card (sized with vertical headroom for narrow 340px stacked and
        // side-by-side Artix-7 multi-row legends at 1.0x and 1.25x UI scales).
        let preview_h = if width_sig.preview_stacked {
            212.0 + 22.0 * r + section_gap
        } else {
            210.0 + 5.2 * r + section_gap
        };
        push_row(
            &mut rows,
            &mut sizes,
            MapListRow::BoardPreview {
                stacked: width_sig.preview_stacked,
            },
            preview_h,
        );

        if key.has_pending_banner {
            push_row(
                &mut rows,
                &mut sizes,
                MapListRow::PendingAssignBanner,
                3.8 * r + section_gap,
            );
        }
        if key.has_invalid_banner {
            let line_count = self.snapshot.invalid_assignments.len().max(1) as f32;
            push_row(
                &mut rows,
                &mut sizes,
                MapListRow::InvalidPinsBanner,
                (3.0 + line_count * 1.25) * r + section_gap,
            );
        }
        if key.has_bottom_callout {
            push_row(
                &mut rows,
                &mut sizes,
                MapListRow::BottomSideCallout,
                16.0 + 5.0 * r + section_gap,
            );
        }

        // Physical connector banks grouped responsively by available width.
        let header_indices: Vec<(usize, PinBankKind)> = self
            .snapshot
            .banks
            .iter()
            .enumerate()
            .filter(|(_, bank)| bank.connector_rows.is_some())
            .map(|(idx, bank)| (idx, bank.kind))
            .collect();

        let mut connector_groups: Vec<Vec<usize>> = Vec::new();
        if self.snapshot.is_v2_layout {
            let ordered: Vec<usize> = [
                PinBankKind::HeaderA,
                PinBankKind::HeaderB,
                PinBankKind::Control,
            ]
            .into_iter()
            .filter_map(|target| {
                header_indices
                    .iter()
                    .find_map(|(idx, kind)| (*kind == target).then_some(*idx))
            })
            .collect();
            if width_sig.connector_cols >= 3 {
                if !ordered.is_empty() {
                    connector_groups.push(ordered);
                }
            } else if width_sig.connector_cols == 2 {
                let primary: Vec<usize> = ordered
                    .iter()
                    .copied()
                    .filter(|&idx| {
                        matches!(
                            self.snapshot.banks[idx].kind,
                            PinBankKind::HeaderA | PinBankKind::HeaderB
                        )
                    })
                    .collect();
                let control: Vec<usize> = ordered
                    .iter()
                    .copied()
                    .filter(|&idx| self.snapshot.banks[idx].kind == PinBankKind::Control)
                    .collect();
                if !primary.is_empty() {
                    connector_groups.push(primary);
                }
                if !control.is_empty() {
                    connector_groups.push(control);
                }
            } else {
                for idx in ordered {
                    connector_groups.push(vec![idx]);
                }
            }
        } else {
            let top_pair: Vec<usize> = [PinBankKind::HeaderA, PinBankKind::HeaderB]
                .into_iter()
                .filter_map(|target| {
                    header_indices
                        .iter()
                        .find_map(|(idx, kind)| (*kind == target).then_some(*idx))
                })
                .collect();
            let bottom_pair: Vec<usize> = [PinBankKind::HeaderC, PinBankKind::HeaderD]
                .into_iter()
                .filter_map(|target| {
                    header_indices
                        .iter()
                        .find_map(|(idx, kind)| (*kind == target).then_some(*idx))
                })
                .collect();
            if width_sig.connector_cols >= 2 {
                if !top_pair.is_empty() {
                    connector_groups.push(top_pair);
                }
                if !bottom_pair.is_empty() {
                    connector_groups.push(bottom_pair);
                }
            } else {
                for idx in top_pair.into_iter().chain(bottom_pair) {
                    connector_groups.push(vec![idx]);
                }
            }
        }

        let connector_header_h = (3.6 * r).ceil();
        let connector_row_h = (1.45 * r + 5.0).ceil();
        let connector_last_row_h = (1.45 * r + 0.5 * r + 1.0 + section_gap).ceil();

        for banks in connector_groups {
            let max_rows = banks
                .iter()
                .filter_map(|&idx| {
                    self.snapshot.banks[idx]
                        .connector_rows
                        .as_ref()
                        .map(Vec::len)
                })
                .max()
                .unwrap_or(0);
            push_row(
                &mut rows,
                &mut sizes,
                MapListRow::ConnectorGroupHeader {
                    banks: banks.clone(),
                    card_width,
                },
                connector_header_h,
            );
            for row_idx in 0..max_rows {
                let is_group_last = row_idx + 1 == max_rows;
                push_row(
                    &mut rows,
                    &mut sizes,
                    MapListRow::ConnectorDataRow {
                        banks: banks.clone(),
                        row_idx,
                        card_width,
                        is_group_last,
                    },
                    if is_group_last {
                        connector_last_row_h
                    } else {
                        connector_row_h
                    },
                );
            }
        }

        // Peripheral banks (On-Board, USB/SPI, and DDR3 — always shown).
        let peripheral_header_h = (3.0 * r).ceil();
        let chip_h = (PERIPHERAL_CHIP_HEIGHT_REMS * r).ceil();
        let chip_gap = (0.375 * r).ceil();
        let peripheral_row_h = chip_h + chip_gap;
        let peripheral_last_row_h = chip_h + (0.75 * r).ceil() + 1.0 + section_gap;
        let cols = width_sig.peripheral_cols.max(1);

        for (bank_idx, bank) in self.snapshot.banks.iter().enumerate() {
            if bank.connector_rows.is_some() {
                continue;
            }
            push_row(
                &mut rows,
                &mut sizes,
                MapListRow::PeripheralHeader { bank_idx },
                peripheral_header_h,
            );
            if bank.pins.is_empty() {
                continue;
            }
            let mut pin_start = 0;
            while pin_start < bank.pins.len() {
                let pin_end = (pin_start + cols).min(bank.pins.len());
                let is_last = pin_end == bank.pins.len();
                push_row(
                    &mut rows,
                    &mut sizes,
                    MapListRow::PeripheralChipRow {
                        bank_idx,
                        pin_start,
                        pin_end,
                        is_last,
                    },
                    if is_last {
                        peripheral_last_row_h
                    } else {
                        peripheral_row_h
                    },
                );
                pin_start = pin_end;
            }
        }

        let item_sizes = Rc::new(sizes);
        self.cached_layout = Some(CachedMapLayout {
            key,
            rows,
            item_sizes: item_sizes.clone(),
        });
        item_sizes
    }

    fn render_visible_rows(
        &self,
        visible_range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(layout) = &self.cached_layout else {
            return Vec::new();
        };
        let snap = self.snapshot.clone();
        let mut out = Vec::with_capacity(visible_range.len());
        for idx in visible_range {
            let Some(row) = layout.rows.get(idx) else {
                continue;
            };
            out.push(self.render_map_row(&snap, row, cx));
        }
        out
    }

    fn render_map_row(
        &self,
        snap: &Rc<PinPlannerSnapshot>,
        row: &MapListRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match row {
            MapListRow::TopSpacer => div().w_full().h_full().into_any_element(),
            MapListRow::BoardPreview { stacked } => div()
                .w_full()
                .h_full()
                .px_3()
                .pb_3()
                .child(render_board_preview_card(snap, *stacked, cx))
                .into_any_element(),
            MapListRow::PendingAssignBanner => self.render_pending_banner(cx),
            MapListRow::InvalidPinsBanner => self.render_invalid_banner(snap, cx),
            MapListRow::BottomSideCallout => self.render_bottom_side_callout(cx),
            MapListRow::ConnectorGroupHeader { banks, card_width } => {
                self.render_connector_group_header(snap, banks, *card_width, cx)
            }
            MapListRow::ConnectorDataRow {
                banks,
                row_idx,
                card_width,
                is_group_last,
            } => self.render_connector_data_row(
                snap,
                banks,
                *row_idx,
                *card_width,
                *is_group_last,
                cx,
            ),
            MapListRow::PeripheralHeader { bank_idx } => {
                self.render_peripheral_header(snap, *bank_idx, cx)
            }
            MapListRow::PeripheralChipRow {
                bank_idx,
                pin_start,
                pin_end,
                is_last,
            } => {
                self.render_peripheral_chip_row(snap, *bank_idx, *pin_start, *pin_end, *is_last, cx)
            }
        }
    }

    fn render_pending_banner(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let panel_cancel = self.panel.clone();
        let signal_text = self.pending_assign_signal.as_deref().unwrap_or_default();
        div()
            .w_full()
            .h_full()
            .px_3()
            .pb_3()
            .child(
                div()
                    .id("pin-planner-assign-banner")
                    .test_support()
                    .w_full()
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
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(format!(
                                "Assigning {signal_text} — click any free IO pin pill below"
                            )),
                    )
                    .child(
                        secondary_button("pin-planner-cancel-assign", "Cancel", cx).on_click(
                            cx.listener(move |_, _, _, cx| {
                                let _ = panel_cancel.update(cx, |panel, cx| {
                                    panel.cancel_pending_assign(cx);
                                });
                            }),
                        ),
                    ),
            )
            .into_any_element()
    }

    fn render_invalid_banner(
        &self,
        snap: &PinPlannerSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let items: Vec<String> = snap
            .invalid_assignments
            .iter()
            .map(|a| format!("{} → {} ({})", a.signal, a.pin_name, a.source_loc))
            .collect();
        div()
            .w_full()
            .h_full()
            .px_3()
            .pb_3()
            .child(
                div()
                    .id("pin-planner-invalid-pins")
                    .test_support()
                    .w_full()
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
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.danger)
                            .child(format!(
                                "Invalid / Unknown Pins ({})",
                                snap.invalid_assignments.len()
                            )),
                    )
                    .children(items.into_iter().map(|line| {
                        div()
                            .w_full()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .text_color(theme.foreground)
                            .child(line)
                    })),
            )
            .into_any_element()
    }

    fn render_bottom_side_callout(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        div()
            .w_full()
            .h_full()
            .px_3()
            .pb_3()
            .child(
                div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded(theme.radius)
                    .bg(theme.warning.alpha(0.12))
                    .border_l_2()
                    .border_color(theme.warning)
                    .text_xs()
                    .text_color(theme.foreground)
                    .child("Bottom side pin numbers are bank numbers; corresponding connector footprints may be mirrored."),
            )
            .into_any_element()
    }

    fn render_connector_group_header(
        &self,
        snap: &PinPlannerSnapshot,
        banks: &[usize],
        card_width: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        div()
            .w_full()
            .h_full()
            .px_3()
            .flex()
            .justify_center()
            .items_stretch()
            .gap_2()
            .children(banks.iter().filter_map(|&bank_idx| {
                let bank = snap.banks.get(bank_idx)?;
                Some(
                    div()
                        .id(bank.bank_id.clone())
                        .test_support()
                        .w(card_width)
                        .h_full()
                        .flex_shrink_0()
                        .border_t_1()
                        .border_l_1()
                        .border_r_1()
                        .border_color(theme.border)
                        .rounded_t(theme.radius)
                        .px_2()
                        .pt_2()
                        .pb_1p5()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_0p5()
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
                                .when_some(bank.conflict_badge.clone(), |row, badge_text| {
                                    row.child(
                                        div()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_full()
                                            .bg(theme.danger.alpha(0.18))
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.danger)
                                            .child(badge_text),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(bank.subtitle.clone()),
                        ),
                )
            }))
            .into_any_element()
    }

    fn render_connector_data_row(
        &self,
        snap: &Rc<PinPlannerSnapshot>,
        banks: &[usize],
        row_idx: usize,
        card_width: Pixels,
        is_group_last: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let border_color = cx.theme().border;
        let radius = cx.theme().radius;
        let mut row_div = div()
            .w_full()
            .h_full()
            .px_3()
            .flex()
            .justify_center()
            .items_stretch()
            .gap_2();
        if is_group_last {
            row_div = row_div.pb_3();
        }

        for &bank_idx in banks {
            let Some(bank) = snap.banks.get(bank_idx) else {
                continue;
            };
            let rows = bank.connector_rows.as_deref().unwrap_or(&[]);
            let Some(connector_row) = rows.get(row_idx) else {
                // Keep column alignment when a shorter bank (e.g., 25-row Control) sits inline
                // alongside taller 40-row Bank A / Bank B cards.
                row_div = row_div.child(div().w(card_width).h_full().flex_shrink_0());
                continue;
            };
            let is_bank_last = row_idx + 1 == rows.len();
            let (left_idx, right_idx) = bank
                .connector_row_pin_indices
                .get(row_idx)
                .copied()
                .unwrap_or((None, None));
            let content = self.render_connector_row(
                snap,
                bank_idx,
                bank,
                connector_row,
                left_idx,
                right_idx,
                cx,
            );
            let mut cell = div()
                .w(card_width)
                .h_full()
                .flex_shrink_0()
                .border_l_1()
                .border_r_1()
                .border_color(border_color)
                .px_2()
                .flex()
                .items_start()
                .justify_center();
            if is_bank_last {
                cell = cell.border_b_1().rounded_b(radius);
                if is_group_last {
                    cell = cell.pb_2();
                } else {
                    cell = cell.pb(px(4.0));
                }
            }
            row_div = row_div.child(cell.child(content));
        }

        row_div.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_connector_row(
        &self,
        snap: &Rc<PinPlannerSnapshot>,
        bank_idx: usize,
        bank: &BoardBankGroup,
        row: &ConnectorRow,
        left_pin_idx: Option<usize>,
        right_pin_idx: Option<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let left_entry = left_pin_idx.and_then(|idx| bank.pins.get(idx));
        let right_entry = right_pin_idx.and_then(|idx| bank.pins.get(idx));

        let selected_name = self.selected_pin.as_deref();
        let left_selected = left_entry.is_some_and(|pin| selected_name == Some(pin.name.as_ref()));
        let right_selected =
            right_entry.is_some_and(|pin| selected_name == Some(pin.name.as_ref()));

        let left_pill = self.render_connector_pill(
            snap,
            bank_idx,
            bank.short_title,
            &row.left,
            left_pin_idx,
            left_entry,
            left_selected,
            cx,
        );
        let right_pill = self.render_connector_pill(
            snap,
            bank_idx,
            bank.short_title,
            &row.right,
            right_pin_idx,
            right_entry,
            right_selected,
            cx,
        );

        let theme = cx.theme();
        let center_numbers = div()
            .flex()
            .items_center()
            .rounded(px(4.0))
            .bg(theme.muted.alpha(0.32))
            .border_1()
            .border_color(theme.border.alpha(0.5))
            .child(
                render_connector_pin_number(row.left.connector_pin, left_selected, true, theme)
                    .border_r_1()
                    .border_color(theme.border.alpha(0.7)),
            )
            .child(render_connector_pin_number(
                row.right.connector_pin,
                right_selected,
                false,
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

    #[allow(clippy::too_many_arguments)]
    fn render_connector_pill(
        &self,
        snap: &Rc<PinPlannerSnapshot>,
        bank_idx: usize,
        bank_short: &'static str,
        slot: &PhysicalPinSlot,
        pin_idx: Option<usize>,
        entry: Option<&PhysicalPinEntry>,
        is_selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let is_assign_mode = self.pending_assign_signal.is_some();

        // Non-assignable physical connector pins (GND, +3.3V, VDD, CONFIG, NC, etc.).
        let (Some(pin), Some(pin_idx)) = (entry, pin_idx) else {
            let connector_pin = slot.connector_pin;
            let slot_label = slot.label;
            let slot_desc = slot.description;
            let slot_id = (
                "pin-fixed",
                (bank_idx as u64) * 1000 + u64::from(connector_pin),
            );
            let mut pill = div()
                .id(slot_id)
                .w(rems(6.2))
                .h(rems(1.45))
                .px_2()
                .rounded_full()
                .bg(slot.style.background())
                .flex()
                .items_center()
                .justify_center()
                .overflow_hidden()
                .tooltip(move |window, cx| {
                    let text =
                        format_fixed_slot_tooltip(bank_short, connector_pin, slot_label, slot_desc);
                    crate::ui::labs_tooltip(text, window, cx)
                });
            if slot_label.len() <= 8 {
                pill = pill
                    .whitespace_nowrap()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(slot.style.text_color())
                    .child(slot_label);
            } else {
                pill = pill.child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(slot.style.text_color())
                        .child(slot_label),
                );
            }
            if slot.style == PinPillStyle::Ground {
                pill = pill.border_1().border_color(theme.border.alpha(0.45));
            }
            if is_assign_mode {
                pill = pill.opacity(0.62);
            }
            return pill.into_any_element();
        };

        let pin_name = pin.name.clone();
        let snap_for_tooltip = snap.clone();
        let panel = self.panel.clone();

        let mut pill = div()
            .id(pin.chip_id.clone())
            .test_support()
            .w(rems(6.2))
            .h(rems(1.45))
            .px_2()
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .gap_1()
            .overflow_hidden()
            .cursor_pointer()
            .tooltip(move |window, cx| {
                let text = snap_for_tooltip
                    .banks
                    .get(bank_idx)
                    .and_then(|b| b.pins.get(pin_idx))
                    .map(format_pin_tooltip)
                    .unwrap_or_default();
                crate::ui::labs_tooltip(text, window, cx)
            })
            .on_click(cx.listener(move |_, event, window, cx| {
                let _ = panel.update(cx, |panel, cx| {
                    panel.on_pin_pill_clicked(pin_name.as_ref(), event, window, cx);
                });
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
                    .hover(move |s| s.border_color(hover_border));
                if slot.label.len() <= 8 {
                    pill = pill
                        .whitespace_nowrap()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(slot.style.text_color())
                        .child(slot.label);
                } else {
                    pill = pill.child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(slot.style.text_color())
                            .child(slot.label),
                    );
                }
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
                            .w(px(8.0))
                            .h(px(8.0))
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
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.foreground)
                            .child(assignment.signal.clone()),
                    );
            }
            PinStatus::Conflict(_) => {
                let label = pin
                    .conflict_label
                    .clone()
                    .unwrap_or_else(|| SharedString::new_static("! conflict"));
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
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.danger)
                            .child(label),
                    );
            }
        }

        pill.into_any_element()
    }

    fn render_peripheral_header(
        &self,
        snap: &PinPlannerSnapshot,
        bank_idx: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(bank) = snap.banks.get(bank_idx) else {
            return Empty.into_any_element();
        };
        let theme = cx.theme();
        let header_id: SharedString = if bank.kind == PinBankKind::Ddr3 {
            SharedString::new_static("pin-bank-ddr3")
        } else {
            bank.bank_id.clone()
        };
        div()
            .w_full()
            .h_full()
            .px_3()
            .child(
                div()
                    .id(header_id)
                    .test_support()
                    .w_full()
                    .h_full()
                    .border_t_1()
                    .border_l_1()
                    .border_r_1()
                    .border_color(theme.border)
                    .rounded_t(theme.radius)
                    .px_3()
                    .pt_3()
                    .pb_1p5()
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
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(bank.title),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(bank.used_label.clone()),
                            ),
                    )
                    .when_some(bank.conflict_badge.clone(), |row, badge_text| {
                        row.child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded(theme.radius)
                                .bg(theme.danger.alpha(0.18))
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.danger)
                                .child(badge_text),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_peripheral_chip_row(
        &self,
        snap: &Rc<PinPlannerSnapshot>,
        bank_idx: usize,
        pin_start: usize,
        pin_end: usize,
        is_last: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(bank) = snap.banks.get(bank_idx) else {
            return Empty.into_any_element();
        };
        let border_color = cx.theme().border;
        let radius = cx.theme().radius;

        let mut card_slice = div()
            .w_full()
            .h_full()
            .border_l_1()
            .border_r_1()
            .border_color(border_color)
            .px_3()
            .flex()
            .items_start()
            .gap_1p5()
            .children((pin_start..pin_end).filter_map(|pin_idx| {
                let pin = bank.pins.get(pin_idx)?;
                Some(self.render_pin_chip(snap, bank_idx, pin_idx, pin, cx))
            }));
        if is_last {
            card_slice = card_slice.pb_3().border_b_1().rounded_b(radius);
        }

        let mut outer = div().w_full().h_full().px_3();
        if is_last {
            outer = outer.pb_3();
        }
        outer.child(card_slice).into_any_element()
    }

    fn render_pin_chip(
        &self,
        snap: &Rc<PinPlannerSnapshot>,
        bank_idx: usize,
        pin_idx: usize,
        pin: &PhysicalPinEntry,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let is_selected = self.selected_pin.as_deref() == Some(pin.name.as_ref());
        let is_assign_mode = self.pending_assign_signal.is_some();

        let (bg, border, label_color, sub_label) = match &pin.status {
            PinStatus::Conflict(_) => (
                theme.danger.alpha(0.20),
                theme.danger,
                theme.danger,
                pin.conflict_label
                    .clone()
                    .unwrap_or_else(|| SharedString::new_static("! conflict")),
            ),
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
                SharedString::new_static("free"),
            ),
        };

        let hover_bg = if is_assign_mode && matches!(pin.status, PinStatus::Free) {
            theme.primary.alpha(0.24)
        } else {
            theme.accent
        };

        let snap_for_tooltip = snap.clone();
        let pin_name = pin.name.clone();
        let panel = self.panel.clone();

        let mut chip = div()
            .id(pin.chip_id.clone())
            .test_support()
            .w(rems(7.2))
            .h(rems(PERIPHERAL_CHIP_HEIGHT_REMS))
            .flex_shrink_0()
            .px_2()
            .py_1()
            .flex()
            .flex_col()
            .justify_center()
            .gap_0p5()
            .rounded(theme.radius)
            .bg(bg)
            .border_color(if is_selected { theme.primary } else { border })
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .tooltip(move |window, cx| {
                let text = snap_for_tooltip
                    .banks
                    .get(bank_idx)
                    .and_then(|b| b.pins.get(pin_idx))
                    .map(format_pin_tooltip)
                    .unwrap_or_default();
                crate::ui::labs_tooltip(text, window, cx)
            })
            .on_click(cx.listener(move |_, event, window, cx| {
                let _ = panel.update(cx, |panel, cx| {
                    panel.on_pin_pill_clicked(pin_name.as_ref(), event, window, cx);
                });
            }))
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .min_w_0()
                            .children(pin.capability_style.map(|style| {
                                div()
                                    .w(px(8.0))
                                    .h(px(8.0))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(style.primary_color())
                            }))
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_sm()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.foreground)
                                    .child(pin.name.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(pin.fpga_pin.clone()),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .w_full()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_xs()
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
}

impl Render for PinPlannerBoardMapView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let item_sizes = self.ensure_layout(window.rem_size());
        let bg = cx.theme().background;
        let map_view_for_resize = cx.entity().downgrade();
        let width_cell = self.viewport_width.clone();
        let layout_sig = self.layout_width_signature.clone();

        // Track actual pane width outside the scroll container so responsive column breakpoints
        // (e.g. moving Control inline with Bank A & Bank B when wide) update without re-running
        // on scroll frames.
        let width_observer = canvas(
            move |bounds, window, cx| {
                let width = bounds.size.width;
                if f32::from(width) > 1.0 {
                    width_cell.set(width);
                    let (sig, _) = compute_map_width_metrics(width, window.rem_size());
                    if layout_sig.get() != Some(sig) {
                        layout_sig.set(Some(sig));
                        let view = map_view_for_resize.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = view.update(cx, |_, cx| cx.notify());
                        });
                    }
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();

        let list = v_virtual_list(
            cx.entity(),
            "pin-planner-map-scroll",
            item_sizes,
            move |this, visible_range, _window, cx| this.render_visible_rows(visible_range, cx),
        )
        .track_scroll(&self.map_virtual_scroll)
        .size_full()
        .overflow_x_hidden()
        .smooth_scroll(&self.map_scroll);

        div()
            .id("pin-planner-map-pane")
            .test_support()
            .size_full()
            .min_w_0()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .bg(bg)
            .on_scroll(cx.listener(|this, _, _, cx| {
                let _ = this
                    .panel
                    .update(cx, |panel, cx| panel.dismiss_pin_assign_menu(cx));
            }))
            .child(width_observer)
            .child(list)
            .vertical_scrollbar(&self.map_virtual_scroll)
    }
}

pub(crate) struct PinPlannerPanel {
    focus_handle: FocusHandle,
    shared: SharedWorkspace,
    shell: WeakEntity<WorkspaceShell>,
    tab_group: Option<WeakEntity<TabGroup>>,
    pub(crate) title_hovered: Rc<Cell<bool>>,
    split_state: Entity<ResizableState>,
    board_map_view: Entity<PinPlannerBoardMapView>,
    search_input: Entity<InputState>,
    _search_subscription: Subscription,
    table_scroll: SmoothUniformListScrollHandle,
    table_h_scroll: SmoothScrollHandle,
    empty_snapshot: Rc<PinPlannerSnapshot>,
    cached_snapshot: RefCell<Option<(SnapshotCacheKey, Rc<PinPlannerSnapshot>)>>,
    cached_filtered_rows: RefCell<Option<CachedFilteredRows>>,
    history_generation: (u64, u64),
    undo_stack: Vec<PinPlannerUndoEntry>,
    redo_stack: Vec<PinPlannerUndoEntry>,
    pin_assign_menu: Option<PinAssignMenuState>,
    suppress_double_click_pin: Option<(String, Instant)>,
    pub(crate) filter: PinFilter,
    pub(crate) selected_pin: Option<String>,
    pub(crate) selected_signal: Option<String>,
    pub(crate) pending_assign_signal: Option<String>,
    pub(crate) converter_index: usize,
    selected_target_acf: Option<PathBuf>,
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

    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if active {
            WorkspaceShell::notify_non_editor_panel_activated(
                self.shell.clone(),
                cx.entity_id(),
                window,
                cx,
            );
        }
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
        cx.observe(&split_state, |this, _, cx| {
            this.pin_assign_menu = None;
            cx.notify();
        })
        .detach();
        let panel_weak = cx.weak_entity();
        let board_map_view = cx.new(|_| PinPlannerBoardMapView::new(panel_weak));
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter ports, pins, files…"));
        let search_subscription = cx.subscribe_in(
            &search_input,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.table_scroll.scroll_to_item(0, ScrollStrategy::Top);
                    cx.notify();
                }
            },
        );
        let history_generation = Self::current_history_generation(&shared);
        Self {
            focus_handle: cx.focus_handle(),
            shared,
            shell,
            tab_group: None,
            title_hovered: Rc::new(Cell::new(false)),
            split_state,
            board_map_view,
            search_input,
            _search_subscription: search_subscription,
            table_scroll: SmoothUniformListScrollHandle::default(),
            table_h_scroll: SmoothScrollHandle::default(),
            empty_snapshot: Rc::new(PinPlannerSnapshot::empty()),
            cached_snapshot: RefCell::new(None),
            cached_filtered_rows: RefCell::new(None),
            history_generation,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            pin_assign_menu: None,
            suppress_double_click_pin: None,
            filter: PinFilter::All,
            selected_pin: None,
            selected_signal: None,
            pending_assign_signal: None,
            converter_index: 0,
            selected_target_acf: None,
        }
    }

    pub(crate) fn notify_tab_group(&self, cx: &mut App) {
        if let Some(group) = &self.tab_group {
            let _ = group.update(cx, |_, cx| cx.notify());
        }
    }

    fn set_workspace_status(&self, message: impl Into<String>, cx: &mut App) {
        *self.shared.status.borrow_mut() = message.into();
        let _ = self.shell.update(cx, |_, cx| cx.notify());
    }

    #[cfg(test)]
    pub(crate) fn scroll_map_to_bank(&self, kind: PinBankKind, cx: &mut App) -> bool {
        self.board_map_view
            .update(cx, |map_view, cx| map_view.scroll_to_bank(kind, cx))
    }

    #[cfg(test)]
    pub(crate) fn scroll_map_to_pin(&self, pin_name: &str, cx: &mut App) -> bool {
        self.board_map_view
            .update(cx, |map_view, cx| map_view.scroll_to_pin(pin_name, cx))
    }

    #[cfg(test)]
    pub(crate) fn is_search_focused(&self, window: &Window, cx: &App) -> bool {
        self.search_input.focus_handle(cx).is_focused(window)
    }

    fn current_history_generation(shared: &SharedWorkspace) -> (u64, u64) {
        let analysis_gen = shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.analysis.generation())
            .unwrap_or(0);
        (shared.generation.get(), analysis_gen)
    }

    fn sync_history_generation(&mut self) {
        let current = Self::current_history_generation(&self.shared);
        if self.history_generation != current {
            self.history_generation = current;
            self.undo_stack.clear();
            self.redo_stack.clear();
            self.pin_assign_menu = None;
        }
    }

    fn record_undo_entry(&mut self, entry: PinPlannerUndoEntry) {
        self.sync_history_generation();
        self.redo_stack.clear();
        if self.undo_stack.len() >= MAX_UNDO_HISTORY {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(entry);
    }

    pub(crate) fn can_undo(&self) -> bool {
        self.history_generation == Self::current_history_generation(&self.shared)
            && !self.undo_stack.is_empty()
    }

    pub(crate) fn can_redo(&self) -> bool {
        self.history_generation == Self::current_history_generation(&self.shared)
            && !self.redo_stack.is_empty()
    }

    pub(crate) fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_history_generation();
        self.pin_assign_menu = None;
        window.focus(&self.focus_handle, cx);
        let Some(entry) = self.undo_stack.pop() else {
            return;
        };
        self.pending_assign_signal = None;
        let expected_generation = self.history_generation;
        let shell = self.shell.clone();
        let panel_entity = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| {
                if Self::current_history_generation(&shell.shared) != expected_generation {
                    return;
                }
                let current_state = {
                    let docs = shell.shared.documents.borrow();
                    docs.get(entry.file)
                        .map(|doc| (doc.read_only, doc.text.clone()))
                };
                let Some((read_only, current_text)) = current_state else {
                    *shell.shared.status.borrow_mut() =
                        "Cannot undo: target ACF file is no longer open.".to_owned();
                    cx.notify();
                    return;
                };
                if read_only {
                    *shell.shared.status.borrow_mut() =
                        "Cannot undo: target ACF file is read-only.".to_owned();
                    cx.notify();
                    return;
                }
                if current_text != entry.after_text {
                    *shell.shared.status.borrow_mut() =
                        "Cannot undo: ACF file was modified outside Pin Planner.".to_owned();
                    cx.notify();
                    let _ = panel_entity.update(cx, |panel, cx| {
                        panel.undo_stack.retain(|item| item.file != entry.file);
                        cx.notify();
                    });
                    return;
                }
                let status = format!("Undid {}", entry.description);
                if shell.apply_acf_document_edit(
                    entry.file,
                    entry.before_text.clone(),
                    status,
                    window,
                    cx,
                ) {
                    let _ = panel_entity.update(cx, |panel, cx| {
                        panel.selected_pin = entry.selected_pin_before.clone();
                        panel.selected_signal = entry.selected_signal_before.clone();
                        panel.redo_stack.push(entry);
                        panel.notify_tab_group(cx);
                        cx.notify();
                    });
                } else {
                    *shell.shared.status.borrow_mut() =
                        "Cannot undo: failed to apply ACF document edit.".to_owned();
                    cx.notify();
                    let _ = panel_entity.update(cx, |panel, cx| {
                        panel.undo_stack.push(entry);
                        cx.notify();
                    });
                }
            });
        });
        cx.notify();
    }

    pub(crate) fn redo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_history_generation();
        self.pin_assign_menu = None;
        window.focus(&self.focus_handle, cx);
        let Some(entry) = self.redo_stack.pop() else {
            return;
        };
        self.pending_assign_signal = None;
        let expected_generation = self.history_generation;
        let shell = self.shell.clone();
        let panel_entity = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| {
                if Self::current_history_generation(&shell.shared) != expected_generation {
                    return;
                }
                let current_state = {
                    let docs = shell.shared.documents.borrow();
                    docs.get(entry.file)
                        .map(|doc| (doc.read_only, doc.text.clone()))
                };
                let Some((read_only, current_text)) = current_state else {
                    *shell.shared.status.borrow_mut() =
                        "Cannot redo: target ACF file is no longer open.".to_owned();
                    cx.notify();
                    return;
                };
                if read_only {
                    *shell.shared.status.borrow_mut() =
                        "Cannot redo: target ACF file is read-only.".to_owned();
                    cx.notify();
                    return;
                }
                if current_text != entry.before_text {
                    *shell.shared.status.borrow_mut() =
                        "Cannot redo: ACF file was modified outside Pin Planner.".to_owned();
                    cx.notify();
                    let _ = panel_entity.update(cx, |panel, cx| {
                        panel.redo_stack.retain(|item| item.file != entry.file);
                        cx.notify();
                    });
                    return;
                }
                let status = format!("Redid {}", entry.description);
                if shell.apply_acf_document_edit(
                    entry.file,
                    entry.after_text.clone(),
                    status,
                    window,
                    cx,
                ) {
                    let _ = panel_entity.update(cx, |panel, cx| {
                        panel.selected_pin = entry.selected_pin_after.clone();
                        panel.selected_signal = entry.selected_signal_after.clone();
                        panel.undo_stack.push(entry);
                        panel.notify_tab_group(cx);
                        cx.notify();
                    });
                } else {
                    *shell.shared.status.borrow_mut() =
                        "Cannot redo: failed to apply ACF document edit.".to_owned();
                    cx.notify();
                    let _ = panel_entity.update(cx, |panel, cx| {
                        panel.redo_stack.push(entry);
                        cx.notify();
                    });
                }
            });
        });
        cx.notify();
    }

    /// Returns a cached live snapshot of board pins, top-level ports, and ACF constraints.
    ///
    /// Rebuilds only when workspace generation, analysis session/top ports, ACF document
    /// revisions, board selection, MIG presence, or converter index actually change.
    pub(crate) fn snapshot(&self) -> Rc<PinPlannerSnapshot> {
        let session_ref = self.shared.session.borrow();
        let Some(session) = session_ref.as_ref() else {
            *self.cached_snapshot.borrow_mut() = None;
            return self.empty_snapshot.clone();
        };

        let board = session.info.board;
        let mig_present = session
            .info
            .ip_cores
            .iter()
            .any(|ip| ip.name == "mig_7series_0");
        let documents = self.shared.documents.borrow();
        let acf_revisions = documents
            .iter()
            .filter(|doc| doc.language == Language::Acf)
            .map(|doc| (doc.id, doc.revision, doc.read_only))
            .collect::<Vec<_>>();
        let key = SnapshotCacheKey {
            generation: self.shared.generation.get(),
            analysis_generation: session.analysis.generation(),
            top_ports_revision: session.analysis.top_ports_revision(),
            external_state_revision: documents.external_state_revision(),
            board,
            mig_present,
            converter_index: self.converter_index,
            acf_revisions,
        };

        if let Some((cached_key, cached_snap)) = self.cached_snapshot.borrow().as_ref()
            && *cached_key == key
        {
            return cached_snap.clone();
        }

        let project_root = session.info.path.parent();
        let top_ports = session.analysis.top_ports();
        let acf_files = collect_acf_files(&documents, project_root);
        let built = Rc::new(build_pin_planner_snapshot(
            board,
            top_ports.as_ref(),
            &acf_files,
            mig_present,
            self.converter_index,
        ));
        *self.cached_snapshot.borrow_mut() = Some((key, built.clone()));
        built
    }

    fn filtered_row_indices(
        &self,
        snap: &PinPlannerSnapshot,
        query: SharedString,
    ) -> (Rc<Vec<usize>>, TableColumnWidths) {
        if let Some(cached) = self.cached_filtered_rows.borrow().as_ref()
            && cached.snapshot_version == snap.version
            && cached.filter == self.filter
            && cached.query == query
        {
            return (cached.indices.clone(), cached.columns);
        }
        let indices = Rc::new(snap.filtered_row_indices(self.filter, query.as_ref()));
        let columns = TableColumnWidths::compute(snap, indices.as_slice());
        *self.cached_filtered_rows.borrow_mut() = Some(CachedFilteredRows {
            snapshot_version: snap.version,
            filter: self.filter,
            query,
            indices: indices.clone(),
            columns,
        });
        (indices, columns)
    }

    pub(crate) fn set_filter(&mut self, filter: PinFilter, cx: &mut Context<Self>) {
        self.filter = filter;
        self.table_scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn on_pin_pill_clicked(
        &mut self,
        pin_name: &str,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.click_count() > 2 {
            return;
        }
        if event.click_count() == 2 {
            if let Some((suppressed_pin, at)) = self.suppress_double_click_pin.take()
                && suppressed_pin == pin_name
                && at.elapsed() < Duration::from_millis(600)
            {
                return;
            }
            self.on_pin_pill_double_clicked(pin_name, event.position(), window, cx);
            return;
        }
        self.pin_assign_menu = None;
        window.focus(&self.focus_handle, cx);
        if let Some(pending) = self.pending_assign_signal.clone() {
            self.suppress_double_click_pin = Some((pin_name.to_owned(), Instant::now()));
            self.assign_signal_to_pin(&pending, pin_name, window, cx);
        } else {
            self.selected_pin = Some(pin_name.to_owned());
            cx.notify();
        }
    }

    fn on_pin_pill_double_clicked(
        &mut self,
        pin_name: &str,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_pin = Some(pin_name.to_owned());
        self.pending_assign_signal = None;
        let snap = self.snapshot();
        let Some(pin) = snap.find_pin(pin_name) else {
            cx.notify();
            return;
        };
        match &pin.status {
            PinStatus::Free => {
                self.open_pin_assign_menu(pin_name, position, &snap, window, cx);
            }
            PinStatus::Assigned(assignment) => {
                self.pin_assign_menu = None;
                if !assignment.read_only {
                    self.unassign_signal(
                        assignment.signal.as_ref(),
                        assignment.file,
                        assignment.range,
                        false,
                        window,
                        cx,
                    );
                } else {
                    self.set_workspace_status(
                        format!(
                            "Cannot unassign \"{}\": defined in a read-only library ACF file.",
                            assignment.signal
                        ),
                        cx,
                    );
                    cx.notify();
                }
            }
            PinStatus::Conflict(entries) => {
                self.pin_assign_menu = None;
                let writable: Vec<_> = entries.iter().filter(|entry| !entry.read_only).collect();
                if writable.len() == 1 {
                    let entry = writable[0];
                    self.unassign_signal(
                        entry.signal.as_ref(),
                        entry.file,
                        entry.range,
                        false,
                        window,
                        cx,
                    );
                } else {
                    cx.notify();
                }
            }
        }
    }

    fn open_pin_assign_menu(
        &mut self,
        pin_name: &str,
        position: Point<Pixels>,
        snap: &PinPlannerSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let unassigned = snap.unassigned_signal_names.clone();
        let pin_owned = SharedString::from(pin_name.to_owned());
        let view = cx.entity();
        let action_context = self.focus_handle.clone();
        let menu = PopupMenu::build(window, cx, move |mut menu, window, _cx| {
            menu = menu
                .action_context(action_context)
                .min_w(px(180.0))
                .max_h(px(320.0))
                .scrollable(true)
                .label(format!("Assign to {pin_owned}"))
                .separator();
            if unassigned.is_empty() {
                menu = menu.item(PopupMenuItem::new("No unassigned signals").disabled(true));
            } else {
                for sig in unassigned.iter() {
                    let sig_clone = sig.clone();
                    let pin_clone = pin_owned.clone();
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new(sig.clone()).on_click(
                        window.listener_for(&view, move |this, _, window, cx| {
                            this.assign_signal_to_pin(
                                sig_clone.as_ref(),
                                pin_clone.as_ref(),
                                window,
                                cx,
                            );
                        }),
                    ));
                }
            }
            menu
        });
        menu.focus_handle(cx).focus(window, cx);
        let subscription =
            cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
                this.pin_assign_menu = None;
                window.focus(&this.focus_handle, cx);
                cx.notify();
            });
        self.pin_assign_menu = Some(PinAssignMenuState {
            position,
            menu,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn dismiss_pin_assign_menu(&mut self, cx: &mut Context<Self>) {
        if self.pin_assign_menu.take().is_some() {
            cx.notify();
        }
    }

    fn cancel_pending_assign(&mut self, cx: &mut Context<Self>) {
        self.pending_assign_signal = None;
        cx.notify();
    }

    pub(crate) fn begin_pick_pin_for(&mut self, signal: String, cx: &mut Context<Self>) {
        self.pin_assign_menu = None;
        if self.pending_assign_signal.as_deref() == Some(signal.as_str()) {
            self.pending_assign_signal = None;
        } else {
            self.selected_signal = Some(signal.clone());
            self.pending_assign_signal = Some(signal);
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
        self.sync_history_generation();
        self.pin_assign_menu = None;
        window.focus(&self.focus_handle, cx);
        let snap = self.snapshot();
        // Protect read-only library constraints: if this signal is ONLY assigned in a read-only
        // library file and has no writable assignment yet, refuse to silently duplicate it unless
        // the user is explicitly reassigning a writable mapping or assigning an unassigned port.
        let existing_writable_file = snap
            .port_rows
            .iter()
            .filter(|row| row.signal.as_ref() == signal)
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
                .any(|row| row.signal.as_ref() == signal && row.read_only);
        if has_only_readonly_mapping {
            self.set_workspace_status(
                format!("\"{signal}\" is constrained in a read-only library ACF file."),
                cx,
            );
            self.pending_assign_signal = None;
            cx.notify();
            return;
        }

        self.prune_stale_target_acf(&snap);
        let target_file =
            existing_writable_file.or_else(|| self.resolve_target_acf(&snap).map(|(id, _)| id));
        let board = snap.board;
        let side = snap.converter_side;
        let non_default_pinout = (snap.converter_index > 0).then_some(snap.converter_version);
        let default_standard = default_standard_for_board(board);
        let signal_owned = signal.to_owned();
        let pin_owned = pin_name.to_owned();
        let selected_pin_before = self.selected_pin.clone();
        let selected_signal_before = self.selected_signal.clone();
        let expected_generation = self.history_generation;

        self.pending_assign_signal = None;
        self.selected_pin = Some(pin_owned.clone());
        self.selected_signal = Some(signal_owned.clone());

        let shell = self.shell.clone();
        let panel_entity = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| {
                if Self::current_history_generation(&shell.shared) != expected_generation {
                    return;
                }
                let created_acf = target_file.is_none();
                let Some(file_id) =
                    target_file.or_else(|| shell.ensure_writable_acf_file(window, cx))
                else {
                    *shell.shared.status.borrow_mut() =
                        "Could not find or create a writable .acf file in this project.".to_owned();
                    cx.notify();
                    return;
                };
                if created_acf {
                    let panel_id = PanelId::from(panel_entity.entity_id());
                    shell.dock_area.update(cx, |area, cx| {
                        area.select_panel(panel_id, window, cx);
                    });
                    let _ = panel_entity.update(cx, |panel, cx| {
                        window.focus(&panel.focus_handle, cx);
                    });
                }
                let existing_text = {
                    let docs = shell.shared.documents.borrow();
                    let Some(doc) = docs.get(file_id) else {
                        return;
                    };
                    if doc.read_only {
                        *shell.shared.status.borrow_mut() =
                            "Cannot edit read-only library constraint file.".to_owned();
                        cx.notify();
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
                if shell.apply_acf_document_edit(
                    file_id,
                    new_text.clone(),
                    status.clone(),
                    window,
                    cx,
                ) {
                    let entry = PinPlannerUndoEntry {
                        file: file_id,
                        before_text: existing_text,
                        after_text: new_text,
                        description: status,
                        selected_pin_before,
                        selected_pin_after: Some(pin_owned),
                        selected_signal_before,
                        selected_signal_after: Some(signal_owned),
                    };
                    let _ = panel_entity.update(cx, |panel, cx| {
                        panel.record_undo_entry(entry);
                        panel.notify_tab_group(cx);
                        cx.notify();
                    });
                }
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
        self.sync_history_generation();
        self.pin_assign_menu = None;
        window.focus(&self.focus_handle, cx);
        if read_only {
            self.set_workspace_status(
                format!("Cannot unassign \"{signal}\": defined in a read-only library ACF file."),
                cx,
            );
            cx.notify();
            return;
        }
        let signal_owned = signal.to_owned();
        let selected_pin_before = self.selected_pin.clone();
        let selected_signal_before = self.selected_signal.clone();
        let expected_generation = self.history_generation;
        let shell = self.shell.clone();
        let panel_entity = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| {
                if Self::current_history_generation(&shell.shared) != expected_generation {
                    return;
                }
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
                if shell.apply_acf_document_edit(file, new_text.clone(), status.clone(), window, cx)
                {
                    let entry = PinPlannerUndoEntry {
                        file,
                        before_text: current_text,
                        after_text: new_text,
                        description: status,
                        selected_pin_before: selected_pin_before.clone(),
                        selected_pin_after: selected_pin_before,
                        selected_signal_before: selected_signal_before.clone(),
                        selected_signal_after: selected_signal_before,
                    };
                    let _ = panel_entity.update(cx, |panel, cx| {
                        panel.record_undo_entry(entry);
                        panel.notify_tab_group(cx);
                        cx.notify();
                    });
                }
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
                if let Some(file_id) = shell.ensure_writable_acf_file(window, cx) {
                    shell.open_file(file_id, window, cx);
                    *shell.shared.status.borrow_mut() =
                        "Created constraint/custom.acf for project pin edits.".to_owned();
                    cx.notify();
                    let _ = panel_entity.update(cx, |_, cx| {
                        cx.notify();
                    });
                }
            });
        });
    }

    fn prune_stale_target_acf(&mut self, snap: &PinPlannerSnapshot) {
        let Some(selected_path) = self.selected_target_acf.as_deref() else {
            return;
        };
        let documents = self.shared.documents.borrow();
        let still_present = snap.writable_acf_files.iter().any(|(id, _)| {
            documents
                .get(*id)
                .is_some_and(|doc| doc.path == selected_path)
        });
        if !still_present {
            self.selected_target_acf = None;
        }
    }

    fn resolve_target_acf<'a>(&self, snap: &'a PinPlannerSnapshot) -> Option<(FileId, &'a str)> {
        if let Some(selected_path) = self.selected_target_acf.as_deref() {
            let documents = self.shared.documents.borrow();
            if let Some((id, label)) = snap.writable_acf_files.iter().find(|(id, _)| {
                documents
                    .get(*id)
                    .is_some_and(|doc| doc.path == selected_path)
            }) {
                return Some((*id, label.as_str()));
            }
        }
        let primary = snap.primary_writable_acf()?;
        snap.writable_acf_files
            .iter()
            .find(|(id, _)| *id == primary)
            .map(|(id, label)| (*id, label.as_str()))
    }

    fn render_header(&self, snap: &PinPlannerSnapshot, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let view = cx.entity();
        let board_label = snap
            .board
            .map(|board| format!("{} · {}", board.name(), board.fpga_part()))
            .unwrap_or_else(|| "No Board Selected".to_owned());

        let active_target = self.resolve_target_acf(snap);
        let has_writable = active_target.is_some();
        let target_control: AnyElement = if let Some((selected_id, selected_label)) = active_target
        {
            let writable_entries: Vec<(FileId, String, Option<PathBuf>)> = {
                let documents = self.shared.documents.borrow();
                snap.writable_acf_files
                    .iter()
                    .map(|(id, label)| {
                        let short = strip_constraint_dir_prefix(label);
                        let path = documents.get(*id).map(|doc| doc.path.clone());
                        let duplicate_short = snap
                            .writable_acf_files
                            .iter()
                            .filter(|(_, other)| strip_constraint_dir_prefix(other) == short)
                            .count()
                            > 1;
                        let duplicate_full = snap
                            .writable_acf_files
                            .iter()
                            .filter(|(_, other)| other == label)
                            .count()
                            > 1;
                        let display = if duplicate_full
                            && let Some(parent) = path
                                .as_deref()
                                .and_then(|p| p.parent())
                                .and_then(|p| p.file_name())
                                .map(|n| n.to_string_lossy())
                        {
                            format!("{parent}/{short}")
                        } else if duplicate_short {
                            label.clone()
                        } else {
                            short.to_owned()
                        };
                        (*id, display, path)
                    })
                    .collect()
            };
            let button_label = writable_entries
                .iter()
                .find(|(id, _, _)| *id == selected_id)
                .map(|(_, display, _)| format!("Target: {display}"))
                .unwrap_or_else(|| {
                    format!("Target: {}", strip_constraint_dir_prefix(selected_label))
                });
            let readonly_files: Vec<String> = snap
                .readonly_acf_files
                .iter()
                .map(|(_, label)| strip_constraint_dir_prefix(label).to_owned())
                .collect();
            let view = view.clone();
            dropdown_button("pin-planner-target-acf", button_label, cx)
                .tooltip("Select target ACF file for new pin assignments")
                .dropdown_menu(move |mut menu, window, _| {
                    menu = menu.max_h(px(320.0)).scrollable(true);
                    for (file_id, display, path) in &writable_entries {
                        let path_clone = path.clone();
                        let is_checked = *file_id == selected_id;
                        let view = view.clone();
                        menu = menu.item(
                            PopupMenuItem::new(display.clone())
                                .checked(is_checked)
                                .on_click(window.listener_for(&view, move |this, _, _, cx| {
                                    this.selected_target_acf = path_clone.clone();
                                    cx.notify();
                                })),
                        );
                    }
                    if !readonly_files.is_empty() {
                        menu = menu.separator();
                        for label in &readonly_files {
                            menu = menu.item(
                                PopupMenuItem::new(format!("{label} (Read-only)")).disabled(true),
                            );
                        }
                    }
                    menu
                })
                .into_any_element()
        } else {
            let readonly_label = if let Some((_, lib_label)) = snap.readonly_acf_files.first() {
                format!("{} (Read-only)", strip_constraint_dir_prefix(lib_label))
            } else {
                "No writable ACF file".to_owned()
            };
            div()
                .id("pin-planner-target-acf")
                .test_support()
                .text_xs()
                .text_color(theme.warning)
                .child(readonly_label)
                .into_any_element()
        };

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
                            .px_2p5()
                            .py_1()
                            .rounded(theme.radius)
                            .bg(theme.muted)
                            .border_1()
                            .border_color(theme.border)
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(board_label),
                    )
                    .when(snap.available_converters.len() > 1, |row| {
                        let converters = snap.available_converters.clone();
                        let current_label = snap.converter_label.clone();
                        let view = view.clone();
                        row.child(
                            dropdown_button("pin-planner-converter-select", current_label, cx)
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
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        secondary_button("pin-planner-undo", "Undo", cx)
                            .disabled_flat(!self.can_undo())
                            .tooltip(
                                self.undo_stack
                                    .last()
                                    .map(|entry| format!("Undo: {}", entry.description))
                                    .unwrap_or_else(|| "Nothing to undo".to_owned()),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                this.undo(window, cx);
                            })),
                    )
                    .child(
                        secondary_button("pin-planner-redo", "Redo", cx)
                            .disabled_flat(!self.can_redo())
                            .tooltip(
                                self.redo_stack
                                    .last()
                                    .map(|entry| format!("Redo: {}", entry.description))
                                    .unwrap_or_else(|| "Nothing to redo".to_owned()),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                this.redo(window, cx);
                            })),
                    )
                    .child(target_control)
                    .when(!has_writable && snap.board.is_some(), |row| {
                        row.child(
                            primary_button("pin-planner-create-acf", "Create custom.acf", cx)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.create_writable_acf(window, cx);
                                })),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_right_pane(
        &self,
        snap: &Rc<PinPlannerSnapshot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let inspector = self.render_pin_inspector(snap, cx);
        let filter_bar = self.render_filter_bar(snap, window, cx);
        let query = self.search_input.read(cx).value();
        let (filtered_indices, columns) = self.filtered_row_indices(snap, query);
        let row_count = filtered_indices.len();
        let table_min_width = rems(columns.total_min_rems());

        const TABLE_HEADER_HEIGHT_REMS: f32 = 2.0;

        let table_header = {
            let theme = cx.theme();
            div()
                .id("pin-planner-table-header")
                .test_support()
                .w_full()
                .h(rems(TABLE_HEADER_HEIGHT_REMS))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_1p5()
                .px_2()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.title_bar)
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(
                    div()
                        .w(rems(columns.signal_rems))
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .child("Signal"),
                )
                .child(
                    div()
                        .w(rems(columns.pin_rems))
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .child("Pin"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(rems(columns.status_min_rems))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child("Status / ACF"),
                )
                .child(
                    div()
                        .id("pin-planner-table-header-actions")
                        .test_support()
                        .min_w(rems(columns.actions_rems))
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .text_right()
                        .child("Actions"),
                )
        };

        let table_body = if row_count == 0 {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(
                    div()
                        .id("pin-planner-table-empty")
                        .test_support()
                        .p_4()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("No ports or pin mappings match the active filter."),
                )
                .into_any_element()
        } else {
            let snap_for_list = snap.clone();
            let indices_for_list = filtered_indices;
            let free_pins_for_list = snap.free_pin_names.clone();
            let list = uniform_list(
                "pin-planner-table-scroll",
                row_count,
                cx.processor(move |this, range: Range<usize>, _window, cx| {
                    let mut items = Vec::with_capacity(range.len());
                    for visible_ix in range {
                        let Some(&row_idx) = indices_for_list.get(visible_ix) else {
                            continue;
                        };
                        let Some(row) = snap_for_list.port_rows.get(row_idx) else {
                            continue;
                        };
                        items.push(this.render_port_row(row, &free_pins_for_list, columns, cx));
                    }
                    items
                }),
            )
            .size_full()
            .smooth_scroll_uniform_list(&self.table_scroll);

            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(list)
                .into_any_element()
        };

        let table_section = div()
            .id("pin-planner-table-section")
            .test_support()
            .flex_1()
            .min_h_0()
            .w_full()
            .relative()
            .overflow_hidden()
            .child(
                div()
                    .id("pin-planner-table-x-scroll")
                    .size_full()
                    .flex()
                    .flex_row()
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .child(
                        div()
                            .id("pin-planner-table-content")
                            .test_support()
                            .flex_none()
                            .min_w(table_min_width)
                            .w_full()
                            .h_full()
                            .flex()
                            .flex_col()
                            .child(table_header)
                            .child(table_body),
                    )
                    .smooth_scroll(&self.table_h_scroll),
            )
            .when(row_count > 0, |d| {
                d.child(
                    div()
                        .id("pin-planner-table-v-scrollbar-host")
                        .test_support()
                        .absolute()
                        .top(rems(TABLE_HEADER_HEIGHT_REMS))
                        .right_0()
                        .bottom_0()
                        .w(px(16.0))
                        .vertical_scrollbar(self.table_scroll.scroll_handle()),
                )
            })
            .horizontal_scrollbar(self.table_h_scroll.scroll_handle());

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
            .child(table_section)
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
                let details = match &pin.status {
                    PinStatus::Free => {
                        let unassigned = snap.unassigned_signal_names.clone();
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
                                    primary_button(
                                        "pin-inspector-assign-port",
                                        "Assign Port…",
                                        cx,
                                    )
                                    .dropdown_caret(true)
                                    .dropdown_menu(move |mut menu, window, _| {
                                        menu = menu.max_h(px(320.0)).scrollable(true);
                                        for sig in unassigned.iter() {
                                            let sig_clone = sig.clone();
                                            let pin_clone = pin_name.clone();
                                            let view = view.clone();
                                            menu = menu.item(
                                                PopupMenuItem::new(sig.clone()).on_click(
                                                    window.listener_for(
                                                        &view,
                                                        move |this, _, window, cx| {
                                                            this.assign_signal_to_pin(
                                                                sig_clone.as_ref(),
                                                                pin_clone.as_ref(),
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
                            .text_xs()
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
                                            .text_base()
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
                                                pin.fpga_pin, pin.fpga_bank, pin.vcco_label
                                            )),
                                    ),
                            )
                            .child(status_badge),
                    )
                    .children(pin.capability_description.map(|desc| {
                        div()
                            .text_xs()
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
            .px_2p5()
            .py_1p5()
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
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(assignment.signal.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(assignment.source_loc.clone()),
                    )
                    .when(read_only, |row| {
                        row.child(badge("Library · Read-only", theme.primary, theme))
                    })
                    .children(attrs.iter().map(|tag| {
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded(px(3.0))
                            .bg(theme.muted)
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(tag.clone())
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        secondary_button(("pin-inspector-jump", index), "Jump to ACF", cx)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.jump_to_acf(file, range, window, cx);
                            })),
                    )
                    .when(!read_only, |row| {
                        row.child(
                            subtle_danger_button(("pin-inspector-unassign", index), "Unassign", cx)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.unassign_signal(
                                        signal.as_ref(),
                                        file,
                                        range,
                                        read_only,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_filter_bar(
        &self,
        snap: &PinPlannerSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let total = snap.port_rows.len();
        let assigned = snap.assigned_row_count;
        let unassigned = snap.unassigned_row_count;
        let conflicts = snap.conflict_row_count;

        let border_color = cx.theme().border;
        let danger = cx.theme().danger;
        let panel = cx.weak_entity();
        let conflicts_label = if conflicts > 0 {
            format!("Conflicts ({conflicts})")
        } else {
            "Conflicts".to_owned()
        };
        let filter_slider = multi_slider(
            "pin-filter-slider",
            vec![
                MultiSliderOption::new(PinFilter::All, "All", "pin-filter-all")
                    .tooltip(format!("All ports ({total})")),
                MultiSliderOption::new(PinFilter::Assigned, "Assigned", "pin-filter-assigned")
                    .tooltip(format!("Assigned ports ({assigned})")),
                MultiSliderOption::new(
                    PinFilter::Unassigned,
                    "Unassigned",
                    "pin-filter-unassigned",
                )
                .tooltip(format!("Unassigned ports ({unassigned})")),
                MultiSliderOption::new(
                    PinFilter::Conflicts,
                    conflicts_label,
                    "pin-filter-conflicts",
                )
                .tooltip(format!("Conflicting ports ({conflicts})"))
                .inactive_color((conflicts > 0).then_some(danger)),
            ],
            self.filter,
            window,
            cx,
            move |filter, _window, cx| {
                let _ = panel.update(cx, |this, cx| this.set_filter(filter, cx));
            },
        );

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
                    .flex_1()
                    .min_w(px(140.0))
                    .max_w(px(220.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(text_input(&self.search_input).cleanable(true)),
            )
            .child(filter_slider)
            .into_any_element()
    }

    fn render_port_row(
        &self,
        row: &PortRow,
        free_pins: &Rc<Vec<SharedString>>,
        columns: TableColumnWidths,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let is_selected = self.selected_signal.as_deref() == Some(row.signal.as_ref());
        let is_picking = self.pending_assign_signal.as_deref() == Some(row.signal.as_ref());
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
                .flex_shrink_0()
                .px_1p5()
                .py_0p5()
                .rounded(px(3.0))
                .bg(color.alpha(0.16))
                .text_xs()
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
                    .w(rems(columns.pin_rems))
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
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pin_color)
                            .child(assignment.pin_name.clone()),
                    )
                    .children(assignment.fpga_pin.as_ref().map(|fpga| {
                        div()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(fpga.clone())
                    }))
            }
            None => div()
                .w(rems(columns.pin_rems))
                .flex_shrink_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_xs()
                .text_color(theme.warning)
                .child("Unassigned"),
        };

        let status_cell = match row.status {
            PortRowStatus::Conflict => {
                let peers = row
                    .conflict_peers_label
                    .clone()
                    .unwrap_or_else(|| SharedString::new_static("Duplicate mapping"));
                let src = row
                    .assignment
                    .as_ref()
                    .map(|a| a.source_loc.clone())
                    .unwrap_or_default();
                div()
                    .flex_1()
                    .min_w(rems(columns.status_min_rems))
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
                            .text_xs()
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
                    .map(|a| a.source_loc.clone())
                    .unwrap_or_default();
                div()
                    .flex_1()
                    .min_w(rems(columns.status_min_rems))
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
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(src),
                    )
            }
            PortRowStatus::Assigned => {
                let assignment = row.assignment.as_ref();
                let src = assignment.map(|a| a.source_loc.clone()).unwrap_or_default();
                let tags = assignment
                    .map(PinAssignment::attribute_badges)
                    .unwrap_or(&[]);
                let has_badges = row.read_only || !tags.is_empty();
                div()
                    .flex_1()
                    .min_w(rems(columns.status_min_rems))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap_0p5()
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(src),
                    )
                    .when(has_badges, |d| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .when(row.read_only, |row_div| {
                                    row_div.child(badge("Read-only", theme.primary, theme))
                                })
                                .children(tags.iter().map(|tag| {
                                    div()
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded(px(3.0))
                                        .bg(theme.muted)
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(tag.clone())
                                })),
                        )
                    })
            }
            PortRowStatus::Unassigned => div()
                .flex_1()
                .min_w(rems(columns.status_min_rems))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("Not constrained in ACF"),
        };

        let mut actions = div()
            .min_w(rems(columns.actions_rems))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_end()
            .gap_1();

        if !row.read_only {
            let signal_for_pick = row.signal.clone();
            let pick_btn = toggle_button(
                row.pick_btn_id.clone(),
                if is_picking { "Pick…" } else { "Pick" },
                is_picking,
                cx,
            )
            .tooltip(if is_picking {
                "Click any free pin pill on the board map"
            } else {
                "Pick a pin on the visual board map"
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.begin_pick_pin_for(signal_for_pick.to_string(), cx);
            }));
            actions = actions.child(pick_btn);

            if row.assignment.is_none() && !free_pins.is_empty() {
                let signal_for_menu = row.signal.clone();
                let menu_pins = free_pins.clone();
                let view = cx.entity();
                let dropdown_btn = dropdown_button(row.dropdown_btn_id.clone(), "Assign", cx)
                    .dropdown_menu(move |mut menu, window, _| {
                        menu = menu.max_h(px(320.0)).scrollable(true);
                        for pin_name in menu_pins.iter() {
                            let sig = signal_for_menu.clone();
                            let pin = pin_name.clone();
                            let view = view.clone();
                            menu = menu.item(PopupMenuItem::new(pin_name.clone()).on_click(
                                window.listener_for(&view, move |this, _, window, cx| {
                                    this.assign_signal_to_pin(
                                        sig.as_ref(),
                                        pin.as_ref(),
                                        window,
                                        cx,
                                    );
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
            let jump_btn = icon_button(
                row.jump_btn_id.clone(),
                IconName::File,
                format!("Jump to {}", assignment.source_loc),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.jump_to_acf(file, range, window, cx);
            }));
            actions = actions.child(jump_btn);

            if !row.read_only {
                let sig = row.signal.clone();
                let unassign_btn = icon_button(
                    row.unassign_btn_id.clone(),
                    IconName::Close,
                    format!("Unassign {}", row.signal),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.unassign_signal(sig.as_ref(), file, range, false, window, cx);
                }));
                actions = actions.child(unassign_btn);
            }
        }

        div()
            .id(row.row_id.clone())
            .test_support()
            .w_full()
            .h(rems(3.1))
            .flex()
            .items_center()
            .gap_1p5()
            .px_2()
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
                this.selected_signal = Some(signal_for_select.to_string());
                if let Some(pin_name) = &pin_for_select {
                    this.selected_pin = Some(pin_name.to_string());
                }
                cx.notify();
            }))
            .child(
                div()
                    .w(rems(columns.signal_rems))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .overflow_hidden()
                    .children(dir_badge)
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .font_family(theme.mono_font_family.clone())
                            .text_sm()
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_history_generation();
        let snap = self.snapshot();
        self.prune_stale_target_acf(&snap);

        if snap.board.is_none() {
            let theme = cx.theme();
            return div()
                .id("pin-planner-region")
                .test_support()
                .key_context(PIN_PLANNER_CONTEXT)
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

        let map_key = {
            let theme = cx.theme();
            BoardMapRenderKey {
                snapshot_version: snap.version,
                selected_pin: self.selected_pin.clone(),
                pending_assign_signal: self.pending_assign_signal.clone(),
                theme_mode: theme.mode,
                font_size: theme.font_size,
            }
        };
        if self.board_map_view.read(cx).render_key.as_ref() != Some(&map_key) {
            let snap_for_map = snap.clone();
            self.board_map_view.update(cx, |map_view, cx| {
                map_view.apply_sync(snap_for_map, map_key, cx);
            });
        }

        let header = self.render_header(&snap, cx);
        let left_pane = self
            .board_map_view
            .clone()
            .cached(StyleRefinement::default().size_full())
            .into_any_element();
        let right_pane = self.render_right_pane(&snap, window, cx);
        let theme = cx.theme();
        let bg = theme.background;
        let radius = theme.radius;
        let is_dark = theme.is_dark();

        let rem_f = f32::from(window.rem_size()).max(12.0);
        let min_left_w = px(340.0);
        let min_right_w = px(240.0);
        // Reserve a comfortable initial right-pane width while letting users drag narrower
        // down to min_right_w and horizontally scroll the signal table whenever columns overflow.
        let initial_min_right_w = px((27.1 * rem_f).ceil());
        let max_connector_cols = if snap.is_v2_layout { 3 } else { 2 };
        let max_left_w = max_connector_viewport_width(max_connector_cols, window.rem_size());
        let available_w = {
            let measured = self.split_state.read(cx).container_size();
            if measured > px(1.0) {
                measured
            } else {
                (window.viewport_size().width - px(260.0)).max(min_left_w + initial_min_right_w)
            }
        };
        let initial_left_w = max_left_w.min((available_w - initial_min_right_w).max(min_left_w));

        let pin_assign_overlay = self.pin_assign_menu.as_ref().map(|menu_state| {
            let position = menu_state.position;
            let menu = menu_state.menu.clone();
            deferred(
                anchored()
                    .position(position)
                    .snap_to_window_with_margin(px(8.0))
                    .anchor(Anchor::TopLeft)
                    .child(
                        div()
                            .id("pin-planner-pin-assign-menu")
                            .test_support()
                            .occlude()
                            .rounded(radius)
                            .shadow(popup_shadow(is_dark))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                this.dismiss_pin_assign_menu(cx);
                            }))
                            .child(menu),
                    ),
            )
            .with_priority(2)
            .into_any_element()
        });

        div()
            .id("pin-planner-region")
            .test_support()
            .key_context(PIN_PLANNER_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &PinPlannerUndo, window, cx| {
                if !this.search_input.focus_handle(cx).is_focused(window) {
                    this.undo(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PinPlannerRedo, window, cx| {
                if !this.search_input.focus_handle(cx).is_focused(window) {
                    this.redo(window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.focus_handle, cx);
                }),
            )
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
                                .size(initial_left_w)
                                .size_range(min_left_w..Pixels::MAX)
                                .child(left_pane),
                        )
                        .child(
                            resizable_panel()
                                .size_range(min_right_w..Pixels::MAX)
                                .child(right_pane),
                        ),
                ),
            )
            .children(pin_assign_overlay)
            .into_any_element()
    }
}

fn render_connector_pin_number(
    pin_num: u16,
    is_selected: bool,
    is_left: bool,
    theme: &gpui_kit::component::Theme,
) -> Div {
    let label = CONNECTOR_PIN_LABELS
        .get(usize::from(pin_num))
        .copied()
        .map(SharedString::new_static)
        .unwrap_or_else(|| SharedString::from(pin_num.to_string()));
    div()
        .w(rems(1.45))
        .h(rems(1.35))
        .flex()
        .items_center()
        .justify_center()
        .when(is_left, |d| d.rounded_l(px(3.0)))
        .when(!is_left, |d| d.rounded_r(px(3.0)))
        .when(is_selected, |cell| cell.bg(theme.primary.alpha(0.24)))
        .font_family(theme.mono_font_family.clone())
        .text_xs()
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
        .child(label)
}

fn render_board_preview_card(snap: &PinPlannerSnapshot, stacked: bool, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let spec = BoardVisualSpec::for_board(snap.board, Some(snap.converter_version));
    // Use `SvgSource::Embedded` so GPUI hashes/caches the tiny static path instead of copying
    // and hashing ~39 KB of raw SVG bytes on every render.
    let svg_source = SvgSource::from(spec.asset_path);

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
            .px_2()
            .py_0p5()
            .rounded(px(4.0))
            .bg(accent.alpha(0.16))
            .border_1()
            .border_color(accent.alpha(0.65))
            .flex()
            .items_center()
            .gap_1()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.foreground)
            .child(label)
            .when(used > 0, |row| {
                row.child(
                    div()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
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
            .w(px(210.0))
            .flex()
            .items_center()
            .justify_between()
            .pl(px(16.0))
            .pr(px(8.0))
            .child(bank_callout(PinBankKind::Control))
            .child(bank_callout(PinBankKind::HeaderA))
    } else {
        div()
            .w(px(210.0))
            .flex()
            .items_center()
            .justify_between()
            .px(px(6.0))
            .child(bank_callout(PinBankKind::HeaderA))
            .child(bank_callout(PinBankKind::HeaderB))
    };

    let bottom_edge_labels = if snap.is_v2_layout {
        div()
            .w(px(210.0))
            .flex()
            .items_center()
            .justify_end()
            .pr(px(8.0))
            .child(bank_callout(PinBankKind::HeaderB))
    } else {
        div()
            .w(px(210.0))
            .flex()
            .items_center()
            .justify_between()
            .px(px(6.0))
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
                .w(px(210.0))
                .h(px(140.0))
                .rounded(theme.radius)
                .bg(theme.muted.alpha(0.35))
                .p_1p5()
                .child(svg_image(svg_source).size_full()),
        )
        .child(bottom_edge_labels);

    let type_legend = div().flex().flex_wrap().items_center().gap_1p5().children(
        snap.legend_styles
            .iter()
            .copied()
            .enumerate()
            .map(|(i, style)| {
                let mut swatch = div()
                    .id(("pin-legend-type", i))
                    .px_2()
                    .py_0p5()
                    .rounded_full()
                    .bg(style.background())
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(style.text_color())
                    .tooltip(move |window, cx| {
                        crate::ui::labs_tooltip(style.legend_tooltip(), window, cx)
                    })
                    .child(style.legend_label());
                if style == PinPillStyle::Ground {
                    swatch = swatch.border_1().border_color(theme.border.alpha(0.5));
                }
                swatch
            }),
    );

    let body = if stacked {
        div().flex().flex_col().items_center().gap_3()
    } else {
        div().flex().items_center().gap_3()
    };

    card(cx)
        .id("pin-planner-board-preview")
        .test_support()
        .w_full()
        .h_full()
        .overflow_hidden()
        .child(
            body.child(board_diagram).child(
                div()
                    .when(!stacked, |d| d.flex_1().min_w_0())
                    .when(stacked, |d| d.w_full())
                    .flex()
                    .flex_col()
                    .gap_1p5()
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme.foreground)
                                .child(snap.board.map(Board::name).unwrap_or("Alchitry Board")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!(
                                    "{orientation_hint} Double-click a free pin to assign, or an assigned pin to unassign."
                                )),
                        )
                        .child(type_legend)
                        .child(
                            div()
                                .id("pin-planner-board-preview-status")
                                .test_support()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2p5()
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
        .gap_1p5()
        .child(
            div()
                .w(px(14.0))
                .h(px(10.0))
                .rounded_full()
                .bg(color.alpha(0.22))
                .border_1()
                .border_color(color),
        )
        .child(
            div()
                .text_xs()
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
        .px_2p5()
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
        .flex_shrink_0()
        .whitespace_nowrap()
        .px_2()
        .py_0p5()
        .rounded(theme.radius)
        .bg(color.alpha(0.16))
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .child(label.to_owned())
}

fn format_fixed_slot_tooltip(
    bank_short: &str,
    connector_pin: u16,
    label: &str,
    description: &str,
) -> String {
    format!("{bank_short} Pin {connector_pin} · {label}\n{description}")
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
                "Source: {}{}",
                a.source_loc,
                if a.read_only { " (Read-only)" } else { "" }
            ));
            let attrs = a.attribute_badges();
            if !attrs.is_empty() {
                let joined = attrs
                    .iter()
                    .map(SharedString::as_ref)
                    .collect::<Vec<_>>()
                    .join(", ");
                lines.push(format!("Attributes: {joined}"));
            }
        }
        PinStatus::Conflict(items) => {
            lines.push(format!("CONFLICT ({} signals):", items.len()));
            for a in items {
                lines.push(format!("• {} ({})", a.signal, a.source_loc));
            }
        }
    }
    lines.join("\n")
}

fn strip_constraint_dir_prefix(label: &str) -> &str {
    label
        .strip_prefix("constraint/")
        .or_else(|| label.strip_prefix("constraints/"))
        .unwrap_or(label)
}
