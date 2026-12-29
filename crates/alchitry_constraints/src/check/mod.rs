mod attrs;
mod pin;

use acf_syntax::{
    ast::{AstNode, Attribute, ClockGroup as AstClockGroup, NativeBlock as AstNativeBlock, Pin},
    parse,
};
use alchitry_boards::Board;
use alchitry_diagnostics::{Diagnostic, FileId, Origin, Severity};
use text_size::{TextRange, TextSize};

use self::attrs::RawAttribute;
use crate::model::{
    ClockGroupConstraint, ClockGroupKind, ConstraintFile, ConstraintFormat, ConstraintSet,
    NativeBlock, PortType, TopPorts,
};

const SYNTAX: &str = "C0001";
pub(super) const ATTRIBUTE: &str = "C0101";
pub(super) const DUPLICATE_ATTRIBUTE: &str = "C0102";
pub(super) const CONVERTER: &str = "C0201";
pub(super) const UNKNOWN_PIN: &str = "C0202";
pub(super) const MISSING_STANDARD: &str = "C0203";
pub(super) const STANDARD_DIRECTION: &str = "C0204";
pub(super) const BANK_VCCO: &str = "C0205";
pub(super) const PULL: &str = "C0206";
pub(super) const DRIVE: &str = "C0207";
pub(super) const SLEW: &str = "C0208";
pub(super) const DIFF_TERM: &str = "C0209";
pub(super) const TIMING_DIRECTION: &str = "C0210";
pub(super) const PORT_SELECTION: &str = "C0301";
pub(super) const DUPLICATE_PIN: &str = "C0302";
pub(super) const DUPLICATE_PORT: &str = "C0303";
pub(super) const UNKNOWN_PORT: &str = "C0304";
pub(super) const NATIVE_SUBSTITUTION: &str = "C0401";
const COVERAGE: &str = "C0501";
const PARTIAL_COVERAGE: &str = "C0502";
const NATIVE_UNSUPPORTED: &str = "C0998";
const NATIVE_UNCHECKED: &str = "C0999";

pub(super) struct Checker<'a> {
    pub(super) board: Option<Board>,
    pub(super) top: Option<&'a TopPorts>,
    pub(super) set: ConstraintSet,
    pub(super) diagnostics: Vec<Diagnostic>,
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
                format!(
                    "Top-level port '{}' is not constrained. Add a 'pin' entry for '{}' in an ACF constraint file or remove the unused port.",
                    port.name, port.name
                ),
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
                    "Top-level port '{}' is only partially constrained. Add 'pin' constraints for: {shown}{suffix}.",
                    port.name
                ),
                port.file,
                port.range,
            ));
        }
    }
    diagnostics
}

pub fn unsupported_format_diagnostic(
    file: FileId,
    range: TextRange,
    format: ConstraintFormat,
    board: Board,
) -> Diagnostic {
    let vendor = format.supported_vendor().unwrap_or("compatible");
    diagnostic(
        Severity::Error,
        NATIVE_UNSUPPORTED,
        format!(
            "{} constraint files are only supported on {vendor} boards, not {}. Remove this file or use an ACF constraint file instead.",
            format.name(),
            board.name()
        ),
        file,
        range,
    )
}

pub fn not_checked_diagnostic(
    file: FileId,
    range: TextRange,
    format: ConstraintFormat,
) -> Diagnostic {
    diagnostic(
        Severity::Info,
        NATIVE_UNCHECKED,
        format!(
            "{} constraints are not validated in the editor; they will be checked during synthesis and place-and-route.",
            format.name()
        ),
        file,
        range,
    )
}

impl Checker<'_> {
    pub(super) fn emit(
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
                acf_syntax::SyntaxKind::CLOCK_GROUP => {
                    if let Some(group) = AstClockGroup::cast(child) {
                        self.check_clock_group(file, &group);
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

    fn check_clock_group(&mut self, file: &ConstraintFile, group: &AstClockGroup) {
        let Some(kind_token) = group.kind_token() else {
            return;
        };
        let kind = match kind_token.text().to_ascii_lowercase().as_str() {
            "async" | "asynchronous" => ClockGroupKind::Asynchronous,
            "exclusive" | "logically_exclusive" => ClockGroupKind::LogicallyExclusive,
            "physically_exclusive" => ClockGroupKind::PhysicallyExclusive,
            other => {
                self.emit(
                    Severity::Error,
                    ATTRIBUTE,
                    format!(
                        "Unknown clock_group kind \"{other}\". Use 'async', 'exclusive', or 'physically_exclusive'."
                    ),
                    file.file,
                    kind_token.text_range(),
                );
                return;
            }
        };
        let mut groups = Vec::new();
        for item in group.items() {
            let names: Vec<String> = item
                .clocks()
                .into_iter()
                .map(|(name, _)| name)
                .filter(|name| !name.is_empty())
                .collect();
            if !names.is_empty() {
                groups.push(names);
            }
        }
        if groups.len() < 2 {
            self.emit(
                Severity::Error,
                ATTRIBUTE,
                "clock_group requires at least two clock entries to declare a relationship between them.",
                file.file,
                group.syntax().text_range(),
            );
            return;
        }
        self.set.clock_groups.push(ClockGroupConstraint {
            kind,
            groups,
            file: file.file,
            range: group.syntax().text_range(),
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

fn leaf_paths(name: &str, ty: &PortType, limit: u64) -> Option<Vec<String>> {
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

pub(super) fn quote_list(items: &[String]) -> String {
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
