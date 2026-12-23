use acf_syntax::ast::{AstNode, Attribute};
use alchitry_boards::{Board, BoardSide, PinDirection, PinSlew};
use alchitry_diagnostics::{FileId, Severity};
use text_size::TextRange;

use super::{
    ATTRIBUTE, BANK_VCCO, Checker, DIFF_TERM, DRIVE, DUPLICATE_ATTRIBUTE, MISSING_STANDARD, PULL,
    SLEW, STANDARD_DIRECTION,
    pin::{ResolvedPin, current_converter},
    quote_list,
};
use crate::model::{ConstraintFile, Located, PinAttributes, PinPull, PortDirection, PortPath};

#[derive(Clone, Debug)]
pub(super) struct RawAttribute {
    pub(super) name: String,
    pub(super) value: String,
    pub(super) file: FileId,
    pub(super) range: TextRange,
    pub(super) frequency_hz: Option<u64>,
}

struct AttributeInput {
    name: String,
    value: String,
    file: FileId,
    range: TextRange,
    value_range: TextRange,
}

impl Checker<'_> {
    pub(super) fn parse_attributes(
        &mut self,
        attributes: &[Attribute],
        file: &ConstraintFile,
        inherited: &[RawAttribute],
    ) -> Vec<RawAttribute> {
        let mut local = Vec::new();
        for attribute in attributes {
            let Some(name) = attribute.name() else {
                continue;
            };
            let value_node = attribute
                .syntax()
                .children()
                .find(|node| node.kind() == acf_syntax::SyntaxKind::ATTRIBUTE_VALUE);
            let value = value_node
                .as_ref()
                .map(|node| node.text().to_string())
                .unwrap_or_default()
                .trim()
                .to_owned();
            let range = attribute.syntax().text_range();
            let value_range = value_node.map(|node| node.text_range()).unwrap_or(range);
            let name = name.text().to_owned();
            let parsed = self.parse_attribute_value(
                AttributeInput {
                    name,
                    value,
                    file: file.file,
                    range,
                    value_range,
                },
                inherited,
                &local,
            );
            let Some(parsed) = parsed else {
                continue;
            };
            if inherited
                .iter()
                .chain(&local)
                .any(|existing| existing.name == parsed.name)
            {
                self.emit(
                    Severity::Error,
                    DUPLICATE_ATTRIBUTE,
                    format!(
                        "The attribute \"{}\" has already been defined.",
                        parsed.name
                    ),
                    file.file,
                    parsed.range,
                );
                continue;
            }
            local.push(parsed);
        }
        local
    }

    fn parse_attribute_value(
        &mut self,
        input: AttributeInput,
        inherited: &[RawAttribute],
        local: &[RawAttribute],
    ) -> Option<RawAttribute> {
        let AttributeInput {
            name,
            value,
            file,
            range,
            value_range,
        } = input;
        let mut frequency_hz = None;
        match name.as_str() {
            "SIDE" => {
                let expected = self
                    .board
                    .map(|board| {
                        board
                            .converters()
                            .iter()
                            .map(|converter| converter.side)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_else(|| vec![BoardSide::Top, BoardSide::Bottom]);
                let parsed_side = match value.as_str() {
                    "TOP" => Some(BoardSide::Top),
                    "BOTTOM" => Some(BoardSide::Bottom),
                    _ => None,
                };
                if !parsed_side.is_some_and(|side| expected.contains(&side)) {
                    self.invalid_attr(
                        &name,
                        &value,
                        format!(
                            "Expected {}.",
                            quote_list(
                                &expected
                                    .iter()
                                    .map(|side| match side {
                                        BoardSide::Top => "TOP".to_owned(),
                                        BoardSide::Bottom => "BOTTOM".to_owned(),
                                    })
                                    .collect::<Vec<_>>()
                            )
                        ),
                        file,
                        value_range,
                    );
                    return None;
                }
            }
            "PINOUT" => {
                let expected = self
                    .board
                    .map(|board| {
                        board
                            .converters()
                            .iter()
                            .map(|converter| converter.version.as_str())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_else(|| vec!["V1", "V2", "PT_ALPHA"]);
                if !expected.contains(&value.as_str()) {
                    self.invalid_attr(
                        &name,
                        &value,
                        format!(
                            "Expected {}.",
                            quote_list(
                                &expected.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>()
                            )
                        ),
                        file,
                        value_range,
                    );
                    return None;
                }
            }
            "PULL" if !matches!(value.as_str(), "UP" | "DOWN" | "KEEP") => {
                self.invalid_attr(
                    &name,
                    &value,
                    "Expected \"UP\", \"DOWN\", or \"KEEP\".",
                    file,
                    value_range,
                );
                return None;
            }
            "STANDARD" => {
                if let Some(board) = self.board {
                    let converter = current_converter(board, inherited.iter().chain(local));
                    if let Some(converter) = converter
                        && !converter
                            .standards
                            .iter()
                            .any(|standard| standard.name == value)
                    {
                        self.invalid_attr(
                            &name,
                            &value,
                            format!(
                                "Expected {}.",
                                quote_list(
                                    &converter
                                        .standards
                                        .iter()
                                        .map(|standard| standard.name.to_owned())
                                        .collect::<Vec<_>>()
                                )
                            ),
                            file,
                            value_range,
                        );
                        return None;
                    }
                }
            }
            "DRIVE" if value.parse::<i32>().is_err() => {
                self.invalid_attr(&name, &value, "Expected an integer.", file, value_range);
                return None;
            }
            "SLEW" if !matches!(value.as_str(), "FAST" | "SLOW") => {
                self.invalid_attr(
                    &name,
                    &value,
                    "Expected \"FAST\" or \"SLOW\".",
                    file,
                    value_range,
                );
                return None;
            }
            "FREQUENCY" => {
                frequency_hz = parse_frequency(&value);
                if frequency_hz.is_none() {
                    self.invalid_attr(
                        &name,
                        &value,
                        "Expected a number followed by a frequency unit (for example 100MHz).",
                        file,
                        value_range,
                    );
                    return None;
                }
            }
            "DIFF_TERM" if !matches!(value.as_str(), "TRUE" | "FALSE") => {
                self.invalid_attr(&name, &value, "Expected TRUE or FALSE.", file, value_range);
                return None;
            }
            "PULL" | "DRIVE" | "SLEW" | "DIFF_TERM" => {}
            _ => {
                self.emit(
                    Severity::Error,
                    ATTRIBUTE,
                    format!("Unknown attribute \"{name}\"."),
                    file,
                    range,
                );
                return None;
            }
        }
        Some(RawAttribute {
            name,
            value,
            file,
            range,
            frequency_hz,
        })
    }

    fn invalid_attr(
        &mut self,
        name: &str,
        value: &str,
        expected: impl std::fmt::Display,
        file: FileId,
        range: TextRange,
    ) {
        self.emit(
            Severity::Error,
            ATTRIBUTE,
            format!("Invalid {name} value \"{value}\". {expected}"),
            file,
            range,
        );
    }

    pub(super) fn validate_pin_attributes(
        &mut self,
        file: FileId,
        range: TextRange,
        port: &PortPath,
        port_direction: Option<PortDirection>,
        resolved_pin: Option<ResolvedPin>,
        effective: &[RawAttribute],
    ) -> Option<PinAttributes> {
        let Some(standard) = effective
            .iter()
            .find(|attribute| attribute.name == "STANDARD")
        else {
            self.emit(
                Severity::Error,
                MISSING_STANDARD,
                format!("The signal \"{port}\" is missing the STANDARD attribute."),
                file,
                range,
            );
            return None;
        };
        let standard_attribute = standard;
        let io_standard = resolved_pin.and_then(|(converter, _)| {
            converter
                .standards
                .iter()
                .find(|io_standard| io_standard.name == standard_attribute.value)
        });
        if self.board.is_some() && io_standard.is_none() {
            return None;
        }

        if let (Some(io_standard), Some(direction)) = (io_standard, port_direction) {
            let direction = match direction {
                PortDirection::Input => PinDirection::Input,
                PortDirection::Output => PinDirection::Output,
                PortDirection::InOut => PinDirection::InOut,
            };
            if !io_standard.directions.contains(&direction) {
                self.emit(
                    Severity::Error,
                    STANDARD_DIRECTION,
                    format!(
                        "The STANDARD \"{}\" does not support the direction \"{direction:?}\".",
                        io_standard.name
                    ),
                    file,
                    range,
                );
                return None;
            }
        }

        let attributes = make_attributes(effective);
        if let Some((converter, resolved)) = resolved_pin
            && let Some(io_standard) = attributes.standard_info(converter.standards)
        {
            let diff_term_enabled = attributes
                .diff_term
                .as_ref()
                .is_some_and(|value| value.value);
            let current_ignores_vcco = port_direction == Some(PortDirection::Input)
                && io_standard.input_any_vcco
                && !diff_term_enabled;
            if !current_ignores_vcco
                && let Some((previous, previous_standard)) =
                    self.set.pins.iter().find_map(|previous| {
                        if previous.bank != Some(resolved.bank) {
                            return None;
                        }
                        let previous_standard =
                            previous.attributes.standard_info(converter.standards)?;
                        let previous_direction = self
                            .top
                            .and_then(|top| top.get(&previous.port.name))
                            .map(|port| port.direction);
                        let ignores_vcco = previous_direction == Some(PortDirection::Input)
                            && previous_standard.input_any_vcco
                            && !previous
                                .attributes
                                .diff_term
                                .as_ref()
                                .is_some_and(|value| value.value);
                        (!ignores_vcco).then_some((previous, previous_standard))
                    })
            {
                let _ = previous;
                if previous_standard.vcco != io_standard.vcco {
                    self.emit(
                        Severity::Error,
                        BANK_VCCO,
                        format!(
                            "The STANDARD \"{}\" requires a VCCO of {} but bank {} requires {} from previous constraints.",
                            io_standard.name, io_standard.vcco, resolved.bank, previous_standard.vcco
                        ),
                        file,
                        range,
                    );
                    return None;
                }
            }
            let Some(bank_vcco) = converter.bank_voltages(resolved.bank) else {
                self.emit(
                    Severity::Error,
                    BANK_VCCO,
                    format!(
                        "Unknown bank {} in pinout {}.",
                        resolved.bank,
                        converter.version.as_str()
                    ),
                    file,
                    range,
                );
                return None;
            };
            if !current_ignores_vcco && !bank_vcco.contains(&io_standard.vcco) {
                self.emit(
                    Severity::Error,
                    BANK_VCCO,
                    format!(
                        "The STANDARD \"{}\" requires a VCCO of {} but bank {} has {}.",
                        io_standard.name,
                        io_standard.vcco,
                        resolved.bank,
                        quote_list(
                            &bank_vcco
                                .iter()
                                .map(|v| (*v).to_owned())
                                .collect::<Vec<_>>()
                        )
                    ),
                    file,
                    range,
                );
                return None;
            }
            if let Some(pull) = &attributes.pull
                && board_is_ice40(self.board)
                && pull.value != PinPull::Up
            {
                self.emit(
                    Severity::Error,
                    PULL,
                    "The Alchitry Cu board only supports PULL(UP).",
                    pull.file,
                    pull.range,
                );
                return None;
            }
            if let Some(drive) = &attributes.drive {
                let Some(supported) = io_standard.drive else {
                    self.emit(
                        Severity::Error,
                        DRIVE,
                        format!(
                            "The STANDARD \"{}\" does not support drive values.",
                            io_standard.name
                        ),
                        drive.file,
                        drive.range,
                    );
                    return None;
                };
                if !u8::try_from(drive.value)
                    .ok()
                    .is_some_and(|value| supported.contains(&value))
                {
                    self.emit(
                        Severity::Error,
                        DRIVE,
                        format!(
                            "The STANDARD \"{}\" does not support the drive value \"{}\". Expected {}.",
                            io_standard.name,
                            drive.value,
                            quote_list(&supported.iter().map(|v| v.to_string()).collect::<Vec<_>>())
                        ),
                        drive.file,
                        drive.range,
                    );
                    return None;
                }
            }
            if let Some(slew) = &attributes.slew {
                let parsed_slew = match slew.value.as_str() {
                    "FAST" => Some(PinSlew::Fast),
                    "SLOW" => Some(PinSlew::Slow),
                    _ => None,
                };
                let Some(supported) = io_standard.slew else {
                    self.emit(
                        Severity::Error,
                        SLEW,
                        format!(
                            "The STANDARD \"{}\" does not support slew values.",
                            io_standard.name
                        ),
                        slew.file,
                        slew.range,
                    );
                    return None;
                };
                if !parsed_slew.is_some_and(|value| supported.contains(&value)) {
                    self.emit(
                        Severity::Error,
                        SLEW,
                        format!(
                            "The STANDARD \"{}\" does not support the slew value \"{}\".",
                            io_standard.name, slew.value
                        ),
                        slew.file,
                        slew.range,
                    );
                    return None;
                }
            }
            if let Some(diff_term) = &attributes.diff_term {
                if !io_standard.diff_term {
                    self.emit(
                        Severity::Error,
                        DIFF_TERM,
                        format!(
                            "The STANDARD \"{}\" does not support differential termination.",
                            io_standard.name
                        ),
                        diff_term.file,
                        diff_term.range,
                    );
                    return None;
                }
                if diff_term.value
                    && self.set.pins.iter().any(|previous| {
                        previous.bank == Some(resolved.bank)
                            && previous
                                .attributes
                                .standard_info(converter.standards)
                                .is_some_and(|previous_standard| {
                                    previous_standard.vcco != io_standard.vcco
                                })
                    })
                {
                    self.emit(
                        Severity::Error,
                        DIFF_TERM,
                        format!(
                            "Differential termination requires that VCCO be set to {} but bank {} does not use it.",
                            io_standard.vcco, resolved.bank
                        ),
                        diff_term.file,
                        diff_term.range,
                    );
                    return None;
                }
            }
        }

        Some(attributes)
    }
}

fn parse_frequency(value: &str) -> Option<u64> {
    let value = value.trim();
    let unit_start = value.find(|character: char| character.is_ascii_alphabetic())?;
    let number = value[..unit_start].trim().parse::<f64>().ok()?;
    let unit = value[unit_start..].trim().to_ascii_lowercase();
    let scale = match unit.as_str() {
        "hz" => 1.0,
        "khz" => 1_000.0,
        "mhz" => 1_000_000.0,
        "ghz" => 1_000_000_000.0,
        _ => return None,
    };
    let result = (number * scale).round();
    (result.is_finite() && result >= 0.0 && result <= u64::MAX as f64).then_some(result as u64)
}

fn make_attributes(attributes: &[RawAttribute]) -> PinAttributes {
    let first = |name| attributes.iter().find(|attribute| attribute.name == name);
    PinAttributes {
        standard: first("STANDARD").map(|attribute| locate(attribute, attribute.value.clone())),
        pull: first("PULL").and_then(|attribute| {
            let value = match attribute.value.as_str() {
                "UP" => PinPull::Up,
                "DOWN" => PinPull::Down,
                "KEEP" => PinPull::Keep,
                _ => return None,
            };
            Some(locate(attribute, value))
        }),
        drive: first("DRIVE").and_then(|attribute| {
            attribute
                .value
                .parse::<i32>()
                .ok()
                .map(|value| locate(attribute, value))
        }),
        slew: first("SLEW").map(|attribute| locate(attribute, attribute.value.clone())),
        frequency_hz: first("FREQUENCY")
            .and_then(|attribute| attribute.frequency_hz.map(|value| locate(attribute, value))),
        diff_term: first("DIFF_TERM").and_then(|attribute| match attribute.value.as_str() {
            "TRUE" => Some(locate(attribute, true)),
            "FALSE" => Some(locate(attribute, false)),
            _ => None,
        }),
    }
}

fn locate<T>(attribute: &RawAttribute, value: T) -> Located<T> {
    Located {
        value,
        file: attribute.file,
        range: attribute.range,
    }
}

fn board_is_ice40(board: Option<Board>) -> bool {
    board.is_some_and(|board| board.family() == alchitry_boards::FpgaFamily::Ice40)
}

#[cfg(test)]
mod tests {
    use super::parse_frequency;

    #[test]
    fn parse_frequency_handles_units_decimals_spaces_and_rejects_invalid_strings() {
        assert_eq!(parse_frequency("0Hz"), Some(0));
        assert_eq!(parse_frequency("50Hz"), Some(50));
        assert_eq!(parse_frequency("100hz"), Some(100));
        assert_eq!(parse_frequency("1kHz"), Some(1_000));
        assert_eq!(parse_frequency("2.5KHz"), Some(2_500));
        assert_eq!(parse_frequency("12.5MHz"), Some(12_500_000));
        assert_eq!(parse_frequency("100 MHz"), Some(100_000_000));
        assert_eq!(parse_frequency("1.25GHz"), Some(1_250_000_000));

        assert_eq!(parse_frequency("100"), None);
        assert_eq!(parse_frequency("-5MHz"), None);
        assert_eq!(parse_frequency("abcMHz"), None);
        assert_eq!(parse_frequency("100THz"), None);
    }
}
