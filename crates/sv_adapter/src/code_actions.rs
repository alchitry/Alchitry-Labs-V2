use std::path::Path;

use astli::{
    parse::SyntaxTree,
    syntax::{SyntaxElement, SyntaxKind, SyntaxNode},
};
use text_size::{TextRange, TextSize};

/// Extracted AST anchors for a single SystemVerilog module instantiation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvInstanceEditInfo {
    pub range: TextRange,
    pub module_name: String,
    pub instance_name: String,
    pub port_list_open: usize,
    pub port_list_close: usize,
    /// End byte offset of the last non-trivia token before `)` inside the port list.
    pub last_arg_end: Option<usize>,
    /// Whether the last non-trivia token before `)` inside the port list is a comma.
    pub has_trailing_comma: bool,
    pub connected_ports: Vec<String>,
    pub has_wildcard: bool,
    pub has_positional: bool,
    pub is_multiline: bool,
}

/// Extracted AST anchors for a SystemVerilog `case`/`casez`/`casex` statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvCaseEditInfo {
    pub range: TextRange,
    pub endcase_offset: usize,
    pub has_default: bool,
}

/// Kind of removable unused SystemVerilog declaration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvDeclRemovalKind {
    Signal,
    Parameter,
    Import,
    Genvar,
}

/// Exact edit target for removing an unused signal, parameter, or import.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvDeclRemovalInfo {
    pub name: String,
    pub name_range: TextRange,
    /// Exact byte span to remove (handles multi-declarator lists without deleting siblings).
    pub removal_range: TextRange,
    /// When `true`, `removal_range` covers the full statement/line; when `false`, it is a
    /// sub-item slice inside a comma-separated declarator list.
    pub whole_statement: bool,
    pub kind: SvDeclRemovalKind,
}

/// Enclosing module insertion site and local names for quick fixes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvModuleScopeInfo {
    pub module_name: String,
    pub range: TextRange,
    pub decl_insert_offset: usize,
    /// True when the insertion site shares a line with the following item or `endmodule`
    /// (e.g. a single-line module) and must be inserted inline rather than on a new line.
    pub inline_decl: bool,
    pub local_names: Vec<String>,
}

/// Collected AST edit metadata for a single SystemVerilog file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SvCodeActionFacts {
    pub instances: Vec<SvInstanceEditInfo>,
    pub cases: Vec<SvCaseEditInfo>,
    pub removals: Vec<SvDeclRemovalInfo>,
    pub modules: Vec<SvModuleScopeInfo>,
}

/// Extracts CST-accurate quick-fix anchors from a SystemVerilog source file.
pub fn extract_sv_code_action_facts(path: &Path, text: &str) -> SvCodeActionFacts {
    let tree = SyntaxTree::parse(path.to_owned(), text.to_owned());
    let root = tree.root();
    let mut facts = SvCodeActionFacts::default();

    for node in root.descendants() {
        match node.kind() {
            SyntaxKind::INSTANTIATION => {
                collect_instantiation_edits(&node, text, &mut facts.instances)
            }
            SyntaxKind::CASE_STMT => {
                if let Some(info) = extract_case_edit(&node) {
                    facts.cases.push(info);
                }
            }
            SyntaxKind::VAR_DECL => {
                let kind = if node
                    .children_with_tokens()
                    .any(|el| el.kind() == SyntaxKind::GENVAR_KW)
                {
                    SvDeclRemovalKind::Genvar
                } else {
                    SvDeclRemovalKind::Signal
                };
                collect_decl_removals(&node, kind, &mut facts.removals);
            }
            SyntaxKind::PARAM_DECL => {
                // Only offer removal for body localparams/params, not port header params unless standalone.
                if node.parent().map(|p| p.kind()) != Some(SyntaxKind::PARAM_PORT_LIST) {
                    collect_decl_removals(&node, SvDeclRemovalKind::Parameter, &mut facts.removals);
                }
            }
            SyntaxKind::IMPORT_DECL => {
                collect_import_removal(&node, &mut facts.removals);
            }
            SyntaxKind::MODULE_DECL => {
                if let Some(info) = extract_module_scope(&node, text) {
                    facts.modules.push(info);
                }
            }
            _ => {}
        }
    }

    facts
}

/// Finds the start byte offset of the enclosing statement or item around `diag_range`
/// suitable for placing an `(* astli_allow = "..." *)` attribute above it.
pub fn sv_attribute_anchor_offset(path: &Path, text: &str, diag_range: TextRange) -> usize {
    let tree = SyntaxTree::parse(path.to_owned(), text.to_owned());
    let root = tree.root();
    let target = TextSize::from(u32::from(diag_range.start()));
    let token = root.token_at_offset(target).max_by_key(|candidate| {
        (
            candidate.text_range().start() == target,
            !candidate.kind().is_trivia(),
        )
    });
    if let Some(tok) = token {
        for ancestor in tok.parent_ancestors() {
            if matches!(
                ancestor.kind(),
                SyntaxKind::PROCEDURAL_BLOCK
                    | SyntaxKind::CONTINUOUS_ASSIGN
                    | SyntaxKind::INSTANTIATION
                    | SyntaxKind::VAR_DECL
                    | SyntaxKind::PARAM_DECL
                    | SyntaxKind::PORT
                    | SyntaxKind::PORT_DECL
                    | SyntaxKind::CASE_STMT
                    | SyntaxKind::IF_STMT
                    | SyntaxKind::FUNCTION_DECL
                    | SyntaxKind::TASK_DECL
                    | SyntaxKind::IMPORT_DECL
                    | SyntaxKind::TYPEDEF
                    | SyntaxKind::MODULE_DECL
            ) {
                return usize::from(trimmed_node_range(&ancestor).start());
            }
        }
    }
    usize::from(diag_range.start())
}

/// Returns the source range covering `always @*` / `always @(*)` when `diag_range`
/// points at the `always` keyword of a combinational procedural block.
pub fn sv_always_comb_replacement_range(
    path: &Path,
    text: &str,
    diag_range: TextRange,
) -> Option<TextRange> {
    let tree = SyntaxTree::parse(path.to_owned(), text.to_owned());
    let root = tree.root();
    let target = TextSize::from(u32::from(diag_range.start()));
    let token = root.token_at_offset(target).max_by_key(|candidate| {
        (
            candidate.text_range().start() == target,
            !candidate.kind().is_trivia(),
        )
    })?;
    let block = token
        .parent_ancestors()
        .find(|n| n.kind() == SyntaxKind::PROCEDURAL_BLOCK)?;
    let always_tok = block.children_with_tokens().find_map(|el| match el {
        SyntaxElement::Token(tok) if tok.kind() == SyntaxKind::ALWAYS_KW => Some(tok),
        _ => None,
    })?;
    let timing_stmt = block
        .children()
        .find(|n| n.kind() == SyntaxKind::TIMING_STMT)?;
    // Reject blocks with a delay control (`always #5 @(*)`) or intervening attributes.
    if timing_stmt
        .children()
        .any(|n| matches!(n.kind(), SyntaxKind::DELAY_CONTROL | SyntaxKind::ATTRIBUTES))
    {
        return None;
    }
    let event_ctrl = timing_stmt
        .children()
        .find(|n| n.kind() == SyntaxKind::EVENT_CONTROL)?;
    let kinds: Vec<SyntaxKind> = event_ctrl
        .descendants_with_tokens()
        .filter_map(|el| match el {
            SyntaxElement::Token(tok) if !tok.kind().is_trivia() => Some(tok.kind()),
            _ => None,
        })
        .collect();
    if kinds != [SyntaxKind::AT, SyntaxKind::STAR]
        && kinds
            != [
                SyntaxKind::AT,
                SyntaxKind::L_PAREN,
                SyntaxKind::STAR,
                SyntaxKind::R_PAREN,
            ]
    {
        return None;
    }
    let ctrl_range = trimmed_node_range(&event_ctrl);
    let start = always_tok.text_range().start();
    let end = ctrl_range.end();
    (start < end).then(|| TextRange::new(start, end))
}

fn collect_instantiation_edits(
    inst_stmt: &SyntaxNode,
    text: &str,
    out: &mut Vec<SvInstanceEditInfo>,
) {
    let Some(module_name) = inst_stmt
        .children()
        .find(|n| n.kind() == SyntaxKind::TYPE_REF)
        .and_then(|tr| first_ident_descendant(&tr))
        .or_else(|| first_ident(inst_stmt))
    else {
        return;
    };
    let inst_range = trimmed_node_range(inst_stmt);
    for inst in inst_stmt
        .children()
        .filter(|n| n.kind() == SyntaxKind::INSTANCE)
    {
        let Some(instance_name) = first_ident(&inst) else {
            continue;
        };
        let Some(arg_list) = inst.children().find(|n| n.kind() == SyntaxKind::ARG_LIST) else {
            continue;
        };
        let mut open_offset = None;
        let mut close_offset = None;
        let mut last_non_trivia: Option<(SyntaxKind, usize)> = None;
        for el in arg_list.children_with_tokens() {
            match el {
                SyntaxElement::Token(tok) => {
                    if tok.kind().is_trivia() {
                        continue;
                    }
                    match tok.kind() {
                        SyntaxKind::L_PAREN if open_offset.is_none() => {
                            open_offset = Some(usize::from(tok.text_range().start()));
                        }
                        SyntaxKind::R_PAREN => {
                            close_offset = Some(usize::from(tok.text_range().start()));
                            break;
                        }
                        kind if open_offset.is_some() => {
                            last_non_trivia = Some((kind, usize::from(tok.text_range().end())));
                        }
                        _ => {}
                    }
                }
                SyntaxElement::Node(child) if open_offset.is_some() => {
                    if let Some((kind, end)) = last_non_trivia_token_end(&child) {
                        last_non_trivia = Some((kind, end));
                    }
                }
                _ => {}
            }
        }
        let (Some(port_list_open), Some(port_list_close)) = (open_offset, close_offset) else {
            continue;
        };
        let last_arg_end = last_non_trivia.map(|(_, end)| end);
        let has_trailing_comma = matches!(last_non_trivia, Some((SyntaxKind::COMMA, _)));
        let mut connected_ports = Vec::new();
        let mut has_wildcard = false;
        let mut has_positional = false;

        for arg in arg_list.children().filter(|n| n.kind() == SyntaxKind::ARG) {
            let mut sig_tokens = arg.descendants_with_tokens().filter_map(|el| match el {
                SyntaxElement::Token(tok) if !tok.kind().is_trivia() => Some(tok),
                _ => None,
            });
            match (sig_tokens.next(), sig_tokens.next()) {
                (None, _) => {
                    // Empty placeholder argument inside `()`.
                }
                (Some(first), Some(second)) if first.kind() == SyntaxKind::DOT => {
                    if second.kind() == SyntaxKind::STAR {
                        has_wildcard = true;
                    } else if matches!(second.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
                    {
                        connected_ports.push(second.text().trim().to_owned());
                    }
                }
                _ => {
                    has_positional = true;
                }
            }
        }

        let is_multiline = text
            .get(port_list_open..=port_list_close)
            .is_some_and(|slice| slice.contains('\n'));
        out.push(SvInstanceEditInfo {
            range: inst_range,
            module_name: module_name.clone(),
            instance_name,
            port_list_open,
            port_list_close,
            last_arg_end,
            has_trailing_comma,
            connected_ports,
            has_wildcard,
            has_positional,
            is_multiline,
        });
    }
}

fn extract_case_edit(case_stmt: &SyntaxNode) -> Option<SvCaseEditInfo> {
    let mut endcase_offset = None;
    for el in case_stmt.children_with_tokens() {
        if let SyntaxElement::Token(tok) = el
            && tok.kind() == SyntaxKind::ENDCASE_KW
        {
            endcase_offset = Some(usize::from(tok.text_range().start()));
        }
    }
    let endcase_offset = endcase_offset?;
    let has_default = case_stmt.children().any(|child| {
        child
            .children_with_tokens()
            .any(|el| el.kind() == SyntaxKind::DEFAULT_KW)
    });
    Some(SvCaseEditInfo {
        range: trimmed_node_range(case_stmt),
        endcase_offset,
        has_default,
    })
}

fn collect_decl_removals(
    decl_node: &SyntaxNode,
    kind: SvDeclRemovalKind,
    out: &mut Vec<SvDeclRemovalInfo>,
) {
    let declarators: Vec<SyntaxNode> = decl_node
        .children()
        .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
        .collect();
    if declarators.is_empty() {
        return;
    }

    if declarators.len() == 1 {
        if let Some((name, name_range)) = first_ident_with_range(&declarators[0]) {
            out.push(SvDeclRemovalInfo {
                name,
                name_range,
                removal_range: trimmed_node_range(decl_node),
                whole_statement: true,
                kind,
            });
        }
        return;
    }

    // Multiple declarators (e.g. `logic a, b, c;`): compute exact comma-trimmed span per declarator.
    let commas: Vec<TextRange> = decl_node
        .children_with_tokens()
        .filter_map(|el| match el {
            SyntaxElement::Token(tok) if tok.kind() == SyntaxKind::COMMA => Some(tok.text_range()),
            _ => None,
        })
        .collect();

    for (idx, decl) in declarators.iter().enumerate() {
        let Some((name, name_range)) = first_ident_with_range(decl) else {
            continue;
        };
        let decl_range = trimmed_node_range(decl);
        let removal_range = if idx > 0 && idx - 1 < commas.len() {
            // Remove from preceding `,` through end of this declarator.
            TextRange::new(commas[idx - 1].start(), decl_range.end())
        } else if idx < commas.len() {
            // First declarator: remove through following `,` (and trailing space up to next declarator).
            let end = declarators
                .get(idx + 1)
                .map(|next| trimmed_node_range(next).start())
                .unwrap_or_else(|| commas[idx].end());
            TextRange::new(decl_range.start(), end)
        } else {
            decl_range
        };
        out.push(SvDeclRemovalInfo {
            name,
            name_range,
            removal_range,
            whole_statement: false,
            kind,
        });
    }
}

fn collect_import_removal(import_decl: &SyntaxNode, out: &mut Vec<SvDeclRemovalInfo>) {
    let range = trimmed_node_range(import_decl);
    // Count commas in `import a::x, b::y;` — if single item, whole statement can be removed cleanly.
    let comma_count = import_decl
        .children_with_tokens()
        .filter(|el| el.kind() == SyntaxKind::COMMA)
        .count();
    if comma_count == 0 {
        let name = import_decl
            .descendants_with_tokens()
            .filter_map(|el| match el {
                SyntaxElement::Token(tok)
                    if matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) =>
                {
                    Some(tok.text().trim().to_owned())
                }
                _ => None,
            })
            .last()
            .unwrap_or_else(|| "import".to_owned());
        out.push(SvDeclRemovalInfo {
            name,
            name_range: range,
            removal_range: range,
            whole_statement: true,
            kind: SvDeclRemovalKind::Import,
        });
    }
}

fn extract_module_scope(module_node: &SyntaxNode, text: &str) -> Option<SvModuleScopeInfo> {
    let mut saw_kw = false;
    let mut module_name = None;
    let mut header_semi_end = None;
    let mut endmodule_start = None;
    for el in module_node.children_with_tokens() {
        let SyntaxElement::Token(tok) = el else {
            continue;
        };
        if tok.kind().is_trivia() {
            continue;
        }
        if tok.kind() == SyntaxKind::ENDMODULE_KW {
            endmodule_start = Some(usize::from(tok.text_range().start()));
            continue;
        }
        if !saw_kw {
            if matches!(
                tok.kind(),
                SyntaxKind::MODULE_KW | SyntaxKind::MACROMODULE_KW
            ) {
                saw_kw = true;
            }
            continue;
        }
        if module_name.is_none() {
            if matches!(tok.kind(), SyntaxKind::AUTOMATIC_KW | SyntaxKind::STATIC_KW) {
                continue;
            }
            if matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
                module_name = Some(tok.text().trim().to_owned());
            }
            continue;
        }
        if header_semi_end.is_none() && tok.kind() == SyntaxKind::SEMICOLON {
            header_semi_end = Some(usize::from(tok.text_range().end()));
        }
    }
    let module_name = module_name?;
    let mut insert_offset = header_semi_end?;
    let module_range = trimmed_node_range(module_node);
    let endmodule_start = endmodule_start.unwrap_or_else(|| usize::from(module_range.end()));

    // Advance past the last leading declaration (`IMPORT_DECL`/`PARAM_DECL`/`PORT_DECL`/`TYPEDEF`/`VAR_DECL`)
    // before the first procedural block, continuous assign, or instantiation.
    let mut next_item_start = endmodule_start;
    for child in module_node.children() {
        match child.kind() {
            SyntaxKind::IMPORT_DECL
            | SyntaxKind::PARAM_DECL
            | SyntaxKind::PORT_DECL
            | SyntaxKind::TYPEDEF
            | SyntaxKind::VAR_DECL => {
                insert_offset = usize::from(trimmed_node_range(&child).end());
            }
            SyntaxKind::PARAM_PORT_LIST | SyntaxKind::PORT_LIST => {}
            _ => {
                next_item_start = usize::from(trimmed_node_range(&child).start());
                break;
            }
        }
    }
    let limit = next_item_start.min(endmodule_start);
    // Snap insert_offset to the start of the next line ONLY if a newline exists before
    // the next item / `endmodule` (so single-line modules insert inline inside the module).
    let inline_decl =
        if let Some(rel_nl) = text.get(insert_offset..limit).and_then(|s| s.find('\n')) {
            insert_offset += rel_nl + 1;
            false
        } else {
            true
        };

    let mut local_names = Vec::new();
    for desc in module_node.descendants() {
        match desc.kind() {
            SyntaxKind::DECLARATOR | SyntaxKind::INSTANCE | SyntaxKind::ENUM_VARIANT => {
                if let Some(name) = first_ident(&desc) {
                    local_names.push(name);
                }
            }
            SyntaxKind::PORT => {
                if !desc.children().any(|c| c.kind() == SyntaxKind::DECLARATOR)
                    && let Some(name) = last_ident(&desc)
                {
                    local_names.push(name);
                }
            }
            _ => {}
        }
    }
    local_names.sort();
    local_names.dedup();

    Some(SvModuleScopeInfo {
        module_name,
        range: module_range,
        decl_insert_offset: insert_offset,
        inline_decl,
        local_names,
    })
}

fn last_non_trivia_token_end(node: &SyntaxNode) -> Option<(SyntaxKind, usize)> {
    let mut last = None;
    for el in node.descendants_with_tokens() {
        if let SyntaxElement::Token(tok) = el
            && !tok.kind().is_trivia()
        {
            last = Some((tok.kind(), usize::from(tok.text_range().end())));
        }
    }
    last
}

fn trimmed_node_range(node: &SyntaxNode) -> TextRange {
    let mut start = None;
    let mut end = None;
    for el in node.descendants_with_tokens() {
        if let SyntaxElement::Token(tok) = el
            && !tok.kind().is_trivia()
        {
            if start.is_none() {
                start = Some(tok.text_range().start());
            }
            end = Some(tok.text_range().end());
        }
    }
    match (start, end) {
        (Some(s), Some(e)) if s <= e => TextRange::new(s, e),
        _ => node.text_range(),
    }
}

fn first_ident(node: &SyntaxNode) -> Option<String> {
    node.children_with_tokens().find_map(|el| {
        let SyntaxElement::Token(tok) = el else {
            return None;
        };
        matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
            .then(|| tok.text().trim().to_owned())
    })
}

fn first_ident_descendant(node: &SyntaxNode) -> Option<String> {
    node.descendants_with_tokens().find_map(|el| {
        let SyntaxElement::Token(tok) = el else {
            return None;
        };
        matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
            .then(|| tok.text().trim().to_owned())
    })
}

fn last_ident(node: &SyntaxNode) -> Option<String> {
    let mut found = None;
    for el in node.children_with_tokens() {
        if let SyntaxElement::Token(tok) = el
            && matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
        {
            found = Some(tok.text().trim().to_owned());
        }
    }
    found
}

fn first_ident_with_range(node: &SyntaxNode) -> Option<(String, TextRange)> {
    node.children_with_tokens().find_map(|el| {
        let SyntaxElement::Token(tok) = el else {
            return None;
        };
        matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
            .then(|| (tok.text().trim().to_owned(), tok.text_range()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range_at(text: &str, needle: &str) -> TextRange {
        let start = text.find(needle).expect(needle);
        TextRange::new(
            TextSize::from(start as u32),
            TextSize::from((start + "always".len()) as u32),
        )
    }

    #[test]
    fn always_comb_replacement_requires_direct_header_event_control() {
        let valid_paren =
            "module m(input logic a, output logic y);\n    always @(*) y = a;\nendmodule\n";
        let r = sv_always_comb_replacement_range(
            Path::new("m.sv"),
            valid_paren,
            range_at(valid_paren, "always @(*)"),
        )
        .expect("direct always @(*) should produce replacement range");
        assert_eq!(
            &valid_paren[usize::from(r.start())..usize::from(r.end())],
            "always @(*)"
        );

        let valid_star =
            "module m(input logic a, output logic y);\n    always @* y = a;\nendmodule\n";
        let r = sv_always_comb_replacement_range(
            Path::new("m.sv"),
            valid_star,
            range_at(valid_star, "always @*"),
        )
        .expect("direct always @* should produce replacement range");
        assert_eq!(
            &valid_star[usize::from(r.start())..usize::from(r.end())],
            "always @*"
        );

        // Nested `@(*)` inside `begin ... end` MUST be rejected so `begin` is never deleted.
        let nested_begin = "module m(input logic a, output logic y);\n    always begin @(*) y = a; end\nendmodule\n";
        assert_eq!(
            sv_always_comb_replacement_range(
                Path::new("m.sv"),
                nested_begin,
                range_at(nested_begin, "always begin"),
            ),
            None
        );

        // Delay control before `@(*)` MUST be rejected so `#5` is never deleted.
        let delayed =
            "module m(input logic a, output logic y);\n    always #5 @(*) y = a;\nendmodule\n";
        assert_eq!(
            sv_always_comb_replacement_range(
                Path::new("m.sv"),
                delayed,
                range_at(delayed, "always #5"),
            ),
            None
        );
    }
}
