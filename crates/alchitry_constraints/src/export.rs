use std::{collections::HashMap, fmt::Write as _};

use alchitry_boards::Board;

use crate::{
    ClockEdge, ConstraintSet, IoDelayConstraint, PinConstraint, PinPull, PortDirection, PortPath,
    PortType, Selector, TopPorts,
};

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

/// Controls how native SystemVerilog top-level port paths are formatted for synthesis/PnR tools.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SvPortNaming {
    /// Preserve multi-dimensional packed array indices (`io_led[2][0]`) for tools such as Vivado
    /// and Synplify/iCEcube2, while flattening packed structs to 1D bit offsets.
    #[default]
    Vivado,
    /// Flatten multi-dimensional packed arrays (`output logic [2:0][7:0] io_led` -> `io_led[16]`)
    /// to 1D bit offsets to match `yosys-slang` / `nextpnr` netlist wire names, while preserving
    /// declared 1D vector bounds (`bus[7:4]` -> `bus[4]`).
    FlattenedPacked,
}

pub fn to_xdc(set: &ConstraintSet, top: &TopPorts, spi_bus_width: u8) -> String {
    to_xdc_with_bitstream_xdc(set, top, &default_bitstream_xdc(spi_bus_width))
}

pub fn to_xdc_with_bitstream_xdc(
    set: &ConstraintSet,
    top: &TopPorts,
    bitstream_xdc: &str,
) -> String {
    to_xdc_with_bitstream_xdc_and_naming(set, top, bitstream_xdc, SvPortNaming::Vivado)
}

pub fn to_xdc_with_bitstream_xdc_and_naming(
    set: &ConstraintSet,
    top: &TopPorts,
    bitstream_xdc: &str,
    sv_naming: SvPortNaming,
) -> String {
    let mut output = String::new();
    let mut clock_aliases = HashMap::new();
    for pin in &set.pins {
        let Some(port) = exported_port_with_naming(pin, top, sv_naming) else {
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
        if let Some(frequency) = &attributes.frequency_hz
            && frequency.value > 0
        {
            let period_ns = 1_000_000_000f64 / frequency.value as f64;
            let clock_name = unique_clock_name(&pin.port, &set.pins);
            writeln!(
                output,
                "create_clock -name {} -period {:.3} [get_ports {}]",
                tcl_value(&clock_name),
                period_ns,
                tcl_value(&port)
            )
            .unwrap();
            register_clock_aliases(&mut clock_aliases, pin, &port, &clock_name);
        }
    }
    emit_pin_timing_constraints(&mut output, set, top, &clock_aliases, sv_naming);
    emit_clock_groups(&mut output, set, &clock_aliases);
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
    to_pcf_with_naming(set, top, SvPortNaming::FlattenedPacked)
}

pub fn to_pcf_with_naming(set: &ConstraintSet, top: &TopPorts, sv_naming: SvPortNaming) -> String {
    let mut output = String::new();
    for pin in &set.pins {
        let Some(fpga_pin) = pin.fpga_pin.as_deref() else {
            continue;
        };
        if let Some(port) = exported_port_with_naming(pin, top, sv_naming) {
            if pin
                .attributes
                .pull
                .as_ref()
                .is_some_and(|pull| pull.value == PinPull::Up)
            {
                writeln!(
                    output,
                    "set_io -pullup yes {} {}",
                    pcf_value(&port),
                    pcf_value(fpga_pin)
                )
                .unwrap();
            } else {
                writeln!(
                    output,
                    "set_io {} {}",
                    pcf_value(&port),
                    pcf_value(fpga_pin)
                )
                .unwrap();
            }
        }
    }
    append_native(&mut output, set);
    output
}

pub fn to_sdc(set: &ConstraintSet, top: &TopPorts) -> String {
    to_sdc_with_naming(set, top, SvPortNaming::Vivado)
}

pub fn to_sdc_with_naming(set: &ConstraintSet, top: &TopPorts, sv_naming: SvPortNaming) -> String {
    let mut output = String::new();
    let mut clock_aliases = HashMap::new();
    for pin in &set.pins {
        let (Some(port), Some(frequency)) = (
            exported_port_with_naming(pin, top, sv_naming),
            pin.attributes.frequency_hz.as_ref(),
        ) else {
            continue;
        };
        if frequency.value == 0 {
            continue;
        }
        let clock_name = unique_clock_name(&pin.port, &set.pins);
        let period_ns = 1_000_000_000f64 / frequency.value as f64;
        writeln!(
            output,
            "create_clock -name {} -period {:.3} [get_ports {}]",
            tcl_value(&clock_name),
            period_ns,
            tcl_value(&port)
        )
        .unwrap();
        register_clock_aliases(&mut clock_aliases, pin, &port, &clock_name);
    }
    emit_pin_timing_constraints(&mut output, set, top, &clock_aliases, sv_naming);
    emit_clock_groups(&mut output, set, &clock_aliases);
    append_native(&mut output, set);
    output
}

fn register_clock_aliases(
    aliases: &mut HashMap<String, String>,
    pin: &PinConstraint,
    exported_port: &str,
    clock_name: &str,
) {
    aliases.insert(pin.port.to_string(), clock_name.to_owned());
    aliases.insert(exported_port.to_owned(), clock_name.to_owned());
    aliases.insert(clock_name.to_owned(), clock_name.to_owned());
    if pin.port.selectors.is_empty() {
        aliases
            .entry(pin.port.name.clone())
            .or_insert_with(|| clock_name.to_owned());
    }
}

fn resolve_clock_name<'a>(raw: &'a str, aliases: &'a HashMap<String, String>) -> &'a str {
    aliases.get(raw).map(String::as_str).unwrap_or(raw)
}

fn emit_pin_timing_constraints(
    output: &mut String,
    set: &ConstraintSet,
    top: &TopPorts,
    clock_aliases: &HashMap<String, String>,
    sv_naming: SvPortNaming,
) {
    for pin in &set.pins {
        let Some(port) = exported_port_with_naming(pin, top, sv_naming) else {
            continue;
        };
        let direction = top.get(&pin.port.name).map(|p| p.direction);
        if pin
            .attributes
            .untimed
            .as_ref()
            .is_some_and(|untimed| untimed.value)
        {
            match direction {
                Some(PortDirection::Input) => {
                    writeln!(
                        output,
                        "set_false_path -from [get_ports {}]",
                        tcl_value(&port)
                    )
                    .unwrap();
                }
                Some(PortDirection::Output) => {
                    writeln!(
                        output,
                        "set_false_path -to [get_ports {}]",
                        tcl_value(&port)
                    )
                    .unwrap();
                }
                Some(PortDirection::InOut) | None => {
                    writeln!(
                        output,
                        "set_false_path -from [get_ports {}]",
                        tcl_value(&port)
                    )
                    .unwrap();
                    writeln!(
                        output,
                        "set_false_path -to [get_ports {}]",
                        tcl_value(&port)
                    )
                    .unwrap();
                }
            }
            continue;
        }
        if let Some(delay) = &pin.attributes.input_delay {
            emit_io_delay(
                output,
                "set_input_delay",
                &delay.value,
                &port,
                clock_aliases,
            );
        }
        if let Some(delay) = &pin.attributes.output_delay {
            emit_io_delay(
                output,
                "set_output_delay",
                &delay.value,
                &port,
                clock_aliases,
            );
        }
    }
}

fn emit_io_delay(
    output: &mut String,
    command: &str,
    delay: &IoDelayConstraint,
    port: &str,
    clock_aliases: &HashMap<String, String>,
) {
    let clock = resolve_clock_name(&delay.clock, clock_aliases);
    let edge = match delay.edge {
        ClockEdge::Rising => "",
        ClockEdge::Falling => " -clock_fall",
    };
    if let Some(max_ps) = delay.max_ps {
        writeln!(
            output,
            "{command} -clock [get_clocks {}] -max {:.3}{edge} [get_ports {}]",
            tcl_value(clock),
            max_ps as f64 / 1000.0,
            tcl_value(port)
        )
        .unwrap();
    }
    if let Some(min_ps) = delay.min_ps {
        writeln!(
            output,
            "{command} -clock [get_clocks {}] -min {:.3}{edge} [get_ports {}]",
            tcl_value(clock),
            min_ps as f64 / 1000.0,
            tcl_value(port)
        )
        .unwrap();
    }
}

fn emit_clock_groups(
    output: &mut String,
    set: &ConstraintSet,
    clock_aliases: &HashMap<String, String>,
) {
    for group_decl in &set.clock_groups {
        let mut rendered_groups = Vec::new();
        for group in &group_decl.groups {
            let clocks = group
                .iter()
                .map(|clk| tcl_value(resolve_clock_name(clk, clock_aliases)))
                .collect::<Vec<_>>()
                .join(" ");
            if !clocks.is_empty() {
                rendered_groups.push(format!("-group [get_clocks {clocks}]"));
            }
        }
        if rendered_groups.len() >= 2 {
            writeln!(
                output,
                "set_clock_groups {} {}",
                group_decl.kind.sdc_flag(),
                rendered_groups.join(" ")
            )
            .unwrap();
        }
    }
}

fn unique_clock_name(port: &PortPath, pins: &[PinConstraint]) -> String {
    let same_base_clocks = pins
        .iter()
        .filter(|pin| {
            pin.port.name == port.name
                && pin
                    .attributes
                    .frequency_hz
                    .as_ref()
                    .is_some_and(|f| f.value > 0)
        })
        .count();
    let mut name = format!("clk_{}", port.name);
    if same_base_clocks > 1 {
        for selector in &port.selectors {
            match selector {
                Selector::Index(index) => {
                    let _ = write!(name, "_{index}");
                }
                Selector::Member(member) => {
                    let _ = write!(name, "_{member}");
                }
            }
        }
    }
    name
}

fn exported_port_with_naming(
    pin: &PinConstraint,
    top: &TopPorts,
    sv_naming: SvPortNaming,
) -> Option<String> {
    exported_port_path_with_naming(&pin.port, top, sv_naming).or_else(|| pin.resolved_port.clone())
}

pub(crate) fn exported_port_path(path: &PortPath, top: &TopPorts) -> Option<String> {
    exported_port_path_with_naming(path, top, SvPortNaming::Vivado)
}

fn exported_port_path_with_naming(
    path: &PortPath,
    top: &TopPorts,
    sv_naming: SvPortNaming,
) -> Option<String> {
    let port = top.get(&path.name)?;
    if let Some(shape) = &port.sv_shape {
        native_sv_port_path(path, shape, sv_naming)
    } else {
        flattened_port_path(path, top)
    }
}

fn native_sv_contains_struct(shape: &crate::NativePortType) -> bool {
    match shape {
        crate::NativePortType::Struct(_) => true,
        crate::NativePortType::Array {
            packed: true,
            element,
            ..
        } => native_sv_contains_struct(element),
        _ => false,
    }
}

fn native_sv_port_path(
    path: &PortPath,
    shape: &crate::NativePortType,
    sv_naming: SvPortNaming,
) -> Option<String> {
    use crate::NativePortType;

    let mut prefix = path.name.clone();
    let mut current = shape;
    let mut selectors = path.selectors.as_slice();
    while let Some((selector, rest)) = selectors.split_first() {
        let should_flatten = native_sv_contains_struct(current)
            || (sv_naming == SvPortNaming::FlattenedPacked
                && matches!(current, NativePortType::Array { packed: true, .. }));
        if should_flatten {
            let total_bits = current.bit_count()?;
            let offset = packed_sv_bit_offset(current, selectors)?;
            return if total_bits == 1 {
                if let NativePortType::Array { left, right, .. } = current
                    && left == right
                {
                    Some(format!("{prefix}[{left}]"))
                } else {
                    Some(prefix)
                }
            } else {
                Some(format!("{prefix}[{offset}]"))
            };
        }
        match (selector, current) {
            (
                Selector::Index(index),
                NativePortType::Array {
                    left,
                    right,
                    element,
                    ..
                },
            ) if NativePortType::contains_index(*left, *right, *index) => {
                let _ = write!(prefix, "[{index}]");
                current = element;
                selectors = rest;
            }
            (
                Selector::Index(index),
                NativePortType::Bits {
                    range: Some((left, right)),
                    ..
                },
            ) if rest.is_empty() && NativePortType::contains_index(*left, *right, *index) => {
                let _ = write!(prefix, "[{index}]");
                return Some(prefix);
            }
            (
                Selector::Index(0),
                NativePortType::Bits {
                    width: 1,
                    range: None,
                },
            ) if rest.is_empty() => {
                return Some(prefix);
            }
            _ => return None,
        }
    }

    match current {
        NativePortType::Bits {
            width: 1,
            range: None,
        } => Some(prefix),
        NativePortType::Bits {
            width: 1,
            range: Some((left, right)),
        } if left == right => Some(format!("{prefix}[{left}]")),
        NativePortType::Struct(_) if current.bit_count() == Some(1) => Some(prefix),
        _ => None,
    }
}

fn packed_sv_bit_offset(shape: &crate::NativePortType, selectors: &[Selector]) -> Option<u64> {
    use crate::NativePortType;

    let mut offset = 0u64;
    let mut current = shape;
    let mut remaining = selectors;
    while let Some((selector, rest)) = remaining.split_first() {
        match (selector, current) {
            (
                Selector::Index(index),
                NativePortType::Array {
                    left,
                    right,
                    element,
                    ..
                },
            ) if NativePortType::contains_index(*left, *right, *index) => {
                let pos = i64::from(*index).abs_diff(*right);
                offset = offset.checked_add(pos.checked_mul(element.bit_count()?)?)?;
                current = element;
                remaining = rest;
            }
            (
                Selector::Index(index),
                NativePortType::Bits {
                    range: Some((left, right)),
                    ..
                },
            ) if rest.is_empty() && NativePortType::contains_index(*left, *right, *index) => {
                let pos = i64::from(*index).abs_diff(*right);
                return offset.checked_add(pos);
            }
            (
                Selector::Index(0),
                NativePortType::Bits {
                    width: 1,
                    range: None,
                },
            ) if rest.is_empty() => {
                return Some(offset);
            }
            (Selector::Member(member), NativePortType::Struct(members)) => {
                let index = members.iter().position(|(name, _)| name == member)?;
                for (_, lower_type) in &members[index + 1..] {
                    offset = offset.checked_add(lower_type.bit_count()?)?;
                }
                current = &members[index].1;
                remaining = rest;
            }
            _ => return None,
        }
    }
    (!matches!(current, NativePortType::Array { .. }) && current.bit_count()? == 1)
        .then_some(offset)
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
    use alchitry_boards::Board;
    use alchitry_diagnostics::FileId;
    use text_size::{TextRange, TextSize};

    use super::{
        append_native, default_board_bitstream_xdc, pcf_value, tcl_value, to_pcf, to_sdc, to_xdc,
        to_xdc_with_bitstream_xdc,
    };
    use crate::{
        ConstraintSet, Located, NativeBlock, PinAttributes, PinConstraint, PinPull, PortDirection,
        PortPath, PortType, Selector, TopPort, TopPorts,
    };

    fn loc<T>(value: T) -> Located<T> {
        Located {
            value,
            file: FileId(1),
            range: TextRange::empty(TextSize::from(0)),
        }
    }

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
                    standard: Some(loc("LVCMOS33".to_owned())),
                    pull: Some(loc(PinPull::Up)),
                    drive: Some(loc(8)),
                    slew: None,
                    frequency_hz: Some(loc(100_000_000)),
                    diff_term: None,
                    ..PinAttributes::default()
                },
                file: FileId(1),
                range: TextRange::empty(TextSize::from(0)),
            }],
            clock_groups: Vec::new(),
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
    fn exports_flatten_multidimensional_array_ports() {
        let mut constraints = set();
        constraints.pins[0].resolved_port = Some("data[2][0]".to_owned());
        constraints.native.clear();
        let top = TopPorts {
            ports: vec![TopPort {
                name: "data".to_owned(),
                direction: PortDirection::Output,
                width: PortType::Array(4, Box::new(PortType::Bits(8))),
                sv_shape: None,
                file: FileId(2),
                range: TextRange::empty(TextSize::from(0)),
            }],
        };
        assert_eq!(
            to_pcf(&constraints, &top),
            "set_io -pullup yes data[16] M1\n"
        );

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
    }

    #[test]
    fn exports_preserve_native_sv_multidim_bounds_and_packed_struct_offsets() {
        use crate::NativePortType;

        let make_pin = |name: &str, selectors: Vec<Selector>, fpga_pin: &str| PinConstraint {
            port: PortPath {
                name: name.to_owned(),
                selectors,
            },
            resolved_port: None,
            pin: fpga_pin.to_owned(),
            fpga_pin: Some(fpga_pin.to_owned()),
            bank: Some(14),
            attributes: PinAttributes {
                standard: Some(loc("LVCMOS33".to_owned())),
                ..PinAttributes::default()
            },
            file: FileId(1),
            range: TextRange::empty(TextSize::from(0)),
        };

        let io_led_shape = NativePortType::Array {
            left: 2,
            right: 0,
            packed: true,
            element: Box::new(NativePortType::Bits {
                width: 8,
                range: Some((7, 0)),
            }),
        };
        let unpacked_shape = NativePortType::Array {
            left: 0,
            right: 2,
            packed: false,
            element: Box::new(NativePortType::Bits {
                width: 8,
                range: Some((7, 0)),
            }),
        };
        let bus_shape = NativePortType::Bits {
            width: 4,
            range: Some((7, 4)),
        };
        let asc_shape = NativePortType::Bits {
            width: 8,
            range: Some((0, 7)),
        };
        let pkt_shape = NativePortType::Struct(vec![
            (
                "hi".to_owned(),
                NativePortType::Bits {
                    width: 4,
                    range: Some((3, 0)),
                },
            ),
            (
                "lo".to_owned(),
                NativePortType::Bits {
                    width: 4,
                    range: Some((0, 3)),
                },
            ),
        ]);

        let top = TopPorts {
            ports: vec![
                TopPort {
                    name: "io_led".to_owned(),
                    direction: PortDirection::Output,
                    width: io_led_shape.to_port_type(),
                    sv_shape: Some(io_led_shape),
                    file: FileId(2),
                    range: TextRange::empty(TextSize::from(0)),
                },
                TopPort {
                    name: "io_dip".to_owned(),
                    direction: PortDirection::Input,
                    width: unpacked_shape.to_port_type(),
                    sv_shape: Some(unpacked_shape),
                    file: FileId(2),
                    range: TextRange::empty(TextSize::from(0)),
                },
                TopPort {
                    name: "bus".to_owned(),
                    direction: PortDirection::Output,
                    width: bus_shape.to_port_type(),
                    sv_shape: Some(bus_shape),
                    file: FileId(2),
                    range: TextRange::empty(TextSize::from(0)),
                },
                TopPort {
                    name: "asc".to_owned(),
                    direction: PortDirection::Output,
                    width: asc_shape.to_port_type(),
                    sv_shape: Some(asc_shape),
                    file: FileId(2),
                    range: TextRange::empty(TextSize::from(0)),
                },
                TopPort {
                    name: "pkt".to_owned(),
                    direction: PortDirection::Output,
                    width: pkt_shape.to_port_type(),
                    sv_shape: Some(pkt_shape),
                    file: FileId(2),
                    range: TextRange::empty(TextSize::from(0)),
                },
            ],
        };

        let constraints = ConstraintSet {
            pins: vec![
                make_pin("io_led", vec![Selector::Index(2), Selector::Index(0)], "A1"),
                make_pin("io_dip", vec![Selector::Index(2), Selector::Index(5)], "A2"),
                make_pin("bus", vec![Selector::Index(4)], "A3"),
                make_pin("asc", vec![Selector::Index(0)], "A4"),
                // pkt.hi[0] sits above 4-bit lo -> bit 4.
                make_pin(
                    "pkt",
                    vec![Selector::Member("hi".to_owned()), Selector::Index(0)],
                    "A5",
                ),
                // pkt.lo is ascending [0:3], so lo[0] is MSB of lo -> bit 3.
                make_pin(
                    "pkt",
                    vec![Selector::Member("lo".to_owned()), Selector::Index(0)],
                    "A6",
                ),
            ],
            clock_groups: Vec::new(),
            native: Vec::new(),
        };

        let xdc = to_xdc_with_bitstream_xdc(&constraints, &top, "");
        assert!(
            xdc.contains("PACKAGE_PIN {A1} [get_ports {io_led[2][0]}]"),
            "{xdc}"
        );
        assert!(
            xdc.contains("PACKAGE_PIN {A2} [get_ports {io_dip[2][5]}]"),
            "{xdc}"
        );
        assert!(
            xdc.contains("PACKAGE_PIN {A3} [get_ports {bus[4]}]"),
            "{xdc}"
        );
        assert!(
            xdc.contains("PACKAGE_PIN {A4} [get_ports {asc[0]}]"),
            "{xdc}"
        );
        assert!(
            xdc.contains("PACKAGE_PIN {A5} [get_ports {pkt[4]}]"),
            "{xdc}"
        );
        assert!(
            xdc.contains("PACKAGE_PIN {A6} [get_ports {pkt[3]}]"),
            "{xdc}"
        );

        let pcf = to_pcf(&constraints, &top);
        assert!(pcf.contains("set_io io_led[16] A1"), "{pcf}");
        assert!(pcf.contains("set_io bus[4] A3"), "{pcf}");
        assert!(pcf.contains("set_io asc[0] A4"), "{pcf}");
        assert!(pcf.contains("set_io pkt[4] A5"), "{pcf}");

        let pcf_vivado = super::to_pcf_with_naming(&constraints, &top, super::SvPortNaming::Vivado);
        assert!(
            pcf_vivado.contains("set_io io_led[2][0] A1"),
            "{pcf_vivado}"
        );

        let xdc_oss = super::to_xdc_with_bitstream_xdc_and_naming(
            &constraints,
            &top,
            "",
            super::SvPortNaming::FlattenedPacked,
        );
        assert!(
            xdc_oss.contains("PACKAGE_PIN {A1} [get_ports {io_led[16]}]"),
            "{xdc_oss}"
        );
        assert!(
            xdc_oss.contains("PACKAGE_PIN {A3} [get_ports {bus[4]}]"),
            "{xdc_oss}"
        );
        assert!(
            xdc_oss.contains("PACKAGE_PIN {A4} [get_ports {asc[0]}]"),
            "{xdc_oss}"
        );
        assert!(
            xdc_oss.contains("PACKAGE_PIN {A5} [get_ports {pkt[4]}]"),
            "{xdc_oss}"
        );
    }

    #[test]
    fn exports_flatten_packed_struct_ports_msb_first() {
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
                sv_shape: None,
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
            "set_io -pullup yes items[8] M1\n"
        );
        assert!(
            to_xdc(&struct_constraints, &struct_top, 2)
                .contains("set_property PACKAGE_PIN {M1} [get_ports {items[8]}]")
        );
    }

    #[test]
    fn exports_preserve_scalar_name_for_single_bit_struct_ports() {
        // Single-bit ports keep their scalar name even when accessed through a selector.
        let scalar_top = TopPorts {
            ports: vec![TopPort {
                name: "flag".to_owned(),
                direction: PortDirection::Output,
                width: PortType::Struct(vec![("bit".to_owned(), PortType::Bits(1))]),
                sv_shape: None,
                file: FileId(2),
                range: TextRange::empty(TextSize::from(0)),
            }],
        };
        let mut struct_constraints = set();
        struct_constraints.native.clear();
        struct_constraints.pins[0].port = PortPath {
            name: "flag".to_owned(),
            selectors: vec![Selector::Member("bit".to_owned())],
        };
        struct_constraints.pins[0].resolved_port = Some("flag".to_owned());
        assert_eq!(
            to_pcf(&struct_constraints, &scalar_top),
            "set_io -pullup yes flag M1\n"
        );
        assert!(
            to_xdc(&struct_constraints, &scalar_top, 2)
                .contains("set_property PACKAGE_PIN {M1} [get_ports {flag}]")
        );
    }

    #[test]
    fn multiple_clocks_do_not_force_async_and_explicit_clock_groups_emit_in_xdc_and_sdc() {
        use crate::{ClockGroupConstraint, ClockGroupKind};

        let make_clk = |name: &str, pin: &str, freq: u64| PinConstraint {
            port: PortPath {
                name: name.to_owned(),
                selectors: Vec::new(),
            },
            resolved_port: Some(name.to_owned()),
            pin: pin.to_owned(),
            fpga_pin: Some(pin.to_owned()),
            bank: Some(14),
            attributes: PinAttributes {
                frequency_hz: Some(loc(freq)),
                ..PinAttributes::default()
            },
            file: FileId(1),
            range: TextRange::empty(TextSize::from(0)),
        };
        let mut constraints = ConstraintSet {
            pins: vec![
                make_clk("clk_a", "N14", 100_000_000),
                make_clk("clk_b", "T8", 50_000_000),
            ],
            clock_groups: Vec::new(),
            native: Vec::new(),
        };

        let xdc_timed = to_xdc_with_bitstream_xdc(&constraints, &TopPorts::default(), "");
        assert!(!xdc_timed.contains("set_clock_groups"), "{xdc_timed}");
        let sdc_timed = to_sdc(&constraints, &TopPorts::default());
        assert!(!sdc_timed.contains("set_clock_groups"), "{sdc_timed}");

        constraints.clock_groups.push(ClockGroupConstraint {
            kind: ClockGroupKind::Asynchronous,
            groups: vec![vec!["clk_a".to_owned()], vec!["clk_b".to_owned()]],
            file: FileId(1),
            range: TextRange::empty(TextSize::from(0)),
        });
        let expected = "set_clock_groups -asynchronous -group [get_clocks {clk_clk_a}] -group [get_clocks {clk_clk_b}]";

        let xdc = to_xdc_with_bitstream_xdc(&constraints, &TopPorts::default(), "");
        assert!(xdc.contains(expected), "{xdc}");

        let sdc = to_sdc(&constraints, &TopPorts::default());
        assert!(sdc.contains(expected), "{sdc}");
    }

    #[test]
    fn xdc_and_sdc_emit_untimed_and_io_delay_constraints() {
        use crate::{ClockEdge, IoDelayConstraint};

        let top = TopPorts {
            ports: vec![
                TopPort {
                    name: "ft_clk".to_owned(),
                    direction: PortDirection::Input,
                    width: PortType::Bits(1),
                    sv_shape: None,
                    file: FileId(1),
                    range: TextRange::empty(TextSize::from(0)),
                },
                TopPort {
                    name: "ft_reset".to_owned(),
                    direction: PortDirection::Output,
                    width: PortType::Bits(1),
                    sv_shape: None,
                    file: FileId(1),
                    range: TextRange::empty(TextSize::from(0)),
                },
                TopPort {
                    name: "rst_n".to_owned(),
                    direction: PortDirection::Input,
                    width: PortType::Bits(1),
                    sv_shape: None,
                    file: FileId(1),
                    range: TextRange::empty(TextSize::from(0)),
                },
                TopPort {
                    name: "ft_data".to_owned(),
                    direction: PortDirection::InOut,
                    width: PortType::Bits(2),
                    sv_shape: None,
                    file: FileId(1),
                    range: TextRange::empty(TextSize::from(0)),
                },
            ],
        };
        let constraints = ConstraintSet {
            pins: vec![
                PinConstraint {
                    port: PortPath {
                        name: "ft_clk".to_owned(),
                        selectors: Vec::new(),
                    },
                    resolved_port: Some("ft_clk".to_owned()),
                    pin: "A41".to_owned(),
                    fpga_pin: Some("N14".to_owned()),
                    bank: Some(14),
                    attributes: PinAttributes {
                        frequency_hz: Some(loc(100_000_000)),
                        ..PinAttributes::default()
                    },
                    file: FileId(1),
                    range: TextRange::empty(TextSize::from(0)),
                },
                PinConstraint {
                    port: PortPath {
                        name: "ft_reset".to_owned(),
                        selectors: Vec::new(),
                    },
                    resolved_port: Some("ft_reset".to_owned()),
                    pin: "A5".to_owned(),
                    fpga_pin: Some("M1".to_owned()),
                    bank: Some(14),
                    attributes: PinAttributes {
                        untimed: Some(loc(true)),
                        ..PinAttributes::default()
                    },
                    file: FileId(1),
                    range: TextRange::empty(TextSize::from(0)),
                },
                PinConstraint {
                    port: PortPath {
                        name: "rst_n".to_owned(),
                        selectors: Vec::new(),
                    },
                    resolved_port: Some("rst_n".to_owned()),
                    pin: "RESET".to_owned(),
                    fpga_pin: Some("P6".to_owned()),
                    bank: Some(14),
                    attributes: PinAttributes {
                        untimed: Some(loc(true)),
                        ..PinAttributes::default()
                    },
                    file: FileId(1),
                    range: TextRange::empty(TextSize::from(0)),
                },
                PinConstraint {
                    port: PortPath {
                        name: "ft_data".to_owned(),
                        selectors: vec![Selector::Index(0)],
                    },
                    resolved_port: Some("ft_data[0]".to_owned()),
                    pin: "A39".to_owned(),
                    fpga_pin: Some("K1".to_owned()),
                    bank: Some(14),
                    attributes: PinAttributes {
                        input_delay: Some(loc(IoDelayConstraint {
                            clock: "ft_clk".to_owned(),
                            min_ps: Some(3300),
                            max_ps: Some(7200),
                            edge: ClockEdge::Rising,
                        })),
                        output_delay: Some(loc(IoDelayConstraint {
                            clock: "ft_clk".to_owned(),
                            min_ps: Some(-4500),
                            max_ps: Some(1500),
                            edge: ClockEdge::Rising,
                        })),
                        ..PinAttributes::default()
                    },
                    file: FileId(1),
                    range: TextRange::empty(TextSize::from(0)),
                },
            ],
            clock_groups: Vec::new(),
            native: Vec::new(),
        };

        for exported in [
            to_xdc_with_bitstream_xdc(&constraints, &top, ""),
            to_sdc(&constraints, &top),
        ] {
            assert!(
                exported.contains("set_false_path -to [get_ports {ft_reset}]"),
                "{exported}"
            );
            assert!(
                exported.contains("set_false_path -from [get_ports {rst_n}]"),
                "{exported}"
            );
            assert!(
                exported.contains(
                    "set_input_delay -clock [get_clocks {clk_ft_clk}] -max 7.200 [get_ports {ft_data[0]}]"
                ),
                "{exported}"
            );
            assert!(
                exported.contains(
                    "set_input_delay -clock [get_clocks {clk_ft_clk}] -min 3.300 [get_ports {ft_data[0]}]"
                ),
                "{exported}"
            );
            assert!(
                exported.contains(
                    "set_output_delay -clock [get_clocks {clk_ft_clk}] -max 1.500 [get_ports {ft_data[0]}]"
                ),
                "{exported}"
            );
            assert!(
                exported.contains(
                    "set_output_delay -clock [get_clocks {clk_ft_clk}] -min -4.500 [get_ports {ft_data[0]}]"
                ),
                "{exported}"
            );
        }
    }

    #[test]
    fn xdc_emits_pulldown_keeper_slew_and_diff_term_properties() {
        let pin =
            |name: &str, pull: Option<PinPull>, slew: Option<&str>, diff_term: Option<bool>| {
                PinConstraint {
                    port: PortPath {
                        name: name.to_owned(),
                        selectors: Vec::new(),
                    },
                    resolved_port: Some(name.to_owned()),
                    pin: "A2".to_owned(),
                    fpga_pin: Some("T8".to_owned()),
                    bank: Some(14),
                    attributes: PinAttributes {
                        pull: pull.map(loc),
                        slew: slew.map(|value| loc(value.to_owned())),
                        diff_term: diff_term.map(loc),
                        ..PinAttributes::default()
                    },
                    file: FileId(1),
                    range: TextRange::empty(TextSize::from(0)),
                }
            };
        let constraints = ConstraintSet {
            pins: vec![
                pin("p_down", Some(PinPull::Down), Some("FAST"), Some(true)),
                pin("p_keep", Some(PinPull::Keep), Some("SLOW"), Some(false)),
            ],
            clock_groups: Vec::new(),
            native: Vec::new(),
        };
        let xdc = to_xdc_with_bitstream_xdc(&constraints, &TopPorts::default(), "");
        assert!(
            xdc.contains("set_property PULLDOWN TRUE [get_ports {p_down}]"),
            "{xdc}"
        );
        assert!(
            xdc.contains("set_property SLEW {FAST} [get_ports {p_down}]"),
            "{xdc}"
        );
        assert!(
            xdc.contains("set_property DIFF_TERM TRUE [get_ports {p_down}]"),
            "{xdc}"
        );
        assert!(
            xdc.contains("set_property KEEPER TRUE [get_ports {p_keep}]"),
            "{xdc}"
        );
        assert!(
            xdc.contains("set_property SLEW {SLOW} [get_ports {p_keep}]"),
            "{xdc}"
        );
        assert!(
            xdc.contains("set_property DIFF_TERM FALSE [get_ports {p_keep}]"),
            "{xdc}"
        );
    }

    #[test]
    fn xdc_bitstream_snippet_normalizes_line_endings_and_omits_whitespace_only() {
        let empty = ConstraintSet::default();
        let top = TopPorts::default();

        assert_eq!(to_xdc_with_bitstream_xdc(&empty, &top, "   \r\n\t  "), "");
        assert_eq!(
            to_xdc_with_bitstream_xdc(&empty, &top, "line1\r\nline2"),
            "line1\nline2\n"
        );
        assert!(
            default_board_bitstream_xdc(Board::Au)
                .contains("set_property BITSTREAM.CONFIG.SPI_BUSWIDTH 2 [current_design]")
        );
        assert!(
            default_board_bitstream_xdc(Board::AuV2T35)
                .contains("set_property BITSTREAM.CONFIG.SPI_BUSWIDTH 4 [current_design]")
        );
    }

    #[test]
    fn escaping_missing_pins_and_native_newline_insertion_work_as_expected() {
        assert_eq!(tcl_value(r"a\b}c"), r"{a\\b\}c}");
        assert_eq!(pcf_value("data[0]"), "data[0]");
        assert_eq!(pcf_value(r#"pin "1"\a"#), r#""pin \"1\"\\a""#);

        // Pin without resolved_port / top entry is skipped everywhere;
        // pin with resolved_port but fpga_pin == None is skipped in PCF and omits PACKAGE_PIN in XDC.
        let constraints = ConstraintSet {
            pins: vec![
                PinConstraint {
                    port: PortPath {
                        name: "ghost".to_owned(),
                        selectors: Vec::new(),
                    },
                    resolved_port: None,
                    pin: "A2".to_owned(),
                    fpga_pin: Some("T8".to_owned()),
                    bank: None,
                    attributes: PinAttributes {
                        standard: Some(loc("LVCMOS33".to_owned())),
                        ..PinAttributes::default()
                    },
                    file: FileId(1),
                    range: TextRange::empty(TextSize::from(0)),
                },
                PinConstraint {
                    port: PortPath {
                        name: "unmapped".to_owned(),
                        selectors: Vec::new(),
                    },
                    resolved_port: Some("unmapped".to_owned()),
                    pin: "A3".to_owned(),
                    fpga_pin: None,
                    bank: None,
                    attributes: PinAttributes {
                        standard: Some(loc("LVCMOS33".to_owned())),
                        ..PinAttributes::default()
                    },
                    file: FileId(1),
                    range: TextRange::empty(TextSize::from(0)),
                },
            ],
            clock_groups: Vec::new(),
            native: Vec::new(),
        };
        let top = TopPorts::default();
        assert_eq!(to_pcf(&constraints, &top), "");
        let xdc = to_xdc_with_bitstream_xdc(&constraints, &top, "");
        assert!(!xdc.contains("ghost"), "{xdc}");
        assert!(!xdc.contains("PACKAGE_PIN"), "{xdc}");
        assert!(
            xdc.contains("set_property IOSTANDARD {LVCMOS33} [get_ports {unmapped}]"),
            "{xdc}"
        );

        let mut output = String::from("existing_line");
        let native_set = ConstraintSet {
            pins: Vec::new(),
            clock_groups: Vec::new(),
            native: vec![NativeBlock {
                text: "native_cmd".to_owned(),
                file: FileId(1),
                range: TextRange::empty(TextSize::from(0)),
            }],
        };
        append_native(&mut output, &native_set);
        assert_eq!(output, "existing_line\nnative_cmd\n");
    }
}
