use acf_syntax::{
    ast::{AstNode, Attribute, NativeBlock as AstNativeBlock, Pin, PortName},
    parse,
};
use alchitry_boards::{Board, BoardSide, ConverterVersion, PinConverter, PinDirection, PinSlew};
use alchitry_diagnostics::{Diagnostic, FileId, Origin, Severity};
use text_size::{TextRange, TextSize};

use crate::model::{
    ConstraintFile, ConstraintFormat, ConstraintSet, Located, NativeBlock, PinAttributes,
    PinConstraint, PinPull, PortDirection, PortPath, PortType, Selector, TopPorts,
};

const SYNTAX: &str = "C0001";
const ATTRIBUTE: &str = "C0101";
const DUPLICATE_ATTRIBUTE: &str = "C0102";
const CONVERTER: &str = "C0201";
const UNKNOWN_PIN: &str = "C0202";
const MISSING_STANDARD: &str = "C0203";
const STANDARD_DIRECTION: &str = "C0204";
const BANK_VCCO: &str = "C0205";
const PULL: &str = "C0206";
const DRIVE: &str = "C0207";
const SLEW: &str = "C0208";
const DIFF_TERM: &str = "C0209";
const PORT_SELECTION: &str = "C0301";
const DUPLICATE_PIN: &str = "C0302";
const DUPLICATE_PORT: &str = "C0303";
const UNKNOWN_PORT: &str = "C0304";
const NATIVE_SUBSTITUTION: &str = "C0401";
const COVERAGE: &str = "C0501";
const PARTIAL_COVERAGE: &str = "C0502";
const NATIVE_UNCHECKED: &str = "C0999";

#[derive(Clone, Debug)]
struct RawAttribute {
    name: String,
    value: String,
    file: FileId,
    range: TextRange,
    frequency_hz: Option<u64>,
}

struct AttributeInput {
    name: String,
    value: String,
    file: FileId,
    range: TextRange,
    value_range: TextRange,
}

struct Checker<'a> {
    board: Option<Board>,
    top: Option<&'a TopPorts>,
    set: ConstraintSet,
    diagnostics: Vec<Diagnostic>,
}

pub fn check_acf(
    files: &[ConstraintFile],
    board: Option<Board>,
    top: Option<&TopPorts>,
) -> (ConstraintSet, Vec<Diagnostic>) {
    let mut files = files.to_vec();
    files.sort_by(|left, right| {
        left.library
            .cmp(&right.library)
            .reverse()
            .then_with(|| left.path.cmp(&right.path))
    });

    let mut checker = Checker {
        board,
        top,
        set: ConstraintSet::default(),
        diagnostics: Vec::new(),
    };
    for file in files {
        let parsed = parse(&file.text);
        for error in parsed.errors() {
            checker.emit(
                Severity::Error,
                SYNTAX,
                error.message.clone(),
                file.file,
                error.range,
            );
        }
        checker.walk_source(&file, &parsed.tree().syntax().clone(), &[]);
    }
    (checker.set, checker.diagnostics)
}

pub fn check_coverage(
    constraints: &ConstraintSet,
    top: &TopPorts,
    mig_present: bool,
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    for port in &top.ports {
        if mig_present && port.name.starts_with("ddr3_") {
            continue;
        }
        let Some(expected) = leaf_paths(&port.name, &port.width, 4096) else {
            continue;
        };
        let constrained: Vec<_> = constraints
            .pins
            .iter()
            .filter(|pin| pin.port.name == port.name)
            .filter_map(|pin| pin.resolved_port.as_deref())
            .collect();
        let missing: Vec<_> = expected
            .iter()
            .filter(|path| !constrained.contains(&path.as_str()))
            .collect();
        if missing.len() == expected.len() {
            diagnostics.push(diagnostic(
                Severity::Error,
                COVERAGE,
                format!("Top level port {} isn't constrained.", port.name),
                port.file,
                port.range,
            ));
        } else if !missing.is_empty() {
            let shown = missing
                .iter()
                .take(32)
                .map(|path| path.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let suffix = if missing.len() > 32 {
                format!(" (and {} more)", missing.len() - 32)
            } else {
                String::new()
            };
            diagnostics.push(diagnostic(
                Severity::Warning,
                PARTIAL_COVERAGE,
                format!(
                    "Top level port {} is only partially constrained. Missing: {shown}{suffix}.",
                    port.name
                ),
                port.file,
                port.range,
            ));
        }
    }
    diagnostics
}

pub fn not_checked_diagnostic(
    file: FileId,
    range: TextRange,
    format: ConstraintFormat,
) -> Diagnostic {
    diagnostic(
        Severity::Info,
        NATIVE_UNCHECKED,
        format!("{} constraints are not checked yet.", format.name()),
        file,
        range,
    )
}

impl Checker<'_> {
    fn emit(
        &mut self,
        severity: Severity,
        code: &'static str,
        message: impl Into<String>,
        file: FileId,
        range: TextRange,
    ) {
        self.diagnostics
            .push(diagnostic(severity, code, message, file, range));
    }

    fn walk_source(
        &mut self,
        file: &ConstraintFile,
        source: &acf_syntax::SyntaxNode,
        inherited: &[RawAttribute],
    ) {
        for child in source.children() {
            match child.kind() {
                acf_syntax::SyntaxKind::ATTRIBUTE_BLOCK => {
                    let attributes = child
                        .children()
                        .filter_map(Attribute::cast)
                        .collect::<Vec<_>>();
                    let diagnostic_count = self.diagnostics.len();
                    let mut effective = inherited.to_vec();
                    effective.extend(self.parse_attributes(&attributes, file, inherited));
                    if self.diagnostics[diagnostic_count..]
                        .iter()
                        .any(|diagnostic| diagnostic.severity == Severity::Error)
                    {
                        continue;
                    }
                    self.walk_source(file, &child, &effective);
                }
                acf_syntax::SyntaxKind::PIN => {
                    if let Some(pin) = Pin::cast(child) {
                        self.check_pin(file, &pin, inherited);
                    }
                }
                acf_syntax::SyntaxKind::NATIVE => {
                    if let Some(native) = AstNativeBlock::cast(child) {
                        self.check_native(file, &native, inherited);
                    }
                }
                _ => {}
            }
        }
    }

    fn parse_attributes(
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

    fn check_pin(&mut self, file: &ConstraintFile, pin: &Pin, inherited: &[RawAttribute]) {
        if pin
            .syntax()
            .descendants()
            .any(|node| node.kind() == acf_syntax::SyntaxKind::ERROR)
        {
            return;
        }
        let Some(port_node) = pin.port() else {
            return;
        };
        let Some(port) = port_path(&port_node) else {
            return;
        };
        let range = pin.syntax().text_range();
        let local_attributes = pin.attributes().collect::<Vec<_>>();
        let diagnostic_count = self.diagnostics.len();
        let mut effective = inherited.to_vec();
        effective.extend(self.parse_attributes(&local_attributes, file, inherited));
        if self.diagnostics[diagnostic_count..]
            .iter()
            .any(|diagnostic| diagnostic.severity == Severity::Error)
        {
            return;
        }

        let mut resolved_port = None;
        let mut port_direction = None;
        if let Some(top) = self.top {
            let Some(top_port) = top.get(&port.name) else {
                self.emit(
                    Severity::Warning,
                    UNKNOWN_PORT,
                    format!(
                        "Unknown port name \"{}\". This constraint will be ignored.",
                        port.name
                    ),
                    file.file,
                    port_node.syntax().text_range(),
                );
                return;
            };
            let selected = match select_port(&top_port.width, &port.selectors, &port.name) {
                Ok(selected) => selected,
                Err(message) => {
                    self.emit(
                        Severity::Error,
                        PORT_SELECTION,
                        message,
                        file.file,
                        port_node.syntax().text_range(),
                    );
                    return;
                }
            };
            if selected.0.is_some_and(|width| width != 1) {
                self.emit(
                    Severity::Error,
                    PORT_SELECTION,
                    format!("The signal \"{port}\" is wider than a single bit!"),
                    file.file,
                    port_node.syntax().text_range(),
                );
                return;
            }
            resolved_port = selected.0.map(|_| selected.1);
            port_direction = Some(top_port.direction);
        }

        let pin_name = match pin.pin() {
            Some(pin_name) => pin_name,
            None => return,
        };
        let converter = self
            .board
            .and_then(|board| current_converter(board, &effective));
        let resolved_pin = if let Some(board) = self.board {
            let Some(converter) = converter else {
                let version = effective
                    .iter()
                    .find(|attribute| attribute.name == "PINOUT")
                    .map(|attribute| attribute.value.as_str())
                    .unwrap_or_else(|| board.converters()[0].version.as_str());
                let side = effective
                    .iter()
                    .find(|attribute| attribute.name == "SIDE")
                    .map(|attribute| attribute.value.as_str())
                    .unwrap_or("Top");
                self.emit(
                    Severity::Error,
                    CONVERTER,
                    format!("Failed to find a compatible pin converter for pinout {version} on side {side} of the board {}.", board.name()),
                    file.file,
                    pin.syntax().text_range(),
                );
                return;
            };
            let Some(resolved) = converter.pin(&pin_name) else {
                self.emit(
                    Severity::Error,
                    UNKNOWN_PIN,
                    format!(
                        "Pin \"{pin_name}\" does not exist in pinout {} on side {:?} of the {}.",
                        converter.version.as_str(),
                        converter.side,
                        board.name()
                    ),
                    file.file,
                    pin.syntax().text_range(),
                );
                return;
            };
            Some((converter, *resolved))
        } else {
            None
        };

        let Some(standard) = effective
            .iter()
            .find(|attribute| attribute.name == "STANDARD")
        else {
            self.emit(
                Severity::Error,
                MISSING_STANDARD,
                format!("The signal \"{port}\" is missing the STANDARD attribute."),
                file.file,
                range,
            );
            return;
        };
        let standard_attribute = standard;
        let io_standard = resolved_pin.and_then(|(converter, _)| {
            converter
                .standards
                .iter()
                .find(|io_standard| io_standard.name == standard_attribute.value)
        });
        if self.board.is_some() && io_standard.is_none() {
            return;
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
                    file.file,
                    range,
                );
                return;
            }
        }

        let attributes = make_attributes(&effective);
        if let Some((converter, resolved)) = resolved_pin
            && let Some(io_standard) = attributes.standard_info(converter.standards)
        {
            if let Some((previous, previous_standard)) = self.set.pins.iter().find_map(|previous| {
                if previous.bank != Some(resolved.bank) {
                    return None;
                }
                let previous_standard = previous.attributes.standard_info(converter.standards)?;
                let previous_direction = self
                    .top
                    .and_then(|top| top.get(&previous.port.name))
                    .map(|port| port.direction);
                let ignores_vcco = previous_direction != Some(PortDirection::Output)
                    && previous_standard.input_any_vcco
                    && !previous
                        .attributes
                        .diff_term
                        .as_ref()
                        .is_some_and(|value| value.value);
                (!ignores_vcco).then_some((previous, previous_standard))
            }) {
                let _ = previous;
                if previous_standard.vcco != io_standard.vcco {
                    self.emit(
                                Severity::Error,
                                BANK_VCCO,
                                format!("The STANDARD \"{}\" requires a VCCO of {} but bank {} requires {} from previous constraints.", io_standard.name, io_standard.vcco, resolved.bank, previous_standard.vcco),
                                file.file,
                                range,
                            );
                    return;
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
                    file.file,
                    range,
                );
                return;
            };
            let any_vcco_input =
                port_direction == Some(PortDirection::Input) && io_standard.input_any_vcco;
            if !any_vcco_input && !bank_vcco.contains(&io_standard.vcco) {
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
                    file.file,
                    range,
                );
                return;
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
                return;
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
                    return;
                };
                if !u8::try_from(drive.value)
                    .ok()
                    .is_some_and(|value| supported.contains(&value))
                {
                    self.emit(Severity::Error, DRIVE, format!("The STANDARD \"{}\" does not support the drive value \"{}\". Expected {}.", io_standard.name, drive.value, quote_list(&supported.iter().map(|v| v.to_string()).collect::<Vec<_>>())), drive.file, drive.range);
                    return;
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
                    return;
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
                    return;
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
                    return;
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
                    self.emit(Severity::Error, DIFF_TERM, format!("Differential termination requires that VCCO be set to {} but bank {} does not use it.", io_standard.vcco, resolved.bank), diff_term.file, diff_term.range);
                    return;
                }
            }
        }

        let physical_pin = resolved_pin
            .map(|(_, resolved)| resolved.fpga_pin.to_owned())
            .unwrap_or(pin_name.clone());
        if self
            .set
            .pins
            .iter()
            .any(|existing| existing.fpga_pin.as_deref().unwrap_or(&existing.pin) == physical_pin)
        {
            self.emit(
                Severity::Error,
                DUPLICATE_PIN,
                format!("The pin \"{pin_name}\" has already been connected!"),
                file.file,
                pin.syntax().text_range(),
            );
            return;
        }
        if self.set.pins.iter().any(|existing| existing.port == port) {
            self.emit(
                Severity::Error,
                DUPLICATE_PORT,
                format!("The port \"{port}\" has already been connected!"),
                file.file,
                port_node.syntax().text_range(),
            );
            return;
        }

        self.set.pins.push(PinConstraint {
            port,
            resolved_port,
            pin: pin_name,
            fpga_pin: resolved_pin.map(|(_, pin)| pin.fpga_pin.to_owned()),
            bank: resolved_pin.map(|(_, pin)| pin.bank),
            attributes,
            file: file.file,
            range,
        });
    }

    fn check_native(
        &mut self,
        file: &ConstraintFile,
        native: &AstNativeBlock,
        inherited: &[RawAttribute],
    ) {
        let Some(body_range) = native.body_range() else {
            return;
        };
        let start = usize::from(body_range.start());
        let end = usize::from(body_range.end());
        let Some(body) = file.text.get(start..end) else {
            return;
        };
        let converted = substitute_native(self, body, start, file.file, inherited);
        self.set.native.push(NativeBlock {
            text: converted,
            file: file.file,
            range: native.syntax().text_range(),
        });
    }
}

fn substitute_native(
    checker: &mut Checker<'_>,
    body: &str,
    body_start: usize,
    file: FileId,
    attributes: &[RawAttribute],
) -> String {
    let mut output = String::new();
    let mut cursor = 0;
    while cursor < body.len() {
        let next = ["acf_pin", "acf_port"]
            .iter()
            .filter_map(|function| {
                body[cursor..]
                    .find(function)
                    .map(|offset| (cursor + offset, *function))
            })
            .min_by_key(|(offset, _)| *offset);
        let Some((start, function)) = next else {
            output.push_str(&body[cursor..]);
            break;
        };
        let function_end = start + function.len();
        let previous_is_word = start > 0 && body.as_bytes()[start - 1].is_ascii_alphanumeric()
            || start > 0 && body.as_bytes()[start - 1] == b'_';
        let next_is_word = body
            .as_bytes()
            .get(function_end)
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_');
        if previous_is_word || next_is_word {
            output.push_str(&body[cursor..function_end]);
            cursor = function_end;
            continue;
        }
        let mut open = function_end;
        while body
            .as_bytes()
            .get(open)
            .is_some_and(u8::is_ascii_whitespace)
        {
            open += 1;
        }
        if body.as_bytes().get(open) != Some(&b'(') {
            output.push_str(&body[cursor..function_end]);
            cursor = function_end;
            continue;
        }
        let Some(close_offset) = body[open + 1..].find(')') else {
            output.push_str(&body[cursor..]);
            break;
        };
        let close = open + 1 + close_offset;
        let argument = &body[open + 1..close];
        if argument.is_empty() {
            output.push_str(&body[cursor..close + 1]);
            cursor = close + 1;
            continue;
        }
        output.push_str(&body[cursor..start]);
        let argument_range = range_from_bytes(body_start + open + 1, body_start + close);
        let replacement = if function == "acf_pin" {
            checker.resolve_native_pin(argument, file, argument_range, attributes)
        } else {
            checker.resolve_native_port(argument, file, argument_range)
        };
        output.push_str(&replacement.unwrap_or_default());
        cursor = close + 1;
    }
    output
}

impl Checker<'_> {
    fn resolve_native_pin(
        &mut self,
        name: &str,
        file: FileId,
        range: TextRange,
        attributes: &[RawAttribute],
    ) -> Option<String> {
        let Some(board) = self.board else {
            self.emit(
                Severity::Error,
                NATIVE_SUBSTITUTION,
                "Failed to resolve a pin converter!",
                file,
                range,
            );
            return None;
        };
        let Some(converter) = current_converter(board, attributes) else {
            self.emit(
                Severity::Error,
                NATIVE_SUBSTITUTION,
                "Failed to resolve a pin converter!",
                file,
                range,
            );
            return None;
        };
        match converter.pin(name) {
            Some(pin) => Some(pin.fpga_pin.to_owned()),
            None => {
                self.emit(
                    Severity::Error,
                    NATIVE_SUBSTITUTION,
                    format!("ACF pin \"{name}\" not found!"),
                    file,
                    range,
                );
                None
            }
        }
    }

    fn resolve_native_port(
        &mut self,
        text: &str,
        file: FileId,
        range: TextRange,
    ) -> Option<String> {
        let Some(top) = self.top else {
            self.emit(
                Severity::Error,
                NATIVE_SUBSTITUTION,
                format!("Unknown port name \"{text}\"."),
                file,
                range,
            );
            return None;
        };
        let synthetic = format!("pin {text} __ACF_NATIVE_PIN__\n");
        let parsed = parse(&synthetic);
        let Some(port) = parsed.tree().pins().next().and_then(|pin| pin.port()) else {
            self.emit(
                Severity::Error,
                NATIVE_SUBSTITUTION,
                format!("Unknown port name \"{text}\"."),
                file,
                range,
            );
            return None;
        };
        let path = port_path(&port)?;
        let Some(top_port) = top.get(&path.name) else {
            self.emit(
                Severity::Error,
                NATIVE_SUBSTITUTION,
                format!("Unknown port name \"{}\".", path.name),
                file,
                range,
            );
            return None;
        };
        match select_port(&top_port.width, &path.selectors, &path.name) {
            Ok((Some(1), resolved)) => Some(resolved),
            Ok((None, _)) => Some(path.to_string()),
            Ok(_) => {
                self.emit(
                    Severity::Error,
                    NATIVE_SUBSTITUTION,
                    format!("The signal \"{text}\" is wider than a single bit!"),
                    file,
                    range,
                );
                None
            }
            Err(message) => {
                self.emit(Severity::Error, NATIVE_SUBSTITUTION, message, file, range);
                None
            }
        }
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

fn current_converter<'a>(
    board: Board,
    attributes: impl IntoIterator<Item = &'a RawAttribute>,
) -> Option<&'static PinConverter> {
    let attributes = attributes.into_iter().collect::<Vec<_>>();
    let version = attributes
        .iter()
        .find(|attribute| attribute.name == "PINOUT")
        .and_then(|attribute| parse_version(&attribute.value))
        .unwrap_or(board.converters().first()?.version);
    let side = attributes
        .iter()
        .find(|attribute| attribute.name == "SIDE")
        .and_then(|attribute| match attribute.value.as_str() {
            "TOP" => Some(BoardSide::Top),
            "BOTTOM" => Some(BoardSide::Bottom),
            _ => None,
        })
        .unwrap_or(BoardSide::Top);
    board
        .converters()
        .iter()
        .copied()
        .find(|converter| converter.version == version && converter.side == side)
}

fn parse_version(value: &str) -> Option<ConverterVersion> {
    match value {
        "V1" => Some(ConverterVersion::V1),
        "V2" => Some(ConverterVersion::V2),
        "PT_ALPHA" => Some(ConverterVersion::PtAlpha),
        _ => None,
    }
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

fn port_path(port: &PortName) -> Option<PortPath> {
    let segments = port.segments();
    let first = segments.first()?;
    let mut selectors = first
        .indices
        .iter()
        .copied()
        .map(Selector::Index)
        .collect::<Vec<_>>();
    for segment in segments.iter().skip(1) {
        selectors.push(Selector::Member(segment.name.clone()));
        selectors.extend(segment.indices.iter().copied().map(Selector::Index));
    }
    Some(PortPath {
        name: first.name.clone(),
        selectors,
    })
}

fn select_port(
    ty: &PortType,
    selectors: &[Selector],
    base: &str,
) -> Result<(Option<u64>, String), String> {
    let (width, path) = select_type(ty, selectors, base)?;
    if ty.bit_count() == Some(1) && width == Some(1) {
        Ok((width, base.to_owned()))
    } else {
        Ok((width, path))
    }
}

fn select_type(
    ty: &PortType,
    selectors: &[Selector],
    path: &str,
) -> Result<(Option<u64>, String), String> {
    let Some((selector, rest)) = selectors.split_first() else {
        return Ok((ty.bit_count(), path.to_owned()));
    };
    match (ty, selector) {
        (PortType::Bits(width), Selector::Index(index)) => {
            if *index >= *width {
                return Err(format!(
                    "Index {index} is out of bounds for port {path} (width {width})."
                ));
            }
            if !rest.is_empty() {
                return Err(format!("Port {path} is not an array or struct."));
            }
            let selected = if *width == 1 {
                path.to_owned()
            } else {
                format!("{path}[{index}]")
            };
            Ok((Some(1), selected))
        }
        (PortType::Array(size, element), Selector::Index(index)) => {
            if index >= size {
                return Err(format!(
                    "Index {index} is out of bounds for port {path} (size {size})."
                ));
            }
            select_type(element, rest, &format!("{path}[{index}]"))
        }
        (PortType::Struct(members), Selector::Member(member)) => {
            let Some((_, member_type)) = members.iter().find(|(name, _)| name == member) else {
                return Err(format!(
                    "Unknown struct member \"{member}\" in port {path}."
                ));
            };
            select_type(member_type, rest, &format!("{path}.{member}"))
        }
        (PortType::Unknown, _) => Ok((None, path.to_owned())),
        (PortType::Bits(_), Selector::Member(member)) => Err(format!(
            "Port {path} is not a struct; it has no member \"{member}\"."
        )),
        (PortType::Array(_, _), Selector::Member(member)) => Err(format!(
            "Port {path} is not a struct; it has no member \"{member}\"."
        )),
        (PortType::Struct(_), Selector::Index(index)) => Err(format!(
            "Port {path} is not an array; it cannot be indexed by {index}."
        )),
    }
}

fn leaf_paths(name: &str, ty: &PortType, limit: u64) -> Option<Vec<String>> {
    let count = ty.bit_count()?;
    if count > limit {
        return None;
    }
    let mut paths = Vec::with_capacity(count as usize);
    collect_leaf_paths(name, ty, &mut paths);
    Some(paths)
}

fn collect_leaf_paths(prefix: &str, ty: &PortType, output: &mut Vec<String>) {
    match ty {
        PortType::Bits(width) if *width == 1 => output.push(prefix.to_owned()),
        PortType::Bits(width) => {
            output.extend((0..*width).map(|index| format!("{prefix}[{index}]")))
        }
        PortType::Array(size, element) => {
            for index in 0..*size {
                collect_leaf_paths(&format!("{prefix}[{index}]"), element, output);
            }
        }
        PortType::Struct(members) => {
            for (name, member) in members {
                collect_leaf_paths(&format!("{prefix}.{name}"), member, output);
            }
        }
        PortType::Unknown => {}
    }
}

fn board_is_ice40(board: Option<Board>) -> bool {
    board.is_some_and(|board| board.family() == alchitry_boards::FpgaFamily::Ice40)
}

fn quote_list(items: &[String]) -> String {
    items
        .iter()
        .map(|item| format!("\"{item}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

fn diagnostic(
    severity: Severity,
    code: &'static str,
    message: impl Into<String>,
    file: FileId,
    range: TextRange,
) -> Diagnostic {
    Diagnostic {
        severity,
        code,
        message: message.into(),
        file,
        range,
        labels: Vec::new(),
        notes: Vec::new(),
        origin: Origin::Constraint,
    }
}

fn range_from_bytes(start: usize, end: usize) -> TextRange {
    TextRange::new(TextSize::from(start as u32), TextSize::from(end as u32))
}
