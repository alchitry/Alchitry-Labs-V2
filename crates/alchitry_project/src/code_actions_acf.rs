use std::collections::HashSet;

use acf_syntax::{
    SyntaxKind, SyntaxNode,
    ast::{self, AstNode as _},
};
use alchitry_boards::{Board, BoardSide, ConverterVersion, FpgaFamily, PinConverter};
use alchitry_diagnostics::{Diagnostic, FileId};
use lucid_analysis::top_interface;
use text_size::{TextRange, TextSize};

use crate::{CodeActionKind, Workspace, WorkspaceCodeAction};

impl Workspace {
    pub(crate) fn acf_code_actions(
        &mut self,
        file: FileId,
        text: &str,
        query_range: TextRange,
        diagnostics: &[Diagnostic],
    ) -> Vec<WorkspaceCodeAction> {
        let parsed = acf_syntax::parse(text);
        let root = parsed.tree();
        let top_ports: Vec<String> = self
            .project
            .top(&self.db)
            .as_ref()
            .and_then(|_| top_interface(&self.db, self.project))
            .map(|iface| {
                iface
                    .interface
                    .ports
                    .iter()
                    .map(|p| p.name.clone())
                    .collect()
            })
            .unwrap_or_default();

        let mut actions = Vec::new();
        for diag in diagnostics {
            if !ranges_intersect(diag.range, query_range) {
                continue;
            }
            match diag.code {
                "C0203" => {
                    // Missing STANDARD attribute on a pin constraint.
                    if let Some(pin) = find_pin_for_range(&root, diag.range) {
                        let standard = suggest_default_standard(self.board, &pin);
                        if let Some((edit_range, replacement)) =
                            insert_pin_attribute_edit(text, &pin, &format!("STANDARD({standard})"))
                        {
                            actions.push(WorkspaceCodeAction {
                                title: format!("Add 'STANDARD({standard})'"),
                                kind: CodeActionKind::QuickFix,
                                edits: vec![(file, edit_range, replacement)],
                                is_preferred: true,
                                diagnostic_code: Some(diag.code.to_owned()),
                            });
                        }
                    }
                }
                "C0206" => {
                    // Alchitry Cu only supports PULL(UP).
                    if let Some(attr) = find_attr_for_range(&root, diag.range) {
                        actions.push(WorkspaceCodeAction {
                            title: "Change to 'PULL(UP)'".to_owned(),
                            kind: CodeActionKind::QuickFix,
                            edits: vec![(file, attr.syntax().text_range(), "PULL(UP)".to_owned())],
                            is_preferred: true,
                            diagnostic_code: Some(diag.code.to_owned()),
                        });
                        if is_pin_attribute(&attr)
                            && let Some(remove_range) =
                                remove_attr_range(text, attr.syntax().text_range())
                        {
                            actions.push(WorkspaceCodeAction {
                                title: "Remove 'PULL(...)' attribute".to_owned(),
                                kind: CodeActionKind::QuickFix,
                                edits: vec![(file, remove_range, String::new())],
                                is_preferred: false,
                                diagnostic_code: Some(diag.code.to_owned()),
                            });
                        }
                    }
                }
                "C0210" => {
                    // INPUT_DELAY on output port or OUTPUT_DELAY on input port.
                    if let Some(attr) = find_attr_for_range(&root, diag.range)
                        && let Some(name_tok) = attr.name()
                    {
                        let swapped = match name_tok.text() {
                            "INPUT_DELAY" => Some("OUTPUT_DELAY"),
                            "OUTPUT_DELAY" => Some("INPUT_DELAY"),
                            _ => None,
                        };
                        if let Some(new_name) = swapped {
                            actions.push(WorkspaceCodeAction {
                                title: format!("Change '{}' to '{new_name}'", name_tok.text()),
                                kind: CodeActionKind::QuickFix,
                                edits: vec![(file, name_tok.text_range(), new_name.to_owned())],
                                is_preferred: true,
                                diagnostic_code: Some(diag.code.to_owned()),
                            });
                        }
                    }
                }
                "C0101" => {
                    // Invalid attribute value or unknown attribute.
                    if let Some(attr) = find_attr_for_range(&root, diag.range)
                        && let Some(name_tok) = attr.name()
                    {
                        let attr_name = name_tok.text();
                        let value_range = attr
                            .syntax()
                            .children()
                            .find(|n| n.kind() == SyntaxKind::ATTRIBUTE_VALUE)
                            .map(|n| n.text_range());
                        if let Some(vrange) = value_range {
                            let valid_choices: Vec<&str> = match attr_name {
                                "PULL" => {
                                    if self.board.is_some_and(|b| b.family() == FpgaFamily::Ice40) {
                                        vec!["UP"]
                                    } else {
                                        vec!["UP", "DOWN", "KEEP"]
                                    }
                                }
                                "SLEW" => vec!["FAST", "SLOW"],
                                "DIFF_TERM" => vec!["TRUE", "FALSE"],
                                "SIDE" => valid_board_sides(self.board),
                                "UNTIMED" => vec!["TRUE", "FALSE"],
                                _ => Vec::new(),
                            };
                            let current = text
                                .get(usize::from(vrange.start())..usize::from(vrange.end()))
                                .unwrap_or_default()
                                .trim();
                            let ci_match = valid_choices.iter().copied().find(|choice| {
                                choice.eq_ignore_ascii_case(current) && *choice != current
                            });
                            let mut offered_preferred = false;
                            for choice in valid_choices {
                                if choice == current {
                                    continue;
                                }
                                let is_preferred = if let Some(exact_ci) = ci_match {
                                    choice == exact_ci
                                } else if !offered_preferred {
                                    offered_preferred = true;
                                    true
                                } else {
                                    false
                                };
                                actions.push(WorkspaceCodeAction {
                                    title: format!("Change to '{attr_name}({choice})'"),
                                    kind: CodeActionKind::QuickFix,
                                    edits: vec![(file, vrange, choice.to_owned())],
                                    is_preferred,
                                    diagnostic_code: Some(diag.code.to_owned()),
                                });
                            }
                        }
                        if diag.message.starts_with("Unknown ACF attribute")
                            && is_pin_attribute(&attr)
                            && let Some(remove_range) =
                                remove_attr_range(text, attr.syntax().text_range())
                        {
                            actions.push(WorkspaceCodeAction {
                                title: format!("Remove unknown attribute '{attr_name}'"),
                                kind: CodeActionKind::QuickFix,
                                edits: vec![(file, remove_range, String::new())],
                                is_preferred: false,
                                diagnostic_code: Some(diag.code.to_owned()),
                            });
                        }
                    }
                }
                "C0102" | "C0207" | "C0208" | "C0209" => {
                    // Duplicate attribute, unsupported DRIVE/SLEW/DIFF_TERM.
                    if let Some(attr) = find_attr_for_range(&root, diag.range)
                        && let Some(name_tok) = attr.name()
                    {
                        let attr_name = name_tok.text();
                        let mut offered_value_fix = false;
                        if diag.code == "C0208"
                            && let Some((_, rest)) =
                                diag.message.split_once("Supported slew rates: ")
                            && let Some(value_node) = attr
                                .syntax()
                                .children()
                                .find(|n| n.kind() == SyntaxKind::ATTRIBUTE_VALUE)
                        {
                            let current = value_node.text().to_string();
                            let current = current.trim();
                            for choice in parse_quoted_list(rest) {
                                if choice != current {
                                    let is_preferred = !offered_value_fix;
                                    offered_value_fix = true;
                                    actions.push(WorkspaceCodeAction {
                                        title: format!("Change to 'SLEW({choice})'"),
                                        kind: CodeActionKind::QuickFix,
                                        edits: vec![(file, value_node.text_range(), choice)],
                                        is_preferred,
                                        diagnostic_code: Some(diag.code.to_owned()),
                                    });
                                }
                            }
                        }
                        if is_pin_attribute(&attr)
                            && let Some(remove_range) =
                                remove_attr_range(text, attr.syntax().text_range())
                        {
                            let title = if diag.code == "C0102" {
                                format!("Remove duplicate '{attr_name}' attribute")
                            } else {
                                format!("Remove unsupported '{attr_name}' attribute")
                            };
                            actions.push(WorkspaceCodeAction {
                                title,
                                kind: CodeActionKind::QuickFix,
                                edits: vec![(file, remove_range, String::new())],
                                is_preferred: !offered_value_fix,
                                diagnostic_code: Some(diag.code.to_owned()),
                            });
                        }
                    }
                }
                "C0302" | "C0303" => {
                    // Duplicate pin or duplicate port constraint.
                    if let Some(pin) = find_pin_for_range(&root, diag.range) {
                        actions.push(WorkspaceCodeAction {
                            title: "Remove duplicate pin constraint".to_owned(),
                            kind: CodeActionKind::QuickFix,
                            edits: vec![(
                                file,
                                crate::code_actions::removal_range(text, pin.syntax().text_range()),
                                String::new(),
                            )],
                            is_preferred: false,
                            diagnostic_code: Some(diag.code.to_owned()),
                        });
                    }
                }
                "C0304" => {
                    // Unknown top-level port name.
                    if let Some(pin) = find_pin_for_range(&root, diag.range) {
                        if let Some(port) = pin.port()
                            && let Some(first_tok) = port
                                .syntax()
                                .children_with_tokens()
                                .filter_map(|e| e.into_token())
                                .find(|t| {
                                    matches!(
                                        t.kind(),
                                        SyntaxKind::BASIC_NAME
                                            | SyntaxKind::FREQ_UNIT
                                            | SyntaxKind::UNTIMED_KW
                                    )
                                })
                        {
                            let bad_name = first_tok.text();
                            for (idx, suggestion) in
                                crate::code_actions::best_name_suggestions(bad_name, &top_ports, 2)
                                    .into_iter()
                                    .enumerate()
                            {
                                actions.push(WorkspaceCodeAction {
                                    title: format!("Replace port '{bad_name}' with '{suggestion}'"),
                                    kind: CodeActionKind::QuickFix,
                                    edits: vec![(file, first_tok.text_range(), suggestion)],
                                    is_preferred: idx == 0,
                                    diagnostic_code: Some(diag.code.to_owned()),
                                });
                            }
                        }
                        actions.push(WorkspaceCodeAction {
                            title: "Remove unused pin constraint".to_owned(),
                            kind: CodeActionKind::QuickFix,
                            edits: vec![(
                                file,
                                crate::code_actions::removal_range(text, pin.syntax().text_range()),
                                String::new(),
                            )],
                            is_preferred: false,
                            diagnostic_code: Some(diag.code.to_owned()),
                        });
                    }
                }
                _ => {}
            }
        }

        let mut seen = HashSet::new();
        actions.retain(|action| seen.insert((action.title.clone(), action.edits.clone())));
        actions.sort_by_key(|action| u8::from(!action.is_preferred));
        actions
    }
}

fn is_pin_attribute(attr: &ast::Attribute) -> bool {
    attr.syntax()
        .parent()
        .is_some_and(|parent| parent.kind() == SyntaxKind::PIN)
}

fn find_pin_for_range(root: &ast::SourceFile, range: TextRange) -> Option<ast::Pin> {
    root.syntax()
        .descendants()
        .filter_map(ast::Pin::cast)
        .filter(|pin| ranges_intersect(pin.syntax().text_range(), range))
        .min_by_key(|pin| pin.syntax().text_range().len())
}

fn find_attr_for_range(root: &ast::SourceFile, range: TextRange) -> Option<ast::Attribute> {
    root.syntax()
        .descendants()
        .filter_map(ast::Attribute::cast)
        .filter(|attr| ranges_intersect(attr.syntax().text_range(), range))
        .min_by_key(|attr| attr.syntax().text_range().len())
}

fn valid_board_sides(board: Option<Board>) -> Vec<&'static str> {
    let Some(board) = board else {
        return vec!["TOP", "BOTTOM"];
    };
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
    if sides.is_empty() {
        vec!["TOP", "BOTTOM"]
    } else {
        sides
    }
}

fn parse_quoted_list(rest: &str) -> Vec<String> {
    rest.trim_end_matches('.')
        .split(',')
        .map(|item| item.trim().trim_matches('"').to_owned())
        .filter(|item| !item.is_empty())
        .collect()
}

fn resolve_converter_for_pin(board: Board, pin: &ast::Pin) -> Option<&'static PinConverter> {
    let mut pinout: Option<ConverterVersion> = None;
    let mut side: Option<BoardSide> = None;
    let mut inspect_attrs = |node: &SyntaxNode| {
        for attr in node.children().filter_map(ast::Attribute::cast) {
            let Some(name) = attr.name() else {
                continue;
            };
            let value = attr
                .syntax()
                .children()
                .find(|n| n.kind() == SyntaxKind::ATTRIBUTE_VALUE)
                .map(|n| n.text().to_string())
                .unwrap_or_default();
            let value = value.trim();
            if name.text() == "PINOUT" && pinout.is_none() {
                pinout = match value {
                    "V1" => Some(ConverterVersion::V1),
                    "V2" => Some(ConverterVersion::V2),
                    "PT_ALPHA" => Some(ConverterVersion::PtAlpha),
                    _ => None,
                };
            } else if name.text() == "SIDE" && side.is_none() {
                side = match value {
                    "TOP" => Some(BoardSide::Top),
                    "BOTTOM" => Some(BoardSide::Bottom),
                    _ => None,
                };
            }
        }
    };
    inspect_attrs(pin.syntax());
    for ancestor in pin.syntax().ancestors().skip(1) {
        if ancestor.kind() == SyntaxKind::ATTRIBUTE_BLOCK {
            inspect_attrs(&ancestor);
        }
    }
    let version = pinout.unwrap_or(board.converters().first()?.version);
    let side = side.unwrap_or(BoardSide::Top);
    board
        .converters()
        .iter()
        .copied()
        .find(|converter| converter.version == version && converter.side == side)
        .or_else(|| board.converters().first().copied())
}

fn suggest_default_standard(board: Option<Board>, pin: &ast::Pin) -> &'static str {
    let Some(board) = board else {
        return "LVCMOS33";
    };
    let Some(converter) = resolve_converter_for_pin(board, pin) else {
        return "LVCMOS33";
    };
    if let Some(pin_name) = pin.pin()
        && let Some(resolved) = converter.pin(&pin_name)
        && let Some(voltages) = converter.bank_voltages(resolved.bank)
    {
        if let Some(lvcmos) = converter
            .standards
            .iter()
            .find(|std| std.name.starts_with("LVCMOS") && voltages.contains(&std.vcco))
        {
            return lvcmos.name;
        }
        if let Some(first) = converter
            .standards
            .iter()
            .find(|std| voltages.contains(&std.vcco))
        {
            return first.name;
        }
    }
    converter
        .standards
        .iter()
        .find(|std| std.name == "LVCMOS33")
        .or_else(|| converter.standards.first())
        .map_or("LVCMOS33", |std| std.name)
}

fn insert_pin_attribute_edit(
    text: &str,
    pin: &ast::Pin,
    attribute: &str,
) -> Option<(TextRange, String)> {
    // Insert right after the last non-trivia, non-terminator token of the pin constraint so
    // trailing comments, semicolons, and newlines stay intact after the new attribute.
    if let Some(last_tok) = pin
        .syntax()
        .descendants_with_tokens()
        .filter_map(|elem| elem.into_token())
        .filter(|tok| {
            !tok.kind().is_trivia()
                && !matches!(tok.kind(), SyntaxKind::NEWLINE | SyntaxKind::SEMICOLON)
        })
        .last()
    {
        return Some((
            TextRange::empty(last_tok.text_range().end()),
            format!(" {attribute}"),
        ));
    }
    let range = pin.syntax().text_range();
    let start = usize::from(range.start()).min(text.len());
    let mut end = usize::from(range.end()).min(text.len());
    // Step back past trailing newline, semicolon, and whitespace.
    let bytes = text.as_bytes();
    while end > start && matches!(bytes[end - 1], b'\n' | b'\r' | b';' | b' ' | b'\t') {
        end -= 1;
    }
    Some((
        TextRange::empty(TextSize::from(u32::try_from(end).ok()?)),
        format!(" {attribute}"),
    ))
}

fn remove_attr_range(text: &str, attr_range: TextRange) -> Option<TextRange> {
    let bytes = text.as_bytes();
    let mut start = usize::from(attr_range.start()).min(bytes.len());
    let mut end = usize::from(attr_range.end()).min(bytes.len());
    // Consume one preceding space if present (e.g., `pin a P1 PULL(DOWN)` -> `pin a P1`).
    if start > 0 && bytes[start - 1] == b' ' {
        start -= 1;
    } else if end < bytes.len() && bytes[end] == b' ' {
        end += 1;
    }
    Some(TextRange::new(
        TextSize::from(u32::try_from(start).ok()?),
        TextSize::from(u32::try_from(end).ok()?),
    ))
}

fn ranges_intersect(a: TextRange, b: TextRange) -> bool {
    if b.is_empty() {
        a.contains_inclusive(b.start())
    } else if a.is_empty() {
        b.contains_inclusive(a.start())
    } else {
        a.start() <= b.end() && b.start() <= a.end()
    }
}
