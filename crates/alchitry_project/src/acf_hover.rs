use acf_syntax::{
    SyntaxKind as K, SyntaxNode, SyntaxToken,
    ast::{self, AstNode},
};
use alchitry_boards::{
    ARTIX7_IO_STANDARDS, Board, BoardSide, FpgaFamily, IoStandard, PinConverter, PinDirection,
    PinSlew,
};
use text_size::{TextRange, TextSize};

use crate::{HoverDeclaration, Language, WorkspaceHover};

pub(crate) fn acf_hover(
    text: &str,
    offset: TextSize,
    board: Option<Board>,
) -> Option<WorkspaceHover> {
    let parsed = acf_syntax::parse(text);
    let root = parsed.syntax_node();
    let token = token_at_hover_offset(&root, offset)?;

    for ancestor in token.parent_ancestors() {
        if let Some(attribute) = ast::Attribute::cast(ancestor.clone()) {
            return hover_attribute(&attribute, board);
        }
        if let Some(clock_group) = ast::ClockGroup::cast(ancestor) {
            return hover_clock_group(&clock_group, &token);
        }
    }

    None
}

fn token_at_hover_offset(root: &SyntaxNode, offset: TextSize) -> Option<SyntaxToken> {
    let mut best: Option<SyntaxToken> = None;
    for token in root.token_at_offset(offset) {
        if token.kind().is_trivia() {
            continue;
        }
        let range = token.text_range();
        let strictly_inside = range.start() <= offset && offset < range.end();
        if strictly_inside {
            return Some(token);
        }
        best.get_or_insert(token);
    }
    best
}

fn hover_attribute(attribute: &ast::Attribute, board: Option<Board>) -> Option<WorkspaceHover> {
    let name_token = attribute.name()?;
    let name = name_token.text();
    let value = attribute_value_text(attribute);
    let range = attribute.syntax().text_range();

    let scope = collect_scope_attributes(attribute);
    let converter = board.and_then(|board| resolve_converter(board, &scope));
    let active_standard_name = if name == "STANDARD" && !value.is_empty() {
        Some(value.as_str())
    } else {
        scope.standard.as_deref()
    };
    let active_standard = active_standard_name.and_then(|std_name| {
        if let Some(converter) = converter {
            converter.standards.iter().find(|s| s.name == std_name)
        } else {
            ARTIX7_IO_STANDARDS.iter().find(|s| s.name == std_name)
        }
    });

    let (signature, detail) = match name {
        "STANDARD" => {
            let signature = if !value.is_empty() && active_standard.is_some() {
                format!("STANDARD({value})")
            } else {
                "STANDARD(<io_standard>)".to_owned()
            };
            let mut parts = vec![
                "Sets the electrical I/O standard (signaling voltage and buffer type) for the pin. Required for every pin constraint (may be inherited from an enclosing attribute block). All pins in the same FPGA I/O bank must share a compatible VCCO voltage.".to_owned(),
            ];
            if let Some(standard) = active_standard {
                parts.push(format_io_standard_summary(standard));
            }
            parts.push(format_valid_standards(board, converter));
            (signature, parts.join("\n\n"))
        }
        "PULL" => {
            let values = if board.is_some_and(|b| b.family() == FpgaFamily::Ice40) {
                format!(
                    "Valid values ({}): UP (weak pull-up to VCCO). DOWN and KEEP are not supported on iCE40.",
                    board.unwrap().name()
                )
            } else {
                "Valid values: UP (weak pull-up to VCCO), DOWN (weak pull-down to GND), KEEP (weak bus-keeper holding the last driven logic level; Artix-7 / Vivado only).".to_owned()
            };
            (
                "PULL(UP | DOWN | KEEP)".to_owned(),
                format!(
                    "Enables an internal weak pull resistor or bus-keeper on the FPGA pin.\n\n{values}"
                ),
            )
        }
        "DRIVE" => {
            let values = if let Some(standard) = active_standard {
                match standard.drive {
                    Some(drives) => format!(
                        "Valid values for {}: {} mA.",
                        standard.name,
                        drives
                            .iter()
                            .map(u8::to_string)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    None => format!(
                        "The active STANDARD {} does not support configurable DRIVE strength.",
                        standard.name
                    ),
                }
            } else if board.is_some_and(|b| b.family() == FpgaFamily::Ice40) {
                format!(
                    "Not supported on {} (LVCMOS33 has fixed drive strength on iCE40).",
                    board.unwrap().name()
                )
            } else {
                "Valid values: integer in mA supported by the pin's STANDARD (typically 4, 8, 12, or 16 mA for LVCMOS standards on Artix-7; not configurable on iCE40).".to_owned()
            };
            (
                "DRIVE(<milliamps>)".to_owned(),
                format!(
                    "Sets the output buffer drive strength in milliamps (mA). Only valid on output or inout pins whose STANDARD supports configurable drive strength.\n\n{values}"
                ),
            )
        }
        "SLEW" => {
            let values = if let Some(standard) = active_standard {
                match standard.slew {
                    Some(slews) => {
                        let list = slews
                            .iter()
                            .map(|slew| match slew {
                                PinSlew::Slow => "SLOW",
                                PinSlew::Fast => "FAST",
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!(
                            "Valid values for {}: {list} (SLOW reduces switching noise/EMI; FAST gives steeper edges for high-speed outputs).",
                            standard.name
                        )
                    }
                    None => format!(
                        "The active STANDARD {} does not support SLEW rate control.",
                        standard.name
                    ),
                }
            } else if board.is_some_and(|b| b.family() == FpgaFamily::Ice40) {
                format!(
                    "Not supported on {} (iCE40 pins have fixed slew rate).",
                    board.unwrap().name()
                )
            } else {
                "Valid values: SLOW (reduced switching noise/EMI, default) or FAST (faster switching edges for high-speed outputs).".to_owned()
            };
            (
                "SLEW(FAST | SLOW)".to_owned(),
                format!(
                    "Controls the output switching edge rate (slew rate). Only valid on output or inout pins whose STANDARD supports slew control.\n\n{values}"
                ),
            )
        }
        "FREQUENCY" => (
            "FREQUENCY(<number><unit>)".to_owned(),
            "Declares a primary input clock on the pin with the specified frequency, emitting a create_clock timing constraint for Vivado, iCEcube2, and nextpnr.\n\nValid values: non-negative number followed by Hz, kHz, MHz, or GHz (case-insensitive), for example 100MHz, 125MHz, or 50kHz.".to_owned(),
        ),
        "DIFF_TERM" => {
            let std_note = match active_standard {
                Some(standard) if standard.diff_term => format!(
                    "The active STANDARD {} supports DIFF_TERM (requires bank VCCO {}V).",
                    standard.name, standard.vcco
                ),
                Some(standard) => format!(
                    "The active STANDARD {} does not support DIFF_TERM.",
                    standard.name
                ),
                None => "Only supported on differential input standards with matching bank VCCO (such as LVDS_25 on a 2.5V bank).".to_owned(),
            };
            (
                "DIFF_TERM(TRUE | FALSE)".to_owned(),
                format!(
                    "Enables or disables the FPGA's internal 100-ohm differential termination resistor across a differential input pair.\n\nValid values: TRUE or FALSE. {std_note}"
                ),
            )
        }
        "SIDE" => {
            let values = if let Some(board) = board {
                let mut sides = Vec::new();
                for converter in board.converters() {
                    let label = match converter.side {
                        BoardSide::Top => "TOP",
                        BoardSide::Bottom => "BOTTOM",
                    };
                    if !sides.contains(&label) {
                        sides.push(label);
                    }
                }
                format!("Valid values ({}): {}.", board.name(), sides.join(", "))
            } else {
                "Valid values: TOP or BOTTOM (board-dependent; BOTTOM is used on dual-sided boards such as Alchitry Pt V2).".to_owned()
            };
            (
                "SIDE(TOP | BOTTOM)".to_owned(),
                format!(
                    "Selects which side of the board's header connectors is used when resolving logical Alchitry pin names (such as A2, B14, C5) to physical FPGA pins.\n\n{values}"
                ),
            )
        }
        "PINOUT" => {
            let values = if let Some(board) = board {
                let mut versions = Vec::new();
                for converter in board.converters() {
                    let label = converter.version.as_str();
                    if !versions.contains(&label) {
                        versions.push(label);
                    }
                }
                format!("Valid values ({}): {}.", board.name(), versions.join(", "))
            } else {
                "Valid values: V1, V2, or PT_ALPHA (board-dependent).".to_owned()
            };
            (
                "PINOUT(<version>)".to_owned(),
                format!(
                    "Selects the Alchitry header pinout revision used when translating logical header pin names to physical FPGA package pins.\n\n{values}"
                ),
            )
        }
        "UNTIMED" => (
            "UNTIMED | UNTIMED(TRUE | FALSE)".to_owned(),
            "Marks the pin as asynchronous / untimed relative to FPGA clocks by emitting set_false_path to and from the port. Use for LEDs, buttons, switches, UART, reset, or other slow/asynchronous I/O. Cannot be combined with INPUT_DELAY or OUTPUT_DELAY on the same pin.\n\nValid values: bare UNTIMED (same as UNTIMED(TRUE)), TRUE, or FALSE (to opt out inside an enclosing UNTIMED block).".to_owned(),
        ),
        "INPUT_DELAY" => (
            "INPUT_DELAY(<clock>, [min=<time>], [max=<time>], [edge=rise|fall])".to_owned(),
            "Constrains external input arrival times relative to a reference clock port or clock name (emits set_input_delay for setup and hold analysis). Applies to input or inout ports; cannot be combined with UNTIMED.\n\nParameters: <clock> is the reference clock port or clock name; min=<time> and/or max=<time> are signed durations with unit ps, ns, or us (at least one required, e.g. min=3.3ns, max=7.2ns); optional edge=rise (default) or edge=fall.".to_owned(),
        ),
        "OUTPUT_DELAY" => (
            "OUTPUT_DELAY(<clock>, [min=<time>], [max=<time>], [edge=rise|fall])".to_owned(),
            "Constrains external output setup and hold requirements relative to a reference clock port or clock name (emits set_output_delay). Applies to output or inout ports; cannot be combined with UNTIMED.\n\nParameters: <clock> is the reference clock port or clock name; min=<time> and/or max=<time> are signed durations with unit ps, ns, or us (at least one required; negative min expresses external hold time, e.g. min=-4.5ns, max=1.5ns); optional edge=rise (default) or edge=fall.".to_owned(),
        ),
        _ => return None,
    };

    Some(WorkspaceHover {
        range,
        text: format!("attribute {name}"),
        declaration: Some(HoverDeclaration {
            line: signature,
            language: Language::Acf,
            detail: Some(detail),
        }),
    })
}

fn hover_clock_group(clock_group: &ast::ClockGroup, token: &SyntaxToken) -> Option<WorkspaceHover> {
    let is_keyword = token.kind() == K::CLOCK_GROUP_KW;
    let kind_token = clock_group.kind_token();
    let is_kind = kind_token
        .as_ref()
        .is_some_and(|kt| kt.text_range() == token.text_range());
    if !is_keyword && !is_kind {
        return None;
    }

    let range = if is_kind {
        token.text_range()
    } else {
        TextRange::new(
            token.text_range().start(),
            kind_token
                .as_ref()
                .map_or(token.text_range().end(), |kt| kt.text_range().end()),
        )
    };

    let selected_note = kind_token.as_ref().and_then(|kt| match kt.text() {
        "async" => Some(
            "async (-asynchronous): Declares that clocks in different groups have no phase relationship and paths between them are not timed.",
        ),
        "exclusive" => Some(
            "exclusive (-logically_exclusive): Declares that clocks in different groups cannot be active simultaneously in logic (for example, muxed clocks).",
        ),
        "physically_exclusive" => Some(
            "physically_exclusive (-physically_exclusive): Declares that clocks in different groups cannot physically coexist on the same clock network.",
        ),
        _ => None,
    });

    let mut detail = "Declares a clock-group timing relationship (emits set_clock_groups), telling static timing analysis not to analyze paths between clocks in different semicolon-separated groups.".to_owned();
    if let Some(note) = selected_note {
        detail.push_str("\n\n");
        detail.push_str(note);
    }
    detail.push_str("\n\nValid modes: async, exclusive, or physically_exclusive.");

    Some(WorkspaceHover {
        range,
        text: "clock_group".to_owned(),
        declaration: Some(HoverDeclaration {
            line:
                "clock_group async | exclusive | physically_exclusive { <group1>; <group2>; ... }"
                    .to_owned(),
            language: Language::Acf,
            detail: Some(detail),
        }),
    })
}

#[derive(Default)]
struct ScopeAttributes {
    pinout: Option<String>,
    side: Option<String>,
    standard: Option<String>,
}

fn collect_scope_attributes(attribute: &ast::Attribute) -> ScopeAttributes {
    let mut scope = ScopeAttributes::default();
    let mut record = |attr: &ast::Attribute| {
        let Some(name_token) = attr.name() else {
            return;
        };
        let value = attribute_value_text(attr);
        if value.is_empty() {
            return;
        }
        match name_token.text() {
            "PINOUT" if scope.pinout.is_none() => scope.pinout = Some(value),
            "SIDE" if scope.side.is_none() => scope.side = Some(value),
            "STANDARD" if scope.standard.is_none() => scope.standard = Some(value),
            _ => {}
        }
    };

    for ancestor in attribute.syntax().ancestors().skip(1) {
        if matches!(ancestor.kind(), K::PIN | K::ATTRIBUTE_BLOCK) {
            for sibling in ancestor.children().filter_map(ast::Attribute::cast) {
                record(&sibling);
            }
        }
    }
    scope
}

fn resolve_converter(board: Board, scope: &ScopeAttributes) -> Option<&'static PinConverter> {
    let converters = board.converters();
    let desired_side = scope.side.as_deref().and_then(|s| match s {
        "TOP" => Some(BoardSide::Top),
        "BOTTOM" => Some(BoardSide::Bottom),
        _ => None,
    });
    converters
        .iter()
        .copied()
        .find(|converter| {
            scope
                .pinout
                .as_deref()
                .is_none_or(|v| converter.version.as_str() == v)
                && desired_side.is_none_or(|side| converter.side == side)
        })
        .or_else(|| converters.first().copied())
}

fn attribute_value_text(attribute: &ast::Attribute) -> String {
    attribute
        .syntax()
        .children()
        .find(|node| node.kind() == K::ATTRIBUTE_VALUE)
        .map(|node| node.text().to_string())
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn format_io_standard_summary(standard: &IoStandard) -> String {
    let directions = standard
        .directions
        .iter()
        .map(|dir| match dir {
            PinDirection::Input => "Input",
            PinDirection::Output => "Output",
            PinDirection::InOut => "InOut",
        })
        .collect::<Vec<_>>()
        .join("/");

    let mut specs = vec![
        format!("VCCO {}V", standard.vcco),
        format!("directions {directions}"),
    ];
    if let Some(drives) = standard.drive {
        let list = drives
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join("/");
        specs.push(format!("drive {list} mA"));
    }
    if let Some(slews) = standard.slew {
        let list = slews
            .iter()
            .map(|slew| match slew {
                PinSlew::Slow => "SLOW",
                PinSlew::Fast => "FAST",
            })
            .collect::<Vec<_>>()
            .join("/");
        specs.push(format!("slew {list}"));
    }
    if standard.diff_term {
        specs.push("supports DIFF_TERM".to_owned());
    }
    if let Some(vref) = standard.vref {
        specs.push(format!("VREF {vref}V"));
    }
    if standard.input_any_vcco {
        specs.push("inputs allow any bank VCCO (without DIFF_TERM)".to_owned());
    }
    format!("{}: {}.", standard.name, specs.join(", "))
}

fn format_valid_standards(board: Option<Board>, converter: Option<&PinConverter>) -> String {
    if let (Some(board), Some(converter)) = (board, converter) {
        let names = converter
            .standards
            .iter()
            .map(|standard| standard.name)
            .collect::<Vec<_>>()
            .join(", ");
        format!("Valid values ({}): {names}.", board.name())
    } else {
        let names = ARTIX7_IO_STANDARDS
            .iter()
            .map(|standard| standard.name)
            .collect::<Vec<_>>()
            .join(", ");
        format!("Valid values (board-dependent): LVCMOS33 on iCE40; on Artix-7: {names}.")
    }
}

#[cfg(test)]
mod tests {
    use alchitry_boards::Board;
    use text_size::TextSize;

    use super::acf_hover;

    fn hover_at(src: &str, needle: &str, board: Option<Board>) -> String {
        let offset = src
            .find(needle)
            .unwrap_or_else(|| panic!("missing needle `{needle}`"));
        let hover = acf_hover(src, TextSize::from(offset as u32), board)
            .unwrap_or_else(|| panic!("expected hover at `{needle}`"));
        let decl = hover.declaration.expect("expected declaration hover");
        format!("{}\n{}", decl.line, decl.detail.unwrap_or_default())
    }

    #[test]
    fn covers_all_acf_attributes_and_clock_group() {
        let src = r#"
PINOUT(V2), SIDE(TOP) {
    STANDARD(LVCMOS33) {
        pin clk P14 FREQUENCY(100MHz);
        pin btn A2 PULL(UP) UNTIMED;
        pin out A3 DRIVE(12) SLEW(FAST);
        pin ft_d A4 INPUT_DELAY(ft_clk, min=3.3ns, max=7.2ns) OUTPUT_DELAY(ft_clk, min=-4.5ns, max=1.5ns);
    }
    STANDARD(LVDS_25) {
        pin rx_p B2 DIFF_TERM(TRUE);
    }
}
clock_group async {
    clk;
    ft_clk;
}
"#;
        let board = Some(Board::AuV2T35);

        let std_hover = hover_at(src, "LVCMOS33", board);
        assert!(std_hover.contains("STANDARD(LVCMOS33)"));
        assert!(std_hover.contains("VCCO 3.3V"));
        assert!(std_hover.contains("LVDS_25"));

        let drive_hover = hover_at(src, "DRIVE", board);
        assert!(drive_hover.contains("Valid values for LVCMOS33:"));
        assert!(drive_hover.contains("12"));

        let slew_hover = hover_at(src, "SLEW", board);
        assert!(slew_hover.contains("FAST"));
        assert!(slew_hover.contains("SLOW"));

        let diff_hover = hover_at(src, "DIFF_TERM", board);
        assert!(diff_hover.contains("LVDS_25 supports DIFF_TERM"));

        assert!(hover_at(src, "PINOUT", board).contains("V2"));
        assert!(hover_at(src, "SIDE", Some(Board::PtV2T100)).contains("BOTTOM"));
        assert!(hover_at(src, "FREQUENCY", board).contains("create_clock"));
        assert!(hover_at(src, "PULL", board).contains("KEEP"));
        assert!(hover_at(src, "PULL", Some(Board::CuV2)).contains("not supported on iCE40"));
        assert!(hover_at(src, "UNTIMED", board).contains("set_false_path"));
        assert!(hover_at(src, "INPUT_DELAY", board).contains("set_input_delay"));
        assert!(hover_at(src, "OUTPUT_DELAY", board).contains("set_output_delay"));

        let cg_hover = hover_at(src, "clock_group", board);
        assert!(cg_hover.contains("set_clock_groups"));
        assert!(cg_hover.contains("physically_exclusive"));

        let async_hover = hover_at(src, "async", board);
        assert!(async_hover.contains("-asynchronous"));

        // Port names inside pin statements should not be hijacked by attribute hover.
        let port_offset = src.find("btn").unwrap();
        assert!(acf_hover(src, TextSize::from(port_offset as u32), board).is_none());
    }

    #[test]
    fn cu_board_lists_only_lvcmos33_for_standard() {
        let src = "pin clk P7 STANDARD(LVCMOS33);";
        let text = hover_at(src, "STANDARD", Some(Board::CuV2));
        assert!(text.contains("Valid values (Alchitry Cu V2): LVCMOS33."));
    }
}
