use std::fmt::Write as _;

use alchitry_boards::Board;

use crate::{ConstraintSet, PinConstraint, PinPull, PortPath, PortType, Selector, TopPorts};

/// Default Vivado bitstream and configuration XDC snippet injected into `alchitry.xdc`
/// for a given SPI flash bus width.
pub fn default_bitstream_xdc(spi_bus_width: u8) -> String {
    format!(
        "set_property BITSTREAM.GENERAL.COMPRESS TRUE [current_design]\n\
set_property BITSTREAM.CONFIG.CONFIGRATE 66 [current_design]\n\
set_property CONFIG_VOLTAGE 3.3 [current_design]\n\
set_property CFGBVS VCCO [current_design]\n\
set_property BITSTREAM.CONFIG.SPI_32BIT_ADDR NO [current_design]\n\
set_property BITSTREAM.CONFIG.SPI_BUSWIDTH {spi_bus_width} [current_design]\n\
set_property BITSTREAM.CONFIG.SPI_FALL_EDGE YES [current_design]\n"
    )
}

/// Default Vivado bitstream and configuration XDC snippet injected into `alchitry.xdc`
/// for a specific Alchitry board.
pub fn default_board_bitstream_xdc(board: Board) -> String {
    default_bitstream_xdc(board.spi_bus_width())
}

pub fn to_xdc(set: &ConstraintSet, top: &TopPorts, spi_bus_width: u8) -> String {
    to_xdc_with_bitstream_xdc(set, top, &default_bitstream_xdc(spi_bus_width))
}

pub fn to_xdc_with_bitstream_xdc(
    set: &ConstraintSet,
    top: &TopPorts,
    bitstream_xdc: &str,
) -> String {
    let mut output = String::new();
    let mut clocks = Vec::new();
    for pin in &set.pins {
        let Some(port) = exported_port(pin, top) else {
            continue;
        };
        if let Some(fpga_pin) = pin.fpga_pin.as_deref() {
            writeln!(
                output,
                "set_property PACKAGE_PIN {} [get_ports {}]",
                tcl_value(fpga_pin),
                tcl_value(&port)
            )
            .unwrap();
        }
        let attributes = &pin.attributes;
        if let Some(standard) = &attributes.standard {
            writeln!(
                output,
                "set_property IOSTANDARD {} [get_ports {}]",
                tcl_value(&standard.value),
                tcl_value(&port)
            )
            .unwrap();
        }
        if let Some(pull) = &attributes.pull {
            let property = match pull.value {
                PinPull::Up => "PULLUP",
                PinPull::Down => "PULLDOWN",
                PinPull::Keep => "KEEPER",
            };
            writeln!(
                output,
                "set_property {property} TRUE [get_ports {}]",
                tcl_value(&port)
            )
            .unwrap();
        }
        if let Some(drive) = &attributes.drive {
            writeln!(
                output,
                "set_property DRIVE {} [get_ports {}]",
                drive.value,
                tcl_value(&port)
            )
            .unwrap();
        }
        if let Some(slew) = &attributes.slew {
            writeln!(
                output,
                "set_property SLEW {} [get_ports {}]",
                tcl_value(&slew.value),
                tcl_value(&port)
            )
            .unwrap();
        }
        if let Some(diff_term) = &attributes.diff_term {
            writeln!(
                output,
                "set_property DIFF_TERM {} [get_ports {}]",
                if diff_term.value { "TRUE" } else { "FALSE" },
                tcl_value(&port)
            )
            .unwrap();
        }
        if let Some(frequency) = &attributes.frequency_hz {
            let period_ns = 1_000_000_000f64 / frequency.value as f64;
            let clock_name = format!("clk_{}", pin.port.name);
            writeln!(
                output,
                "create_clock -name {} -period {:.3} [get_ports {}]",
                tcl_value(&clock_name),
                period_ns,
                tcl_value(&port)
            )
            .unwrap();
            clocks.push(clock_name);
        }
    }
    if clocks.len() > 1 {
        let groups = clocks
            .iter()
            .map(|clock| format!("-group [get_clocks {}]", tcl_value(clock)))
            .collect::<Vec<_>>()
            .join(" ");
        writeln!(output, "set_clock_groups -asynchronous {groups}").unwrap();
    }
    // Bitstream and configuration XDC snippet injected for `[current_design]`.
    if !bitstream_xdc.trim().is_empty() {
        let normalized = bitstream_xdc.replace("\r\n", "\n");
        output.push_str(&normalized);
        if !normalized.ends_with('\n') {
            output.push('\n');
        }
    }
    append_native(&mut output, set);
    output
}

pub fn to_pcf(set: &ConstraintSet, top: &TopPorts) -> String {
    let mut output = String::new();
    for pin in &set.pins {
        let Some(fpga_pin) = pin.fpga_pin.as_deref() else {
            continue;
        };
        if let Some(port) = exported_port(pin, top) {
            writeln!(
                output,
                "set_io {} {}",
                pcf_value(&port),
                pcf_value(fpga_pin)
            )
            .unwrap();
        }
    }
    append_native(&mut output, set);
    output
}

pub fn to_sdc(set: &ConstraintSet, top: &TopPorts) -> String {
    let mut output = String::new();
    let mut clocks = Vec::new();
    for pin in &set.pins {
        let (Some(port), Some(frequency)) = (
            exported_port(pin, top),
            pin.attributes.frequency_hz.as_ref(),
        ) else {
            continue;
        };
        let clock_name = format!("clk_{}", pin.port.name);
        let period_ns = 1_000_000_000f64 / frequency.value as f64;
        writeln!(
            output,
            "create_clock -name {} -period {:.3} [get_ports {}]",
            tcl_value(&clock_name),
            period_ns,
            tcl_value(&port)
        )
        .unwrap();
        clocks.push(clock_name);
    }
    if clocks.len() > 1 {
        let groups = clocks
            .iter()
            .map(|clock| format!("-group [get_clocks {}]", tcl_value(clock)))
            .collect::<Vec<_>>()
            .join(" ");
        writeln!(output, "set_clock_groups -asynchronous {groups}").unwrap();
    }
    append_native(&mut output, set);
    output
}

fn exported_port(pin: &PinConstraint, top: &TopPorts) -> Option<String> {
    flattened_port_path(&pin.port, top).or_else(|| pin.resolved_port.clone())
}

pub(crate) fn flattened_port_path(path: &PortPath, top: &TopPorts) -> Option<String> {
    let port = top.get(&path.name)?;
    let total_bits = port.width.bit_count()?;
    let single_bit = PortType::Bits(1);
    let mut offset = 0u64;
    let mut current = &port.width;
    for selector in &path.selectors {
        match (selector, current) {
            (Selector::Index(index), PortType::Array(size, element)) if *index < *size => {
                offset =
                    offset.checked_add(u64::from(*index).checked_mul(element.bit_count()?)?)?;
                current = element;
            }
            (Selector::Index(index), PortType::Bits(width)) if *index < *width => {
                offset = offset.checked_add(u64::from(*index))?;
                current = &single_bit;
            }
            (Selector::Member(member), PortType::Struct(members)) => {
                // Packed structs lay out earlier members in more significant bits.
                let index = members.iter().position(|(name, _)| name == member)?;
                for (_, lower_type) in &members[index + 1..] {
                    offset = offset.checked_add(lower_type.bit_count()?)?;
                }
                current = &members[index].1;
            }
            _ => return None,
        }
    }
    if current.bit_count()? != 1 {
        return None;
    }
    if total_bits == 1 {
        Some(path.name.clone())
    } else {
        Some(format!("{}[{offset}]", path.name))
    }
}

fn append_native(output: &mut String, set: &ConstraintSet) {
    for block in &set.native {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&block.text);
        if !block.text.ends_with('\n') {
            output.push('\n');
        }
    }
}

fn tcl_value(value: &str) -> String {
    format!("{{{}}}", value.replace('\\', "\\\\").replace('}', "\\}"))
}

fn pcf_value(value: &str) -> String {
    if value
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || "_[]:.".contains(character))
    {
        value.to_owned()
    } else {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

#[cfg(test)]
mod tests {
    use alchitry_diagnostics::FileId;
    use text_size::{TextRange, TextSize};

    use super::{to_pcf, to_sdc, to_xdc};
    use crate::{
        ConstraintSet, Located, NativeBlock, PinAttributes, PinConstraint, PinPull, PortDirection,
        PortPath, PortType, Selector, TopPort, TopPorts,
    };

    fn set() -> ConstraintSet {
        ConstraintSet {
            pins: vec![PinConstraint {
                port: PortPath {
                    name: "data".to_owned(),
                    selectors: vec![Selector::Index(2), Selector::Index(0)],
                },
                resolved_port: Some("data[2]".to_owned()),
                pin: "A2".to_owned(),
                fpga_pin: Some("M1".to_owned()),
                bank: Some(3),
                attributes: PinAttributes {
                    standard: Some(Located {
                        value: "LVCMOS33".to_owned(),
                        file: FileId(1),
                        range: TextRange::empty(TextSize::from(0)),
                    }),
                    pull: Some(Located {
                        value: PinPull::Up,
                        file: FileId(1),
                        range: TextRange::empty(TextSize::from(0)),
                    }),
                    drive: Some(Located {
                        value: 8,
                        file: FileId(1),
                        range: TextRange::empty(TextSize::from(0)),
                    }),
                    slew: None,
                    frequency_hz: Some(Located {
                        value: 100_000_000,
                        file: FileId(1),
                        range: TextRange::empty(TextSize::from(0)),
                    }),
                    diff_term: None,
                },
                file: FileId(1),
                range: TextRange::empty(TextSize::from(0)),
            }],
            native: vec![NativeBlock {
                text: "set_property PACKAGE_PIN N1 [get_ports rst]".to_owned(),
                file: FileId(1),
                range: TextRange::empty(TextSize::from(0)),
            }],
        }
    }

    #[test]
    fn xdc_and_sdc_export_timing_and_native_constraints() {
        let constraints = set();
        let empty_top = TopPorts::default();
        let xdc = to_xdc(&constraints, &empty_top, 4);
        assert!(xdc.contains("set_property PACKAGE_PIN {M1} [get_ports {data[2]}]"));
        assert!(xdc.contains("set_property IOSTANDARD {LVCMOS33}"));
        assert!(xdc.contains("set_property PULLUP TRUE"));
        assert!(xdc.contains("set_property DRIVE 8"));
        assert!(xdc.contains("create_clock -name {clk_data} -period 10.000"));
        assert!(xdc.contains("set_property PACKAGE_PIN N1"));
        let sdc = to_sdc(&constraints, &empty_top);
        assert!(sdc.contains("create_clock -name {clk_data} -period 10.000"));
        assert!(sdc.contains("set_property PACKAGE_PIN N1"));
    }

    #[test]
    fn xdc_export_includes_bitstream_and_configuration_properties() {
        let xdc = to_xdc(&ConstraintSet::default(), &TopPorts::default(), 4);
        // The properties Alchitry Labs applied to its Vivado builds must be
        // present so the generated bitstream stays compact and fast.
        assert!(
            xdc.contains("set_property BITSTREAM.GENERAL.COMPRESS TRUE [current_design]"),
            "{xdc}"
        );
        assert!(
            xdc.contains("set_property BITSTREAM.CONFIG.CONFIGRATE 66 [current_design]"),
            "{xdc}"
        );
        assert!(
            xdc.contains("set_property CONFIG_VOLTAGE 3.3 [current_design]"),
            "{xdc}"
        );
        assert!(
            xdc.contains("set_property CFGBVS VCCO [current_design]"),
            "{xdc}"
        );
        assert!(
            xdc.contains("set_property BITSTREAM.CONFIG.SPI_32BIT_ADDR NO [current_design]"),
            "{xdc}"
        );
        assert!(
            xdc.contains("set_property BITSTREAM.CONFIG.SPI_BUSWIDTH 4 [current_design]"),
            "{xdc}"
        );
        assert!(
            xdc.contains("set_property BITSTREAM.CONFIG.SPI_FALL_EDGE YES [current_design]"),
            "{xdc}"
        );

        // The SPI bus width follows the board it was exported for.
        assert!(
            to_xdc(&ConstraintSet::default(), &TopPorts::default(), 1)
                .contains("set_property BITSTREAM.CONFIG.SPI_BUSWIDTH 1 [current_design]")
        );
    }

    #[test]
    fn xdc_pcf_and_sdc_flatten_multidimensional_and_struct_ports() {
        let mut constraints = set();
        constraints.pins[0].resolved_port = Some("data[2][0]".to_owned());
        constraints.native.clear();
        let top = TopPorts {
            ports: vec![TopPort {
                name: "data".to_owned(),
                direction: PortDirection::Output,
                width: PortType::Array(4, Box::new(PortType::Bits(8))),
                file: FileId(2),
                range: TextRange::empty(TextSize::from(0)),
            }],
        };
        assert_eq!(to_pcf(&constraints, &top), "set_io data[16] M1\n");

        let xdc = to_xdc(&constraints, &top, 2);
        assert!(
            xdc.contains("set_property PACKAGE_PIN {M1} [get_ports {data[16]}]"),
            "{xdc}"
        );
        assert!(
            xdc.contains("set_property IOSTANDARD {LVCMOS33} [get_ports {data[16]}]"),
            "{xdc}"
        );
        assert!(
            xdc.contains("create_clock -name {clk_data} -period 10.000 [get_ports {data[16]}]"),
            "{xdc}"
        );
        assert!(!xdc.contains("data[2][0]"), "{xdc}");

        let sdc = to_sdc(&constraints, &top);
        assert!(
            sdc.contains("create_clock -name {clk_data} -period 10.000 [get_ports {data[16]}]"),
            "{sdc}"
        );

        // Packed structs lay out earlier members in more significant bits, matching lucid_sv.
        let struct_top = TopPorts {
            ports: vec![TopPort {
                name: "items".to_owned(),
                direction: PortDirection::Output,
                width: PortType::Array(
                    2,
                    Box::new(PortType::Struct(vec![
                        ("high".to_owned(), PortType::Bits(4)),
                        ("low".to_owned(), PortType::Bits(2)),
                    ])),
                ),
                file: FileId(2),
                range: TextRange::empty(TextSize::from(0)),
            }],
        };
        let mut struct_constraints = set();
        struct_constraints.native.clear();
        struct_constraints.pins[0].port = PortPath {
            name: "items".to_owned(),
            selectors: vec![
                Selector::Index(1),
                Selector::Member("high".to_owned()),
                Selector::Index(0),
            ],
        };
        struct_constraints.pins[0].resolved_port = Some("items[1].high[0]".to_owned());
        // items[1] starts at bit 6; `high` sits above 2-bit `low`, so bit 0 is flat bit 8.
        assert_eq!(
            to_pcf(&struct_constraints, &struct_top),
            "set_io items[8] M1\n"
        );
        assert!(
            to_xdc(&struct_constraints, &struct_top, 2)
                .contains("set_property PACKAGE_PIN {M1} [get_ports {items[8]}]")
        );

        // Single-bit ports keep their scalar name even when accessed through a selector.
        let scalar_top = TopPorts {
            ports: vec![TopPort {
                name: "flag".to_owned(),
                direction: PortDirection::Output,
                width: PortType::Struct(vec![("bit".to_owned(), PortType::Bits(1))]),
                file: FileId(2),
                range: TextRange::empty(TextSize::from(0)),
            }],
        };
        struct_constraints.pins[0].port = PortPath {
            name: "flag".to_owned(),
            selectors: vec![Selector::Member("bit".to_owned())],
        };
        struct_constraints.pins[0].resolved_port = Some("flag".to_owned());
        assert_eq!(to_pcf(&struct_constraints, &scalar_top), "set_io flag M1\n");
        assert!(
            to_xdc(&struct_constraints, &scalar_top, 2)
                .contains("set_property PACKAGE_PIN {M1} [get_ports {flag}]")
        );
    }
}
