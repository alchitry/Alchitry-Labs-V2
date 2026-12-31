use acf_syntax::{
    ast::{AstNode, Pin, PortName},
    parse,
};
use alchitry_boards::{Board, BoardSide, ConverterVersion, Pin as BoardPin, PinConverter};
use alchitry_diagnostics::{FileId, Severity};
use text_size::TextRange;

use super::{
    CONVERTER, Checker, DUPLICATE_PIN, DUPLICATE_PORT, NATIVE_SUBSTITUTION, PORT_SELECTION,
    UNKNOWN_PIN, UNKNOWN_PORT, attrs::RawAttribute,
};
use crate::{
    export::exported_port_path,
    model::{ConstraintFile, NativePortType, PinConstraint, PortPath, PortType, Selector, TopPort},
};

impl Checker<'_> {
    pub(super) fn check_pin(
        &mut self,
        file: &ConstraintFile,
        pin: &Pin,
        inherited: &[RawAttribute],
    ) {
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
                        "Unknown top-level port \"{}\" (this constraint will be ignored). Check the spelling against the top module's ports or remove the constraint.",
                        port.name
                    ),
                    file.file,
                    port_node.syntax().text_range(),
                );
                return;
            };
            let selected = match select_port(top_port, &port.selectors) {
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
                    format!(
                        "Port \"{port}\" is wider than 1 bit. Index a single bit (e.g. '{port}[0]') for each pin constraint."
                    ),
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
                let side_name = match converter.side {
                    BoardSide::Top => "top",
                    BoardSide::Bottom => "bottom",
                };
                self.emit(
                    Severity::Error,
                    UNKNOWN_PIN,
                    format!(
                        "Pin \"{pin_name}\" does not exist in pinout {} ({side_name} side) of the {}. Check the board pinout or adjust PINOUT/SIDE.",
                        converter.version.as_str(),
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

        let Some(attributes) = self.validate_pin_attributes(
            file.file,
            range,
            &port,
            port_direction,
            resolved_pin,
            &effective,
        ) else {
            return;
        };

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
                format!(
                    "Pin \"{pin_name}\" is already connected to another port. Use a different pin or remove the duplicate constraint."
                ),
                file.file,
                pin.syntax().text_range(),
            );
            return;
        }
        if self.set.pins.iter().any(|existing| {
            existing.port == port
                || (resolved_port.is_some() && existing.resolved_port == resolved_port)
        }) {
            self.emit(
                Severity::Error,
                DUPLICATE_PORT,
                format!(
                    "Port \"{port}\" is already constrained to a pin. Remove the duplicate constraint."
                ),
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

    pub(super) fn resolve_native_pin(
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
                "Cannot resolve pin converter because no board is configured for this project.",
                file,
                range,
            );
            return None;
        };
        let Some(converter) = current_converter(board, attributes) else {
            let version = attributes
                .iter()
                .find(|attribute| attribute.name == "PINOUT")
                .map(|attribute| attribute.value.as_str())
                .unwrap_or_else(|| {
                    board
                        .converters()
                        .first()
                        .map_or("V1", |converter| converter.version.as_str())
                });
            let side = attributes
                .iter()
                .find(|attribute| attribute.name == "SIDE")
                .map(|attribute| attribute.value.as_str())
                .unwrap_or("TOP");
            self.emit(
                Severity::Error,
                NATIVE_SUBSTITUTION,
                format!(
                    "No compatible pin converter found for pinout {version} on side {side} of board {}. Check PINOUT and SIDE attributes.",
                    board.name()
                ),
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
                    format!("ACF pin \"{name}\" was not found in the active board pinout. Check the pin name or PINOUT/SIDE attributes."),
                    file,
                    range,
                );
                None
            }
        }
    }

    pub(super) fn resolve_native_port(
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
        match select_port(top_port, &path.selectors) {
            Ok((Some(1), resolved)) => Some(exported_port_path(&path, top).unwrap_or(resolved)),
            Ok((None, _)) => Some(path.to_string()),
            Ok(_) => {
                self.emit(
                    Severity::Error,
                    NATIVE_SUBSTITUTION,
                    format!(
                        "Port \"{text}\" is wider than 1 bit. Index a single bit (e.g. '{text}[0]')."
                    ),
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

pub(super) fn current_converter<'a>(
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
    top_port: &TopPort,
    selectors: &[Selector],
) -> Result<(Option<u64>, String), String> {
    if let Some(shape) = &top_port.sv_shape {
        let (width, path) = select_native_sv_type(shape, selectors, &top_port.name)?;
        if shape.bit_count() == Some(1)
            && width == Some(1)
            && !matches!(shape, NativePortType::Array { .. })
        {
            let normalized = match shape {
                NativePortType::Bits {
                    range: Some((left, right)),
                    ..
                } if left == right && *left != 0 => format!("{}[{left}]", top_port.name),
                _ => top_port.name.clone(),
            };
            Ok((width, normalized))
        } else {
            Ok((width, path))
        }
    } else {
        let (width, path) = select_type(&top_port.width, selectors, &top_port.name)?;
        if top_port.width.bit_count() == Some(1) && width == Some(1) {
            Ok((width, top_port.name.clone()))
        } else {
            Ok((width, path))
        }
    }
}

fn select_native_sv_type(
    ty: &NativePortType,
    selectors: &[Selector],
    path: &str,
) -> Result<(Option<u64>, String), String> {
    let Some((selector, rest)) = selectors.split_first() else {
        if let NativePortType::Array { left, right, .. } = ty
            && ty.bit_count() == Some(1)
        {
            let index = (*left).min(*right);
            return Err(format!(
                "Array port '{path}' must be indexed (e.g. '{path}[{index}]')."
            ));
        }
        let normalized = match ty {
            NativePortType::Bits {
                width: 1,
                range: Some((left, right)),
            } if left == right && *left != 0 => format!("{path}[{left}]"),
            _ => path.to_owned(),
        };
        return Ok((ty.bit_count(), normalized));
    };
    match (ty, selector) {
        (
            NativePortType::Bits {
                width,
                range: Some((left, right)),
            },
            Selector::Index(index),
        ) => {
            if !NativePortType::contains_index(*left, *right, *index) {
                let lo = (*left).min(*right);
                let hi = (*left).max(*right);
                return Err(format!(
                    "Index {index} is out of bounds for port '{path}' (valid range is {lo}..={hi})."
                ));
            }
            if !rest.is_empty() {
                return Err(format!("Port {path} is not an array or struct."));
            }
            let selected = if *width == 1 && *left == 0 && *right == 0 {
                path.to_owned()
            } else {
                format!("{path}[{index}]")
            };
            Ok((Some(1), selected))
        }
        (NativePortType::Bits { width, range: None }, Selector::Index(index)) => {
            if *index >= *width {
                return Err(format!(
                    "Index {index} is out of bounds for port '{path}' (width {width}; valid range is 0..{}).",
                    width.saturating_sub(1)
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
        (
            NativePortType::Array {
                left,
                right,
                element,
                ..
            },
            Selector::Index(index),
        ) => {
            if !NativePortType::contains_index(*left, *right, *index) {
                let lo = (*left).min(*right);
                let hi = (*left).max(*right);
                return Err(format!(
                    "Index {index} is out of bounds for port '{path}' (valid range is {lo}..={hi})."
                ));
            }
            select_native_sv_type(element, rest, &format!("{path}[{index}]"))
        }
        (NativePortType::Struct(members), Selector::Member(member)) => {
            let Some((_, member_type)) = members.iter().find(|(name, _)| name == member) else {
                return Err(format!(
                    "Unknown struct member \"{member}\" in port {path}."
                ));
            };
            select_native_sv_type(member_type, rest, &format!("{path}.{member}"))
        }
        (NativePortType::Unknown, _) => Ok((None, path.to_owned())),
        (NativePortType::Bits { .. }, Selector::Member(member))
        | (NativePortType::Array { .. }, Selector::Member(member)) => Err(format!(
            "Port {path} is not a struct; it has no member \"{member}\"."
        )),
        (NativePortType::Struct(_), Selector::Index(index)) => Err(format!(
            "Port {path} is not an array; it cannot be indexed by {index}."
        )),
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
                    "Index {index} is out of bounds for port '{path}' (width {width}; valid range is 0..{}).",
                    width.saturating_sub(1)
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
                    "Index {index} is out of bounds for port '{path}' (size {size}; valid range is 0..{}).",
                    size.saturating_sub(1)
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

pub(super) type ResolvedPin = (&'static PinConverter, BoardPin);
