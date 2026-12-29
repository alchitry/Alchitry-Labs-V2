use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};

use acf_syntax::{
    SyntaxKind, SyntaxNode,
    ast::{AstNode, Attribute, Pin as AstPin, PortName},
    parse,
};
use alchitry_boards::{Board, BoardSide, ConverterVersion, Pin as BoardPin, PinConverter};
use alchitry_diagnostics::FileId;
use alchitry_project::{
    Language,
    constraints::{PortDirection, PortType, TopPorts},
};
use gpui_kit::SharedString;
use text_size::TextRange;

use super::layout::{ConnectorRow, PinPillStyle, build_board_connector_layout};
use crate::services::document::DocumentStore;

static NEXT_SNAPSHOT_VERSION: AtomicU64 = AtomicU64::new(1);

pub(crate) fn sanitize_id(raw: &str) -> String {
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

/// One `.acf` source file loaded into the pin planner.
#[derive(Clone, Debug)]
pub(crate) struct AcfSourceFile {
    pub file: FileId,
    pub path: PathBuf,
    pub label: String,
    pub text: String,
    pub read_only: bool,
}

/// One parsed `pin <signal> <pin>` constraint with resolved attributes and source location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PinAssignment {
    pub signal: SharedString,
    pub port_name: String,
    pub pin_name: SharedString,
    pub fpga_pin: Option<SharedString>,
    pub fpga_bank: Option<u16>,
    pub file: FileId,
    pub file_label: SharedString,
    pub source_loc: SharedString,
    pub read_only: bool,
    pub range: TextRange,
    pub pin_name_range: Option<TextRange>,
    pub line: u32,
    pub standard: Option<String>,
    pub pull: Option<String>,
    pub drive: Option<String>,
    pub slew: Option<String>,
    pub frequency: Option<String>,
    pub diff_term: Option<String>,
    pub untimed: bool,
    pub input_delay: Option<String>,
    pub output_delay: Option<String>,
    pub side: BoardSide,
    pub pinout: ConverterVersion,
    pub valid_pin: bool,
    pub known_port: bool,
    attribute_badges: Vec<SharedString>,
}

impl PinAssignment {
    /// Concise attribute tags (e.g. `LVCMOS33`, `PULLDOWN`, `100MHz`, `UNTIMED`) for UI chips and tooltips.
    pub(crate) fn attribute_badges(&self) -> &[SharedString] {
        &self.attribute_badges
    }
}

fn build_attribute_badges(attrs: &InheritedAttrs) -> Vec<SharedString> {
    let mut badges = Vec::new();
    if let Some(standard) = &attrs.standard {
        badges.push(SharedString::from(standard.clone()));
    }
    if let Some(pull) = &attrs.pull {
        badges.push(match pull.as_str() {
            "UP" => SharedString::new_static("PULLUP"),
            "DOWN" => SharedString::new_static("PULLDOWN"),
            "KEEP" => SharedString::new_static("PULLKEEP"),
            other => SharedString::from(format!("PULL({other})")),
        });
    }
    if let Some(freq) = &attrs.frequency {
        badges.push(SharedString::from(freq.clone()));
    }
    if attrs.untimed {
        badges.push(SharedString::new_static("UNTIMED"));
    }
    if let Some(delay) = &attrs.input_delay {
        badges.push(SharedString::from(format!("IN_DELAY({delay})")));
    }
    if let Some(delay) = &attrs.output_delay {
        badges.push(SharedString::from(format!("OUT_DELAY({delay})")));
    }
    if let Some(drive) = &attrs.drive {
        badges.push(SharedString::from(format!("DRIVE({drive})")));
    }
    if let Some(slew) = &attrs.slew {
        badges.push(SharedString::from(format!("SLEW({slew})")));
    }
    if let Some(diff) = &attrs.diff_term {
        badges.push(SharedString::from(format!("DIFF_TERM({diff})")));
    }
    badges
}

/// Assignment state of a single physical pin on the board.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PinStatus {
    Free,
    Assigned(Box<PinAssignment>),
    Conflict(Vec<PinAssignment>),
}

/// One physical board pin inside a connector/peripheral bank group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PhysicalPinEntry {
    pub name: SharedString,
    pub fpga_pin: SharedString,
    pub chip_id: SharedString,
    pub fpga_bank: u16,
    pub vcco: Vec<&'static str>,
    pub vcco_label: SharedString,
    pub status: PinStatus,
    pub conflict_label: Option<SharedString>,
    pub capability_label: Option<&'static str>,
    pub capability_style: Option<PinPillStyle>,
    pub capability_description: Option<&'static str>,
}

/// Logical grouping of board pins for the visual pinout map.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum PinBankKind {
    HeaderA,
    HeaderB,
    Control,
    HeaderC,
    HeaderD,
    OnBoard,
    UsbSpi,
    Ddr3,
    Other,
}

impl PinBankKind {
    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::HeaderA => "Bank A",
            Self::HeaderB => "Bank B",
            Self::Control => "Control",
            Self::HeaderC => "Bank C",
            Self::HeaderD => "Bank D",
            Self::OnBoard => "On-Board",
            Self::UsbSpi => "USB & SPI",
            Self::Ddr3 => "DDR3 Memory",
            Self::Other => "Other Pins",
        }
    }

    pub(crate) const fn short_title(self) -> &'static str {
        match self {
            Self::HeaderA => "Bank A",
            Self::HeaderB => "Bank B",
            Self::Control => "Control",
            Self::HeaderC => "Bank C",
            Self::HeaderD => "Bank D",
            Self::OnBoard => "On-Board",
            Self::UsbSpi => "USB / SPI",
            Self::Ddr3 => "DDR3",
            Self::Other => "Other",
        }
    }

    pub(crate) const fn is_header(self) -> bool {
        matches!(
            self,
            Self::HeaderA | Self::HeaderB | Self::Control | Self::HeaderC | Self::HeaderD
        )
    }
}

/// A grouped bank/header of physical board pins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BoardBankGroup {
    pub kind: PinBankKind,
    pub title: &'static str,
    pub short_title: &'static str,
    pub bank_id: SharedString,
    pub subtitle: SharedString,
    pub used_label: SharedString,
    pub conflict_badge: Option<SharedString>,
    pub pin_count: Option<u16>,
    pub connector_rows: Option<Vec<ConnectorRow>>,
    /// Parallel to `connector_rows`: pre-resolved indices into `self.pins` for O(1) rendering.
    pub connector_row_pin_indices: Vec<(Option<usize>, Option<usize>)>,
    pub pins: Vec<PhysicalPinEntry>,
    pub assigned_count: usize,
    pub conflict_count: usize,
}

/// Status of a row in the Port ↔ Pin assignment table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PortRowStatus {
    Assigned,
    Unassigned,
    Conflict,
    InvalidPin,
}

/// Filter category for the Port ↔ Pin table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum PinFilter {
    #[default]
    All,
    Assigned,
    Unassigned,
    Conflicts,
}

/// One row in the Port ↔ Pin table (either a top-level leaf port or an extra ACF constraint).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PortRow {
    pub id: String,
    pub row_id: SharedString,
    pub pick_btn_id: SharedString,
    pub dropdown_btn_id: SharedString,
    pub jump_btn_id: SharedString,
    pub unassign_btn_id: SharedString,
    pub signal: SharedString,
    pub direction: Option<PortDirection>,
    pub status: PortRowStatus,
    pub assignment: Option<PinAssignment>,
    pub conflict_peers: Vec<String>,
    pub conflict_peers_label: Option<SharedString>,
    pub read_only: bool,
    search_text_lower: String,
}

/// Complete, immutable snapshot of the active project's pin plan.
#[derive(Clone, Debug)]
pub(crate) struct PinPlannerSnapshot {
    pub version: u64,
    pub board: Option<Board>,
    pub is_v2_layout: bool,
    pub legend_styles: Vec<PinPillStyle>,
    pub converter_index: usize,
    pub converter_label: SharedString,
    pub converter_side: BoardSide,
    pub converter_version: ConverterVersion,
    pub available_converters: Vec<(usize, SharedString)>,
    pub banks: Vec<BoardBankGroup>,
    pin_index: HashMap<SharedString, (usize, usize)>,
    pub port_rows: Vec<PortRow>,
    pub invalid_assignments: Vec<PinAssignment>,
    pub writable_acf_files: Vec<(FileId, String)>,
    pub readonly_acf_files: Vec<(FileId, String)>,
    pub free_pin_names: Rc<Vec<SharedString>>,
    pub unassigned_signal_names: Rc<Vec<SharedString>>,
    pub assigned_row_count: usize,
    pub unassigned_row_count: usize,
    pub conflict_row_count: usize,
    pub total_pins: usize,
    pub assigned_pin_count: usize,
    pub free_pin_count: usize,
    pub conflict_pin_count: usize,
    pub unassigned_port_count: usize,
    pub invalid_pin_count: usize,
}

impl PinPlannerSnapshot {
    pub(crate) fn empty() -> Self {
        Self {
            version: NEXT_SNAPSHOT_VERSION.fetch_add(1, Ordering::Relaxed),
            board: None,
            is_v2_layout: true,
            legend_styles: Vec::new(),
            converter_index: 0,
            converter_label: SharedString::default(),
            converter_side: BoardSide::Top,
            converter_version: ConverterVersion::V2,
            available_converters: Vec::new(),
            banks: Vec::new(),
            pin_index: HashMap::new(),
            port_rows: Vec::new(),
            invalid_assignments: Vec::new(),
            writable_acf_files: Vec::new(),
            readonly_acf_files: Vec::new(),
            free_pin_names: Rc::new(Vec::new()),
            unassigned_signal_names: Rc::new(Vec::new()),
            assigned_row_count: 0,
            unassigned_row_count: 0,
            conflict_row_count: 0,
            total_pins: 0,
            assigned_pin_count: 0,
            free_pin_count: 0,
            conflict_pin_count: 0,
            unassigned_port_count: 0,
            invalid_pin_count: 0,
        }
    }

    pub(crate) fn find_pin_location(&self, pin_name: &str) -> Option<(usize, usize)> {
        self.pin_index.get(pin_name).copied()
    }

    pub(crate) fn find_pin(&self, pin_name: &str) -> Option<&PhysicalPinEntry> {
        let (bank_idx, pin_idx) = self.find_pin_location(pin_name)?;
        self.banks.get(bank_idx)?.pins.get(pin_idx)
    }

    #[cfg(test)]
    pub(crate) fn unassigned_signals(&self) -> Vec<&str> {
        self.unassigned_signal_names
            .iter()
            .map(SharedString::as_ref)
            .collect()
    }

    pub(crate) fn primary_writable_acf(&self) -> Option<FileId> {
        self.writable_acf_files.first().map(|(id, _)| *id)
    }

    pub(crate) fn filtered_row_indices(&self, filter: PinFilter, query: &str) -> Vec<usize> {
        let query = query.trim().to_ascii_lowercase();
        let has_query = !query.is_empty();
        self.port_rows
            .iter()
            .enumerate()
            .filter(|(_, row)| match filter {
                PinFilter::All => true,
                PinFilter::Assigned => row.status == PortRowStatus::Assigned,
                PinFilter::Unassigned => row.status == PortRowStatus::Unassigned,
                PinFilter::Conflicts => {
                    matches!(
                        row.status,
                        PortRowStatus::Conflict | PortRowStatus::InvalidPin
                    )
                }
            })
            .filter(|(_, row)| !has_query || row.search_text_lower.contains(&query))
            .map(|(idx, _)| idx)
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn filtered_rows(&self, filter: PinFilter, query: &str) -> Vec<&PortRow> {
        self.filtered_row_indices(filter, query)
            .into_iter()
            .filter_map(|idx| self.port_rows.get(idx))
            .collect()
    }
}

/// Collects all `.acf` files from the workspace `DocumentStore`.
pub(crate) fn collect_acf_files(
    documents: &DocumentStore,
    project_root: Option<&Path>,
) -> Vec<AcfSourceFile> {
    let mut files = documents
        .iter()
        .filter(|doc| doc.language == Language::Acf)
        .map(|doc| {
            let label = format_acf_label(&doc.path, project_root);
            AcfSourceFile {
                file: doc.id,
                path: doc.path.clone(),
                label,
                text: doc.text.clone(),
                read_only: doc.read_only,
            }
        })
        .collect::<Vec<_>>();
    // Library files first, then user project files in deterministic path order.
    files.sort_by(|left, right| {
        left.read_only
            .cmp(&right.read_only)
            .reverse()
            .then_with(|| left.path.cmp(&right.path))
    });
    files
}

fn format_acf_label(path: &Path, project_root: Option<&Path>) -> String {
    if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
        if path.to_string_lossy().starts_with("alchitry-component:") {
            return name.to_owned();
        }
        if let Some(root) = project_root
            && let Ok(rel) = path.strip_prefix(root)
        {
            return rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
        }
        return name.to_owned();
    }
    path.display().to_string()
}

type ConverterPinLookup =
    HashMap<(BoardSide, ConverterVersion), HashMap<&'static str, &'static BoardPin>>;

fn build_converter_pin_lookup(board: Option<Board>) -> ConverterPinLookup {
    let Some(board) = board else {
        return HashMap::new();
    };
    let mut lookup = HashMap::new();
    for &converter in board.converters() {
        let map = converter
            .pins
            .iter()
            .map(|pin| (pin.name, pin))
            .collect::<HashMap<_, _>>();
        lookup
            .entry((converter.side, converter.version))
            .or_insert(map);
    }
    lookup
}

fn build_port_row_search_text(signal: &str, assignment: Option<&PinAssignment>) -> String {
    let mut out = signal.to_ascii_lowercase();
    if let Some(a) = assignment {
        out.push('\0');
        out.push_str(&a.pin_name.to_ascii_lowercase());
        out.push('\0');
        out.push_str(&a.file_label.to_ascii_lowercase());
        if let Some(fpga) = &a.fpga_pin {
            out.push('\0');
            out.push_str(&fpga.to_ascii_lowercase());
        }
        if let Some(std_name) = &a.standard {
            out.push('\0');
            out.push_str(&std_name.to_ascii_lowercase());
        }
    }
    out
}

/// Builds a complete [`PinPlannerSnapshot`] from the project board, top-level ports, and `.acf` files.
pub(crate) fn build_pin_planner_snapshot(
    board: Option<Board>,
    top_ports: Option<&TopPorts>,
    acf_files: &[AcfSourceFile],
    mig_present: bool,
    requested_converter_index: usize,
) -> PinPlannerSnapshot {
    let mut writable_acf_files = Vec::new();
    let mut readonly_acf_files = Vec::new();
    for file in acf_files {
        if file.read_only {
            readonly_acf_files.push((file.file, file.label.clone()));
        } else {
            writable_acf_files.push((file.file, file.label.clone()));
        }
    }
    writable_acf_files.sort_by(|a, b| a.1.cmp(&b.1));
    readonly_acf_files.sort_by(|a, b| a.1.cmp(&b.1));

    let converters: &[&PinConverter] = board.map(Board::converters).unwrap_or(&[]);
    let converter_index = if converters.is_empty() {
        0
    } else {
        requested_converter_index.min(converters.len() - 1)
    };
    let active_converter = converters.get(converter_index).copied();
    let available_converters = converters
        .iter()
        .enumerate()
        .map(|(index, converter)| (index, SharedString::from(format_converter_label(converter))))
        .collect::<Vec<_>>();
    let converter_label = active_converter
        .map(|converter| SharedString::from(format_converter_label(converter)))
        .unwrap_or_default();
    let converter_side = active_converter
        .map(|converter| converter.side)
        .unwrap_or(BoardSide::Top);
    let converter_version = active_converter
        .map(|converter| converter.version)
        .unwrap_or(ConverterVersion::V2);

    // Build O(1) pin lookup maps for all converters on this board.
    let converter_pin_lookup = build_converter_pin_lookup(board);

    // Flatten top-level ports into single-bit leaf signals.
    let mut leaf_ports: Vec<(SharedString, PortDirection)> = Vec::new();
    let mut top_port_directions: HashMap<String, PortDirection> = HashMap::new();
    let mut known_leaf_signals: HashSet<String> = HashSet::new();
    if let Some(top) = top_ports {
        for port in &top.ports {
            if mig_present && port.name.starts_with("ddr3_") {
                continue;
            }
            top_port_directions.insert(port.name.clone(), port.direction);
            if let Some(paths) = expand_leaf_paths(&port.name, &port.width, 4096) {
                for path in paths {
                    known_leaf_signals.insert(path.clone());
                    leaf_ports.push((SharedString::from(path), port.direction));
                }
            } else {
                known_leaf_signals.insert(port.name.clone());
                leaf_ports.push((SharedString::from(port.name.clone()), port.direction));
            }
        }
    }

    // Parse every `pin ...` statement across all `.acf` files, preserving conflicts and invalid pins.
    let mut all_assignments: Vec<PinAssignment> = Vec::new();
    for file in acf_files {
        parse_acf_assignments(
            file,
            board,
            &converter_pin_lookup,
            &known_leaf_signals,
            &top_port_directions,
            &mut all_assignments,
        );
    }

    // Group valid assignments by physical FPGA pin (for accurate conflict detection even across
    // different pinout aliases) and track invalid pins separately.
    let mut by_fpga_pin: HashMap<SharedString, Vec<PinAssignment>> = HashMap::new();
    let mut invalid_assignments: Vec<PinAssignment> = Vec::new();
    for assignment in &all_assignments {
        if assignment.valid_pin {
            let key = assignment
                .fpga_pin
                .clone()
                .unwrap_or_else(|| assignment.pin_name.clone());
            by_fpga_pin.entry(key).or_default().push(assignment.clone());
        } else {
            invalid_assignments.push(assignment.clone());
        }
    }

    // Build bank groups for the active converter, placing physical header connectors first
    // in exact board pin order and grouping remaining on-board / USB / SPI / DDR3 pins below.
    let mut banks = Vec::new();
    let mut total_pins = 0usize;
    let mut assigned_pin_count = 0usize;
    let mut free_pin_count = 0usize;
    let mut conflict_pin_count = 0usize;
    let mut is_v2_layout = converter_version != ConverterVersion::V1;
    let mut legend_styles = Vec::new();

    if let (Some(board), Some(converter)) = (board, active_converter) {
        let connector_layout = build_board_connector_layout(board, converter);
        is_v2_layout = connector_layout.is_v2;
        legend_styles = connector_layout.legend_styles;

        let active_pin_map = converter_pin_lookup.get(&(converter.side, converter.version));
        let mut claimed_pins: HashSet<&'static str> = HashSet::with_capacity(converter.pins.len());

        let make_entry = |pin: &'static BoardPin,
                          cap_label: Option<&'static str>,
                          cap_style: Option<PinPillStyle>,
                          cap_desc: Option<&'static str>| {
            let status = match by_fpga_pin.get(pin.fpga_pin) {
                None => PinStatus::Free,
                Some(list) if list.len() == 1 => PinStatus::Assigned(Box::new(list[0].clone())),
                Some(list) => PinStatus::Conflict(list.clone()),
            };
            let conflict_label = match &status {
                PinStatus::Conflict(items) => {
                    let first = items
                        .first()
                        .map(|a| a.signal.as_ref())
                        .unwrap_or("conflict");
                    Some(SharedString::from(format!(
                        "! {first} (+{})",
                        items.len().saturating_sub(1)
                    )))
                }
                _ => None,
            };
            let vcco = converter
                .bank_voltages(pin.bank)
                .map(|voltages| voltages.to_vec())
                .unwrap_or_default();
            let vcco_label = if vcco.is_empty() {
                SharedString::new_static("—")
            } else {
                SharedString::from(format!("{} V", vcco.join(" / ")))
            };
            PhysicalPinEntry {
                name: SharedString::new_static(pin.name),
                fpga_pin: SharedString::new_static(pin.fpga_pin),
                chip_id: SharedString::from(format!("pin-chip-{}", sanitize_id(pin.name))),
                fpga_bank: pin.bank,
                vcco,
                vcco_label,
                status,
                conflict_label,
                capability_label: cap_label,
                capability_style: cap_style,
                capability_description: cap_desc,
            }
        };

        for connector in connector_layout.connectors {
            let mut pins = Vec::new();
            let mut connector_row_pin_indices = Vec::with_capacity(connector.rows.len());
            let mut bank_assigned = 0usize;
            let mut bank_conflicts = 0usize;

            for row in &connector.rows {
                let mut resolve_slot = |slot: &super::layout::PhysicalPinSlot| -> Option<usize> {
                    let pin_name = slot.board_pin.as_deref()?;
                    let board_pin = active_pin_map
                        .and_then(|map| map.get(pin_name).copied())
                        .or_else(|| converter.pin(pin_name))?;
                    claimed_pins.insert(board_pin.name);
                    let entry = make_entry(
                        board_pin,
                        Some(slot.label),
                        Some(slot.style),
                        Some(slot.description),
                    );
                    total_pins += 1;
                    match &entry.status {
                        PinStatus::Free => free_pin_count += 1,
                        PinStatus::Assigned(_) => {
                            assigned_pin_count += 1;
                            bank_assigned += 1;
                        }
                        PinStatus::Conflict(_) => {
                            conflict_pin_count += 1;
                            bank_conflicts += 1;
                        }
                    }
                    let idx = pins.len();
                    pins.push(entry);
                    Some(idx)
                };
                let left_idx = resolve_slot(&row.left);
                let right_idx = resolve_slot(&row.right);
                connector_row_pin_indices.push((left_idx, right_idx));
            }

            let used = bank_assigned + bank_conflicts;
            let subtitle = SharedString::from(format!(
                "{}-pin · {used}/{} IO used",
                connector.pin_count,
                pins.len()
            ));
            let used_label = SharedString::from(format!("{used}/{} used", pins.len()));
            let conflict_badge = (bank_conflicts > 0).then(|| {
                SharedString::from(format!(
                    "{bank_conflicts} {}",
                    if bank_conflicts == 1 {
                        "conflict"
                    } else {
                        "conflicts"
                    }
                ))
            });

            banks.push(BoardBankGroup {
                kind: connector.kind,
                title: connector.title,
                short_title: connector.short_title,
                bank_id: SharedString::from(format!(
                    "pin-bank-{}",
                    sanitize_id(connector.short_title)
                )),
                subtitle,
                used_label,
                conflict_badge,
                pin_count: Some(connector.pin_count),
                connector_rows: Some(connector.rows),
                connector_row_pin_indices,
                pins,
                assigned_count: bank_assigned,
                conflict_count: bank_conflicts,
            });
        }

        // Remaining assignable pins not on a physical header connector (e.g. CLOCK, USB, SPI, DDR3).
        let mut remaining: BTreeMap<PinBankKind, Vec<PhysicalPinEntry>> = BTreeMap::new();
        for pin in converter.pins {
            if claimed_pins.contains(pin.name) {
                continue;
            }
            let kind = classify_pin(pin.name);
            let (cap_label, cap_style, cap_desc) = non_header_pin_capability(pin.name);
            remaining.entry(kind).or_default().push(make_entry(
                pin,
                Some(cap_label),
                Some(cap_style),
                Some(cap_desc),
            ));
        }

        for (kind, mut pins) in remaining {
            sort_bank_pins(kind, &mut pins);
            let mut bank_assigned = 0usize;
            let mut bank_conflicts = 0usize;
            for pin in &pins {
                total_pins += 1;
                match &pin.status {
                    PinStatus::Free => free_pin_count += 1,
                    PinStatus::Assigned(_) => {
                        assigned_pin_count += 1;
                        bank_assigned += 1;
                    }
                    PinStatus::Conflict(_) => {
                        conflict_pin_count += 1;
                        bank_conflicts += 1;
                    }
                }
            }
            let used = bank_assigned + bank_conflicts;
            let used_label = SharedString::from(format!("{used}/{} used", pins.len()));
            let conflict_badge = (bank_conflicts > 0).then(|| {
                SharedString::from(format!(
                    "{bank_conflicts} {}",
                    if bank_conflicts == 1 {
                        "conflict"
                    } else {
                        "conflicts"
                    }
                ))
            });
            banks.push(BoardBankGroup {
                kind,
                title: kind.title(),
                short_title: kind.short_title(),
                bank_id: SharedString::from(format!(
                    "pin-bank-{}",
                    sanitize_id(kind.short_title())
                )),
                subtitle: used_label.clone(),
                used_label,
                conflict_badge,
                pin_count: None,
                connector_rows: None,
                connector_row_pin_indices: Vec::new(),
                pins,
                assigned_count: bank_assigned,
                conflict_count: bank_conflicts,
            });
        }
    }

    // Build global O(1) pin lookup index and precompute free pin names (excluding DDR3).
    let mut global_pin_index = HashMap::with_capacity(total_pins);
    let mut free_pin_names = Vec::with_capacity(free_pin_count);
    for (bank_idx, bank) in banks.iter().enumerate() {
        let include_in_free = bank.kind != PinBankKind::Ddr3;
        for (pin_idx, pin) in bank.pins.iter().enumerate() {
            global_pin_index.insert(pin.name.clone(), (bank_idx, pin_idx));
            if include_in_free && matches!(pin.status, PinStatus::Free) {
                free_pin_names.push(pin.name.clone());
            }
        }
    }

    // Map signal -> assignments for building port rows cleanly.
    let mut assignments_by_signal: HashMap<SharedString, Vec<PinAssignment>> = HashMap::new();
    for assignment in &all_assignments {
        assignments_by_signal
            .entry(assignment.signal.clone())
            .or_default()
            .push(assignment.clone());
    }

    let conflict_peers_for = |assignment: &PinAssignment| -> Vec<String> {
        if !assignment.valid_pin {
            return Vec::new();
        }
        let key = assignment
            .fpga_pin
            .as_deref()
            .unwrap_or(assignment.pin_name.as_ref());
        let Some(list) = by_fpga_pin.get(key) else {
            return Vec::new();
        };
        if list.len() <= 1 {
            return Vec::new();
        }
        list.iter()
            .filter(|other| {
                !(other.file == assignment.file
                    && other.range == assignment.range
                    && other.signal == assignment.signal)
            })
            .map(|other| other.signal.to_string())
            .collect()
    };

    let mut port_rows = Vec::with_capacity(leaf_ports.len());
    let mut consumed_signals: HashSet<SharedString> = HashSet::with_capacity(leaf_ports.len());
    let mut seen_btn_keys: HashMap<String, usize> = HashMap::new();
    let mut unassigned_port_count = 0usize;
    let mut unassigned_signal_names = Vec::new();
    let mut assigned_row_count = 0usize;
    let mut unassigned_row_count = 0usize;
    let mut conflict_row_count = 0usize;

    let mut make_port_row = |id: String,
                             signal: SharedString,
                             direction: Option<PortDirection>,
                             status: PortRowStatus,
                             assignment: Option<PinAssignment>,
                             conflict_peers: Vec<String>,
                             read_only: bool| {
        match status {
            PortRowStatus::Assigned => assigned_row_count += 1,
            PortRowStatus::Unassigned => unassigned_row_count += 1,
            PortRowStatus::Conflict | PortRowStatus::InvalidPin => conflict_row_count += 1,
        }
        let base_key = sanitize_id(&signal);
        let occurrence = seen_btn_keys.entry(base_key.clone()).or_insert(0);
        let btn_key = if *occurrence == 0 {
            base_key
        } else {
            format!("{base_key}_dup_{}", *occurrence)
        };
        *occurrence += 1;

        let conflict_peers_label = (status == PortRowStatus::Conflict).then(|| {
            if conflict_peers.is_empty() {
                SharedString::new_static("Duplicate mapping")
            } else {
                SharedString::from(format!("Conflict with {}", conflict_peers.join(", ")))
            }
        });
        let search_text_lower = build_port_row_search_text(&signal, assignment.as_ref());
        let row_id = SharedString::from(format!("pin-row-{}", sanitize_id(&id)));
        let pick_btn_id = SharedString::from(format!("pin-pick-map-{btn_key}"));
        let dropdown_btn_id = SharedString::from(format!("pin-dropdown-{btn_key}"));
        let jump_btn_id = SharedString::from(format!("pin-jump-acf-{btn_key}"));
        let unassign_btn_id = SharedString::from(format!("pin-unassign-{btn_key}"));
        PortRow {
            id,
            row_id,
            pick_btn_id,
            dropdown_btn_id,
            jump_btn_id,
            unassign_btn_id,
            signal,
            direction,
            status,
            assignment,
            conflict_peers,
            conflict_peers_label,
            read_only,
            search_text_lower,
        }
    };

    for (signal, direction) in &leaf_ports {
        consumed_signals.insert(signal.clone());
        if let Some(list) = assignments_by_signal.get(signal) {
            for (index, assignment) in list.iter().enumerate() {
                let peers = conflict_peers_for(assignment);
                let status = if !assignment.valid_pin {
                    PortRowStatus::InvalidPin
                } else if !peers.is_empty() || list.len() > 1 {
                    PortRowStatus::Conflict
                } else {
                    PortRowStatus::Assigned
                };
                let id = if index == 0 {
                    format!("port:{signal}")
                } else {
                    format!("port:{signal}:dup:{index}")
                };
                port_rows.push(make_port_row(
                    id,
                    signal.clone(),
                    Some(*direction),
                    status,
                    Some(assignment.clone()),
                    peers,
                    assignment.read_only,
                ));
            }
        } else {
            unassigned_port_count += 1;
            unassigned_signal_names.push(signal.clone());
            port_rows.push(make_port_row(
                format!("port:{signal}"),
                signal.clone(),
                Some(*direction),
                PortRowStatus::Unassigned,
                None,
                Vec::new(),
                false,
            ));
        }
    }

    // Include any ACF assignments that did not match a leaf top port (for example, extra signals
    // or projects whose top module currently has parse errors).
    for (idx, assignment) in all_assignments.iter().enumerate() {
        if consumed_signals.contains(&assignment.signal) {
            continue;
        }
        let peers = conflict_peers_for(assignment);
        let dup_signal = assignments_by_signal
            .get(&assignment.signal)
            .is_some_and(|list| list.len() > 1);
        let status = if !assignment.valid_pin {
            PortRowStatus::InvalidPin
        } else if !peers.is_empty() || dup_signal {
            PortRowStatus::Conflict
        } else {
            PortRowStatus::Assigned
        };
        let direction = top_port_directions.get(&assignment.port_name).copied();
        port_rows.push(make_port_row(
            format!("acf:{}:{idx}", assignment.signal),
            assignment.signal.clone(),
            direction,
            status,
            Some(assignment.clone()),
            peers,
            assignment.read_only,
        ));
    }

    let invalid_pin_count = invalid_assignments.len();

    PinPlannerSnapshot {
        version: NEXT_SNAPSHOT_VERSION.fetch_add(1, Ordering::Relaxed),
        board,
        is_v2_layout,
        legend_styles,
        converter_index,
        converter_label,
        converter_side,
        converter_version,
        available_converters,
        banks,
        pin_index: global_pin_index,
        port_rows,
        invalid_assignments,
        writable_acf_files,
        readonly_acf_files,
        free_pin_names: Rc::new(free_pin_names),
        unassigned_signal_names: Rc::new(unassigned_signal_names),
        assigned_row_count,
        unassigned_row_count,
        conflict_row_count,
        total_pins,
        assigned_pin_count,
        free_pin_count,
        conflict_pin_count,
        unassigned_port_count,
        invalid_pin_count,
    }
}

fn non_header_pin_capability(name: &str) -> (&'static str, PinPillStyle, &'static str) {
    match name {
        "CLOCK" => (
            "CLOCK",
            PinPillStyle::Clock,
            "100 MHz on-board oscillator clock",
        ),
        "RESET" => (
            "RESET",
            PinPillStyle::Io,
            "On-board Reset button (active low)",
        ),
        "VP" => (
            "AV P",
            PinPillStyle::Analog,
            "Dedicated XADC analog input positive (VP)",
        ),
        "VN" => (
            "AV N",
            PinPillStyle::Analog,
            "Dedicated XADC analog input negative (VN)",
        ),
        n if n.starts_with("LED") => ("LED", PinPillStyle::Io, "On-board user LED"),
        n if n.starts_with("USB_") => ("USB", PinPillStyle::Config, "On-board USB FTDI interface"),
        n if n.starts_with("SPI_") => ("SPI", PinPillStyle::Config, "On-board SPI flash interface"),
        n if n.starts_with("DDR_") => ("DDR3", PinPillStyle::Io, "On-board DDR3 SDRAM interface"),
        _ => ("IO", PinPillStyle::Io, "Board IO pin"),
    }
}

fn format_converter_label(converter: &PinConverter) -> String {
    let side = match converter.side {
        BoardSide::Top => "Top",
        BoardSide::Bottom => "Bottom",
    };
    format!("{side} ({})", converter.version.as_str())
}

fn classify_pin(name: &str) -> PinBankKind {
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && bytes[1..].iter().all(u8::is_ascii_digit) {
        match bytes[0] {
            b'A' => return PinBankKind::HeaderA,
            b'B' => return PinBankKind::HeaderB,
            b'C' => return PinBankKind::HeaderC,
            b'D' => return PinBankKind::HeaderD,
            _ => {}
        }
    }
    if name.starts_with("DDR_") {
        return PinBankKind::Ddr3;
    }
    if name.starts_with("USB_") || name.starts_with("SPI_") {
        return PinBankKind::UsbSpi;
    }
    if name.starts_with("LED") || matches!(name, "CLOCK" | "RESET" | "VP" | "VN") {
        return PinBankKind::OnBoard;
    }
    PinBankKind::Other
}

fn sort_bank_pins(kind: PinBankKind, pins: &mut [PhysicalPinEntry]) {
    if kind.is_header() {
        pins.sort_by_key(|pin| {
            let num = pin.name[1..].parse::<u32>().unwrap_or(u32::MAX);
            (num, pin.name.clone())
        });
    } else if kind == PinBankKind::OnBoard {
        pins.sort_by_key(|pin| match pin.name.as_ref() {
            "CLOCK" => (0u8, 0u32, pin.name.clone()),
            "RESET" => (1, 0, pin.name.clone()),
            name if name.starts_with("LED") => {
                (2, name[3..].parse::<u32>().unwrap_or(99), pin.name.clone())
            }
            "VP" => (3, 0, pin.name.clone()),
            "VN" => (3, 1, pin.name.clone()),
            _ => (4, 0, pin.name.clone()),
        });
    }
}

fn expand_leaf_paths(name: &str, ty: &PortType, limit: u64) -> Option<Vec<String>> {
    let count = ty.bit_count()?;
    if count > limit {
        return None;
    }
    if count == 1 {
        return Some(vec![name.to_owned()]);
    }
    let mut paths = Vec::with_capacity(count as usize);
    collect_leaf_paths(name, ty, &mut paths);
    Some(paths)
}

fn collect_leaf_paths(prefix: &str, ty: &PortType, output: &mut Vec<String>) {
    match ty {
        PortType::Bits(1) => output.push(prefix.to_owned()),
        PortType::Bits(width) => {
            output.extend((0..*width).map(|index| format!("{prefix}[{index}]")));
        }
        PortType::Array(size, element) => {
            for index in 0..*size {
                collect_leaf_paths(&format!("{prefix}[{index}]"), element, output);
            }
        }
        PortType::Struct(members) => {
            for (member_name, member_type) in members {
                collect_leaf_paths(&format!("{prefix}.{member_name}"), member_type, output);
            }
        }
        PortType::Unknown => {}
    }
}

#[derive(Clone, Debug, Default)]
struct InheritedAttrs {
    standard: Option<String>,
    pull: Option<String>,
    drive: Option<String>,
    slew: Option<String>,
    frequency: Option<String>,
    diff_term: Option<String>,
    untimed: bool,
    input_delay: Option<String>,
    output_delay: Option<String>,
    side: Option<BoardSide>,
    pinout: Option<ConverterVersion>,
}

impl InheritedAttrs {
    fn apply(&mut self, attr: &Attribute) {
        let Some(name_tok) = attr.name() else {
            return;
        };
        let value = attr
            .syntax()
            .children()
            .find(|node| node.kind() == SyntaxKind::ATTRIBUTE_VALUE)
            .map(|node| node.text().to_string().trim().to_owned())
            .unwrap_or_default();
        if name_tok.text() == "UNTIMED" {
            self.untimed = value.is_empty() || value.eq_ignore_ascii_case("TRUE");
            return;
        }
        if value.is_empty() {
            return;
        }
        match name_tok.text() {
            "STANDARD" => self.standard = Some(value),
            "PULL" => self.pull = Some(value),
            "DRIVE" => self.drive = Some(value),
            "SLEW" => self.slew = Some(value),
            "FREQUENCY" => self.frequency = Some(value),
            "DIFF_TERM" => self.diff_term = Some(value),
            "INPUT_DELAY" => self.input_delay = Some(value),
            "OUTPUT_DELAY" => self.output_delay = Some(value),
            "SIDE" => {
                self.side = match value.as_str() {
                    "TOP" => Some(BoardSide::Top),
                    "BOTTOM" => Some(BoardSide::Bottom),
                    _ => self.side,
                };
            }
            "PINOUT" => {
                self.pinout = match value.as_str() {
                    "V1" => Some(ConverterVersion::V1),
                    "V2" => Some(ConverterVersion::V2),
                    "PT_ALPHA" => Some(ConverterVersion::PtAlpha),
                    _ => self.pinout,
                };
            }
            _ => {}
        }
    }
}

struct LineIndex {
    newline_offsets: Vec<usize>,
}

impl LineIndex {
    fn new(text: &str) -> Self {
        let newline_offsets = text
            .as_bytes()
            .iter()
            .enumerate()
            .filter_map(|(idx, &b)| (b == b'\n').then_some(idx))
            .collect();
        Self { newline_offsets }
    }

    fn line_at(&self, byte_offset: usize) -> u32 {
        (self.newline_offsets.partition_point(|&nl| nl < byte_offset) + 1) as u32
    }
}

fn parse_acf_assignments(
    file: &AcfSourceFile,
    board: Option<Board>,
    converter_pin_lookup: &ConverterPinLookup,
    known_leaf_signals: &HashSet<String>,
    top_port_directions: &HashMap<String, PortDirection>,
    output: &mut Vec<PinAssignment>,
) {
    let parsed = parse(&file.text);
    let root = parsed.tree().syntax().clone();
    let line_index = LineIndex::new(&file.text);
    let file_label = SharedString::from(file.label.clone());
    let default_version = board
        .and_then(|b| b.converters().first().map(|c| c.version))
        .unwrap_or(ConverterVersion::V2);
    walk_acf_node(
        file,
        &file_label,
        &line_index,
        &root,
        &InheritedAttrs::default(),
        board,
        default_version,
        converter_pin_lookup,
        known_leaf_signals,
        top_port_directions,
        output,
    );
}

#[allow(clippy::too_many_arguments)]
fn walk_acf_node(
    file: &AcfSourceFile,
    file_label: &SharedString,
    line_index: &LineIndex,
    node: &SyntaxNode,
    inherited: &InheritedAttrs,
    board: Option<Board>,
    default_version: ConverterVersion,
    converter_pin_lookup: &ConverterPinLookup,
    known_leaf_signals: &HashSet<String>,
    top_port_directions: &HashMap<String, PortDirection>,
    output: &mut Vec<PinAssignment>,
) {
    for child in node.children() {
        match child.kind() {
            SyntaxKind::ATTRIBUTE_BLOCK => {
                let mut effective = inherited.clone();
                for attr in child.children().filter_map(Attribute::cast) {
                    effective.apply(&attr);
                }
                walk_acf_node(
                    file,
                    file_label,
                    line_index,
                    &child,
                    &effective,
                    board,
                    default_version,
                    converter_pin_lookup,
                    known_leaf_signals,
                    top_port_directions,
                    output,
                );
            }
            SyntaxKind::PIN => {
                let Some(pin_node) = AstPin::cast(child) else {
                    continue;
                };
                let Some(port_node) = pin_node.port() else {
                    continue;
                };
                let Some((port_name, signal)) = format_port_name(&port_node) else {
                    continue;
                };
                let Some(pin_name) = pin_node.pin() else {
                    continue;
                };
                let mut effective = inherited.clone();
                for attr in pin_node.attributes() {
                    effective.apply(&attr);
                }

                let side = effective.side.unwrap_or(BoardSide::Top);
                let pinout = effective.pinout.unwrap_or(default_version);

                let resolved: Option<&'static BoardPin> = board.and_then(|_| {
                    converter_pin_lookup
                        .get(&(side, pinout))
                        .and_then(|pins| pins.get(pin_name.as_str()).copied())
                });
                let valid_pin = board.is_none() || resolved.is_some();
                let range = pin_node.syntax().text_range();
                let line = line_index.line_at(usize::from(range.start()));
                let known_port = known_leaf_signals.contains(&signal)
                    || top_port_directions.contains_key(&port_name);
                let attribute_badges = build_attribute_badges(&effective);
                let source_loc = SharedString::from(format!("{file_label}:{line}"));

                output.push(PinAssignment {
                    signal: SharedString::from(signal),
                    port_name,
                    pin_name: SharedString::from(pin_name),
                    fpga_pin: resolved.map(|p| SharedString::new_static(p.fpga_pin)),
                    fpga_bank: resolved.map(|p| p.bank),
                    file: file.file,
                    file_label: file_label.clone(),
                    source_loc,
                    read_only: file.read_only,
                    range,
                    pin_name_range: pin_node.pin_range(),
                    line,
                    standard: effective.standard,
                    pull: effective.pull,
                    drive: effective.drive,
                    slew: effective.slew,
                    frequency: effective.frequency,
                    diff_term: effective.diff_term,
                    untimed: effective.untimed,
                    input_delay: effective.input_delay,
                    output_delay: effective.output_delay,
                    side,
                    pinout,
                    valid_pin,
                    known_port,
                    attribute_badges,
                });
            }
            _ => {}
        }
    }
}

fn format_port_name(port: &PortName) -> Option<(String, String)> {
    let segments = port.segments();
    let first = segments.first()?;
    let mut formatted = first.name.clone();
    for idx in &first.indices {
        formatted.push_str(&format!("[{idx}]"));
    }
    for segment in segments.iter().skip(1) {
        formatted.push('.');
        formatted.push_str(&segment.name);
        for idx in &segment.indices {
            formatted.push_str(&format!("[{idx}]"));
        }
    }
    Some((first.name.clone(), formatted))
}

#[cfg(test)]
pub(crate) fn line_number_at(text: &str, byte_offset: usize) -> u32 {
    let mut offset = byte_offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    (text[..offset].bytes().filter(|&b| b == b'\n').count() + 1) as u32
}

/// Inserts or updates a `pin <signal> <new_pin>;` mapping in a writable `.acf` file's text.
///
/// - If `signal` already has a `pin` statement in `text`, replaces its pin name in-place so
///   surrounding attributes (`FREQUENCY`, `PULL`, etc.) and comments are preserved.
/// - Otherwise inserts a clean `pin <signal> <new_pin>;` statement inside an existing matching
///   `STANDARD(...)` block, or appends a new `STANDARD(...)` block if none exists.
pub(crate) fn assign_pin_in_acf(
    text: &str,
    signal: &str,
    new_pin: &str,
    default_standard: &str,
    side: BoardSide,
    pinout: Option<ConverterVersion>,
) -> String {
    let parsed = parse(text);
    let root = parsed.tree().syntax().clone();

    // 1. Update an existing `pin <signal> ...` statement in this file if present.
    let existing = parsed.tree().pins().find(|pin_node| {
        pin_node
            .port()
            .and_then(|port| format_port_name(&port))
            .is_some_and(|(_, formatted)| formatted == signal)
    });
    if let Some(pin_node) = existing {
        if let Some(pin_range) = pin_node.pin_range() {
            let start = usize::from(pin_range.start());
            let end = usize::from(pin_range.end());
            if start <= end && end <= text.len() {
                let mut updated = String::with_capacity(text.len() + new_pin.len());
                updated.push_str(&text[..start]);
                updated.push_str(new_pin);
                updated.push_str(&text[end..]);
                return updated;
            }
        }
        let range = pin_node.syntax().text_range();
        let start = usize::from(range.start());
        let end = usize::from(range.end());
        if start <= end && end <= text.len() {
            let mut updated = String::with_capacity(text.len() + signal.len() + new_pin.len() + 8);
            updated.push_str(&text[..start]);
            updated.push_str(&format!("pin {signal} {new_pin};"));
            updated.push_str(&text[end..]);
            return updated;
        }
    }

    // 2. Otherwise insert into an existing compatible `STANDARD(...)` attribute block.
    if let Some(block) = find_target_standard_block(&root, default_standard, side, pinout)
        && let Some(r_brace) = block
            .children_with_tokens()
            .filter_map(|el| el.into_token())
            .filter(|tok| tok.kind() == SyntaxKind::R_BRACE)
            .last()
    {
        let brace_pos = usize::from(r_brace.text_range().start());
        let indent = detect_block_indent(text, &block);
        let prefix = &text[..brace_pos];
        // Determine where the closing brace's line starts so we insert right before it.
        let line_start = prefix.rfind('\n').map_or(0, |nl| nl + 1);
        let before_brace_on_line = &text[line_start..brace_pos];
        let insert_pos = if before_brace_on_line.chars().all(|c| c == ' ' || c == '\t') {
            line_start
        } else {
            brace_pos
        };
        let needs_leading_newline = insert_pos > 0 && !text[..insert_pos].ends_with('\n');

        let mut updated = String::with_capacity(text.len() + signal.len() + new_pin.len() + 24);
        updated.push_str(&text[..insert_pos]);
        if needs_leading_newline {
            updated.push('\n');
        }
        updated.push_str(&indent);
        updated.push_str(&format!("pin {signal} {new_pin};\n"));
        updated.push_str(&text[insert_pos..]);
        return updated;
    }

    // 3. No compatible block found: append a clean STANDARD(...) block.
    let mut header_parts = Vec::new();
    if let Some(version) = pinout {
        header_parts.push(format!("PINOUT({})", version.as_str()));
    }
    header_parts.push(format!("STANDARD({default_standard})"));
    if side == BoardSide::Bottom {
        header_parts.push("SIDE(BOTTOM)".to_owned());
    }
    let block_header = header_parts.join(", ");

    let mut updated = text.to_owned();
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    if !updated.trim().is_empty() && !updated.ends_with("\n\n") {
        updated.push('\n');
    }
    updated.push_str(&format!(
        "{block_header} {{\n    pin {signal} {new_pin};\n}}\n"
    ));
    updated
}

/// Removes a `pin <signal> ...` statement from a writable `.acf` file's text.
///
/// Returns `Some(updated_text)` when a matching statement was removed, or `None` if not found.
pub(crate) fn unassign_pin_in_acf(
    text: &str,
    signal: &str,
    target_range: Option<TextRange>,
) -> Option<String> {
    let parsed = parse(text);
    let target = if let Some(range) = target_range {
        parsed
            .tree()
            .pins()
            .find(|pin| pin.syntax().text_range() == range)
    } else {
        None
    }
    .or_else(|| {
        parsed
            .tree()
            .pins()
            .filter(|pin| {
                pin.port()
                    .and_then(|port| format_port_name(&port))
                    .is_some_and(|(_, formatted)| formatted == signal)
            })
            .last()
    })?;

    let range = target.syntax().text_range();
    let mut start = usize::from(range.start()).min(text.len());
    let mut end = usize::from(range.end()).min(text.len());

    // Include leading horizontal whitespace if the pin is the first non-space token on its line.
    let line_start = text[..start].rfind('\n').map_or(0, |nl| nl + 1);
    if text[line_start..start]
        .chars()
        .all(|c| c == ' ' || c == '\t')
    {
        start = line_start;
    }

    // Consume trailing horizontal spaces and a single trailing newline if the node did not
    // already absorb it.
    if !text[start..end].ends_with('\n') {
        let rest = &text[end..];
        let mut advance = 0usize;
        for ch in rest.chars() {
            match ch {
                ' ' | '\t' | '\r' => advance += ch.len_utf8(),
                '\n' => {
                    advance += 1;
                    break;
                }
                _ => {
                    advance = 0;
                    break;
                }
            }
        }
        end += advance;
    }

    let mut updated = String::with_capacity(text.len().saturating_sub(end - start));
    updated.push_str(&text[..start]);
    updated.push_str(&text[end..]);
    Some(updated)
}

fn find_target_standard_block(
    root: &SyntaxNode,
    default_standard: &str,
    side: BoardSide,
    pinout: Option<ConverterVersion>,
) -> Option<SyntaxNode> {
    let mut fallback: Option<SyntaxNode> = None;
    let mut exact: Option<SyntaxNode> = None;
    for child in root.children() {
        if child.kind() != SyntaxKind::ATTRIBUTE_BLOCK {
            continue;
        }
        let mut attrs = InheritedAttrs::default();
        for attr in child.children().filter_map(Attribute::cast) {
            attrs.apply(&attr);
        }
        let Some(std_name) = attrs.standard.as_deref() else {
            continue;
        };
        let block_side = attrs.side.unwrap_or(BoardSide::Top);
        if block_side != side {
            continue;
        }
        if let Some(expected_pinout) = pinout {
            if attrs.pinout != Some(expected_pinout) {
                continue;
            }
        } else if attrs.pinout.is_some() {
            continue;
        }
        if std_name == default_standard {
            exact = Some(child);
        } else {
            fallback = Some(child);
        }
    }
    exact.or(fallback)
}

fn detect_block_indent(text: &str, block: &SyntaxNode) -> String {
    for child in block.children() {
        if child.kind() == SyntaxKind::PIN {
            let start = usize::from(child.text_range().start()).min(text.len());
            let line_start = text[..start].rfind('\n').map_or(0, |nl| nl + 1);
            let leading = &text[line_start..start];
            if !leading.is_empty() && leading.chars().all(|c| c == ' ' || c == '\t') {
                return leading.to_owned();
            }
        }
    }
    "    ".to_owned()
}

/// Picks the default IO standard name for a board when inserting new pin constraints.
pub(crate) fn default_standard_for_board(board: Option<Board>) -> &'static str {
    let _ = board;
    "LVCMOS33"
}

#[cfg(test)]
mod tests {
    use alchitry_boards::{Board, BoardSide, ConverterVersion};
    use alchitry_diagnostics::FileId;
    use alchitry_project::constraints::{PortDirection, PortType, TopPort, TopPorts};
    use text_size::{TextRange, TextSize};

    use super::*;

    fn top_port(name: &str, direction: PortDirection, width: PortType) -> TopPort {
        TopPort {
            name: name.to_owned(),
            direction,
            width,
            file: FileId(0),
            range: TextRange::empty(TextSize::from(0)),
        }
    }

    fn acf_file(id: u32, label: &str, text: &str, read_only: bool) -> AcfSourceFile {
        AcfSourceFile {
            file: FileId(id),
            path: PathBuf::from(label),
            label: label.to_owned(),
            text: text.to_owned(),
            read_only,
        }
    }

    #[test]
    fn snapshot_tracks_assigned_unassigned_and_conflicts_across_boards() {
        let top = TopPorts {
            ports: vec![
                top_port("clk", PortDirection::Input, PortType::Bits(1)),
                top_port("led", PortDirection::Output, PortType::Bits(8)),
                top_port("extra_out", PortDirection::Output, PortType::Bits(1)),
            ],
        };
        let lib_acf = acf_file(
            1,
            "alchitry.acf",
            "STANDARD(LVCMOS33), SIDE(TOP) {\n    pin clk CLOCK FREQUENCY(100MHz)\n    pin led[0] LED0\n    pin led[1] LED1\n}\n",
            true,
        );
        let user_acf = acf_file(
            2,
            "constraint/custom.acf",
            "STANDARD(LVCMOS33) {\n    pin extra_out LED0 PULL(DOWN)\n    pin led[2] NO_SUCH_PIN\n}\n",
            false,
        );

        for board in [Board::AuV2T35, Board::CuV2, Board::PtV2T100] {
            let snap = build_pin_planner_snapshot(
                Some(board),
                Some(&top),
                &[lib_acf.clone(), user_acf.clone()],
                false,
                0,
            );
            assert_eq!(snap.board, Some(board));
            assert!(snap.is_v2_layout);
            assert!(snap.banks.iter().any(|b| b.kind == PinBankKind::HeaderA
                && b.connector_rows.as_ref().is_some_and(|r| r.len() == 40)));
            assert!(snap.banks.iter().any(|b| b.kind == PinBankKind::HeaderB
                && b.connector_rows.as_ref().is_some_and(|r| r.len() == 40)));
            assert!(snap.banks.iter().any(|b| b.kind == PinBankKind::Control
                && b.connector_rows.as_ref().is_some_and(|r| r.len() == 25)));
            assert!(snap.banks.iter().any(|b| b.kind == PinBankKind::OnBoard));
            if board == Board::PtV2T100 {
                assert!(snap.find_pin("C29").is_some());
                assert!(snap.available_converters.len() >= 2);
            }

            // CLOCK and LED1 are cleanly assigned; LED0 has a conflict between led[0] and extra_out.
            assert_eq!(snap.conflict_pin_count, 1, "board {board}");
            let led0 = snap.find_pin("LED0").expect("LED0 exists");
            match &led0.status {
                PinStatus::Conflict(items) => {
                    assert_eq!(items.len(), 2);
                    assert!(items.iter().any(|a| a.signal == "led[0]" && a.read_only));
                    assert!(
                        items
                            .iter()
                            .any(|a| a.signal == "extra_out" && !a.read_only)
                    );
                }
                other => panic!("expected Conflict on LED0 for {board}, got {other:?}"),
            }

            let clk = snap.find_pin("CLOCK").expect("CLOCK exists");
            match &clk.status {
                PinStatus::Assigned(a) => {
                    assert_eq!(a.signal, "clk");
                    assert_eq!(a.frequency.as_deref(), Some("100MHz"));
                    assert_eq!(a.standard.as_deref(), Some("LVCMOS33"));
                    assert!(a.read_only);
                }
                other => panic!("expected Assigned on CLOCK, got {other:?}"),
            }

            // led[2] mapped to NO_SUCH_PIN is tracked as invalid.
            assert_eq!(snap.invalid_pin_count, 1);
            assert_eq!(snap.invalid_assignments[0].signal, "led[2]");
            assert_eq!(snap.invalid_assignments[0].pin_name, "NO_SUCH_PIN");

            // led[3]..led[7] are unassigned (5 bits).
            assert_eq!(snap.unassigned_port_count, 5);
            assert_eq!(
                snap.unassigned_signals(),
                vec!["led[3]", "led[4]", "led[5]", "led[6]", "led[7]"]
            );

            // Library constraint is read-only; project constraint is writable.
            assert_eq!(snap.readonly_acf_files.len(), 1);
            assert_eq!(snap.writable_acf_files.len(), 1);
            assert_eq!(snap.primary_writable_acf(), Some(FileId(2)));
        }
    }

    #[test]
    fn assign_and_unassign_acf_edits_parse_cleanly_and_preserve_structure() {
        let initial = "// User pins\nSTANDARD(LVCMOS33) {\n    pin btn A3 PULL(DOWN)\n}\n";

        // 1. Insert a new pin into the existing STANDARD(LVCMOS33) block.
        let inserted = assign_pin_in_acf(initial, "led[0]", "A4", "LVCMOS33", BoardSide::Top, None);
        assert!(
            parse(&inserted).errors().is_empty(),
            "inserted ACF should parse cleanly: {inserted}"
        );
        assert!(inserted.contains("    pin led[0] A4;"));
        assert!(inserted.contains("pin btn A3 PULL(DOWN)"));

        // 2. Update existing `btn` pin without losing `PULL(DOWN)`.
        let reassigned =
            assign_pin_in_acf(&inserted, "btn", "B5", "LVCMOS33", BoardSide::Top, None);
        assert!(
            parse(&reassigned).errors().is_empty(),
            "reassigned ACF should parse cleanly: {reassigned}"
        );
        assert!(reassigned.contains("pin btn B5 PULL(DOWN)"));
        assert!(!reassigned.contains("pin btn A3"));

        // 3. Remove `led[0]` cleanly.
        let removed = unassign_pin_in_acf(&reassigned, "led[0]", None).expect("removed led[0]");
        assert!(
            parse(&removed).errors().is_empty(),
            "after removal ACF should parse cleanly: {removed}"
        );
        assert!(!removed.contains("led[0]"));
        assert!(removed.contains("pin btn B5 PULL(DOWN)"));

        // 4. Insert into an empty/comment-only file creates a STANDARD block.
        let from_empty = assign_pin_in_acf(
            "// Pin and clock constraints\n",
            "sig_a",
            "A9",
            "LVCMOS33",
            BoardSide::Bottom,
            Some(ConverterVersion::V2),
        );
        assert!(
            parse(&from_empty).errors().is_empty(),
            "from_empty ACF should parse cleanly: {from_empty}"
        );
        assert!(from_empty.contains("PINOUT(V2), STANDARD(LVCMOS33), SIDE(BOTTOM) {"));
        assert!(from_empty.contains("    pin sig_a A9;"));
    }

    #[test]
    fn readonly_library_constraints_are_flagged_and_protected() {
        let top = TopPorts {
            ports: vec![top_port("clk", PortDirection::Input, PortType::Bits(1))],
        };
        let lib_acf = acf_file(
            10,
            "alchitry.acf",
            "STANDARD(LVCMOS33) {\n    pin clk CLOCK\n}\n",
            true,
        );
        let snap =
            build_pin_planner_snapshot(Some(Board::AuV2T35), Some(&top), &[lib_acf], false, 0);
        assert!(snap.primary_writable_acf().is_none());
        assert_eq!(snap.readonly_acf_files.len(), 1);
        assert_eq!(snap.port_rows.len(), 1);
        assert!(snap.port_rows[0].read_only);
        assert_eq!(snap.port_rows[0].status, PortRowStatus::Assigned);
    }

    #[test]
    fn snapshot_accounts_for_every_converter_pin_exactly_once_across_all_boards() {
        for board in alchitry_boards::BOARDS {
            for (idx, converter) in board.converters().iter().enumerate() {
                let snap = build_pin_planner_snapshot(Some(board), None, &[], false, idx);
                assert_eq!(
                    snap.total_pins,
                    converter.pins.len(),
                    "pin count mismatch for {board} {}",
                    converter.name
                );
                let mut seen = HashSet::new();
                for bank in &snap.banks {
                    for pin in &bank.pins {
                        assert!(
                            seen.insert(pin.name.clone()),
                            "duplicate pin {} in {board} {}",
                            pin.name,
                            converter.name
                        );
                    }
                }
                for pin in converter.pins {
                    assert!(
                        seen.contains(pin.name),
                        "missing pin {} in {board} {}",
                        pin.name,
                        converter.name
                    );
                }
            }
        }
    }

    #[test]
    fn filtered_rows_and_precomputed_indices_handle_large_pin_sets() {
        let board = Board::AuV2T35;
        let converter = board.converters()[0];
        let mut acf = String::from("STANDARD(LVCMOS33) {\n");
        let mut ports = Vec::new();
        for (idx, pin) in converter.pins.iter().take(120).enumerate() {
            let sig = format!("bus[{idx}]");
            acf.push_str(&format!("    pin {sig} {};\n", pin.name));
        }
        acf.push_str("    pin bus[0] A3;\n"); // deliberate duplicate signal
        acf.push_str("}\n");

        ports.push(top_port("bus", PortDirection::Output, PortType::Bits(128)));
        let top = TopPorts { ports };
        let file = acf_file(1, "constraint/big.acf", &acf, false);
        let snap = build_pin_planner_snapshot(Some(board), Some(&top), &[file], false, 0);

        assert_eq!(snap.unassigned_row_count, 8);
        assert!(snap.conflict_row_count >= 2);
        assert_eq!(snap.filtered_rows(PinFilter::Unassigned, "").len(), 8);
        assert_eq!(snap.filtered_rows(PinFilter::All, "bus[119]").len(), 1);
        let fpga_matches = snap.filtered_rows(PinFilter::All, converter.pins[50].fpga_pin);
        assert!(
            fpga_matches
                .iter()
                .any(|row| row.signal.as_ref() == "bus[50]"),
            "searching by FPGA pin should match bus[50]"
        );

        // Verify duplicate signal rows receive distinct button IDs while preserving the base ID
        // on the first occurrence.
        let bus0_rows: Vec<&PortRow> = snap
            .port_rows
            .iter()
            .filter(|r| r.signal.as_ref() == "bus[0]")
            .collect();
        assert_eq!(bus0_rows.len(), 2);
        assert_eq!(bus0_rows[0].pick_btn_id.as_ref(), "pin-pick-map-bus_0_");
        assert_ne!(bus0_rows[0].pick_btn_id, bus0_rows[1].pick_btn_id);

        // Verify LineIndex matches line_number_at for every assignment.
        for row in &snap.port_rows {
            if let Some(a) = &row.assignment {
                assert_eq!(a.line, line_number_at(&acf, usize::from(a.range.start())));
                assert!(snap.find_pin(&a.pin_name).is_some());
            }
        }
    }
}
