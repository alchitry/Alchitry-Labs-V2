use std::collections::HashSet;

use astli::syntax::{SyntaxKind, SyntaxNode, SyntaxToken, Token, tokenize};
use text_size::TextRange;

/// Strips surrounding whitespace and any leading SystemVerilog escaped-identifier `\`.
pub(crate) fn clean_text(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed.strip_prefix('\\').unwrap_or(trimmed).to_owned()
}

/// Extracts a normalized identifier string from a syntax token.
pub(crate) fn clean_ident(token: &SyntaxToken) -> String {
    clean_text(token.text())
}

/// Returns the first direct identifier token child of `node`.
pub(crate) fn first_ident(node: &SyntaxNode) -> Option<String> {
    node.children_with_tokens()
        .filter_map(|el| el.into_token())
        .find(|tok| matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT))
        .map(|tok| clean_ident(&tok))
        .filter(|name| !name.is_empty())
}

/// Returns the first identifier token anywhere in `node`'s subtree.
pub(crate) fn first_ident_descendant(node: &SyntaxNode) -> Option<String> {
    node.descendants_with_tokens()
        .filter_map(|el| el.into_token())
        .find(|tok| matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT))
        .map(|tok| clean_ident(&tok))
        .filter(|name| !name.is_empty())
}

/// Returns the first direct identifier token child of `node` together with its text range.
pub(crate) fn first_ident_with_range(node: &SyntaxNode) -> Option<(String, TextRange)> {
    node.children_with_tokens()
        .filter_map(|el| el.into_token())
        .find(|tok| matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT))
        .and_then(|tok| {
            let name = clean_ident(&tok);
            (!name.is_empty()).then_some((name, tok.text_range()))
        })
}

/// Returns the last direct identifier token child of `node`.
pub(crate) fn last_direct_ident_token(node: &SyntaxNode) -> Option<SyntaxToken> {
    node.children_with_tokens()
        .filter_map(|el| el.into_token())
        .filter(|tok| matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT))
        .last()
}

/// Returns the last direct identifier token child of `node` as a normalized string.
pub(crate) fn last_ident(node: &SyntaxNode) -> Option<String> {
    last_direct_ident_token(node)
        .map(|tok| clean_ident(&tok))
        .filter(|name| !name.is_empty())
}

/// Extracts the label after `begin : <label>` on a SystemVerilog block node, if any.
pub(crate) fn block_label(block: &SyntaxNode) -> Option<String> {
    let mut saw_begin = false;
    let mut saw_colon = false;
    for el in block.children_with_tokens() {
        let Some(tok) = el.into_token() else {
            continue;
        };
        if tok.kind().is_trivia() {
            continue;
        }
        if !saw_begin {
            if tok.kind() == SyntaxKind::BEGIN_KW {
                saw_begin = true;
            }
            continue;
        }
        if !saw_colon {
            if tok.kind() == SyntaxKind::COLON {
                saw_colon = true;
                continue;
            }
            return None;
        }
        if matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
            let name = clean_ident(&tok);
            return (!name.is_empty()).then_some(name);
        }
        return None;
    }
    None
}

/// Returns `true` if `text` contains an unqualified SystemVerilog identifier belonging to `names`,
/// ignoring comments, string literals, `pkg::name` scope-qualified identifiers, and `.name`
/// member selectors.
pub(crate) fn contains_any_unqualified_identifier(text: &str, names: &HashSet<String>) -> bool {
    if names.is_empty() || text.is_empty() {
        return false;
    }
    let mut prev_sig: Option<SyntaxKind> = None;
    for tok in tokenize(text) {
        if tok.kind.is_trivia() || tok.kind == SyntaxKind::EOF {
            continue;
        }
        if matches!(tok.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
            && !matches!(prev_sig, Some(SyntaxKind::COLON_COLON | SyntaxKind::DOT))
        {
            let cleaned = clean_text(tok.text(text));
            if names.contains(&cleaned) {
                return true;
            }
        }
        prev_sig = Some(tok.kind);
    }
    false
}

/// Returns `true` if `text` contains an unqualified occurrence of `identifier`
/// (ignoring comments, string literals, `pkg::ident`, and `.ident`).
#[cfg(test)]
pub(crate) fn contains_unqualified_identifier(text: &str, identifier: &str) -> bool {
    if identifier.is_empty() || text.is_empty() {
        return false;
    }
    let mut prev_sig: Option<SyntaxKind> = None;
    for tok in tokenize(text) {
        if tok.kind.is_trivia() || tok.kind == SyntaxKind::EOF {
            continue;
        }
        if matches!(tok.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
            && !matches!(prev_sig, Some(SyntaxKind::COLON_COLON | SyntaxKind::DOT))
            && clean_text(tok.text(text)) == identifier
        {
            return true;
        }
        prev_sig = Some(tok.kind);
    }
    false
}

/// Given a raw token stream and `open_paren_idx` pointing at `(`, returns the index of the
/// closing `*` in `*)` when `open_paren_idx` opens a SystemVerilog attribute instance `(* ... *)`.
///
/// Rejects wildcard sensitivity lists `(*)` and stops at statement/design-unit terminators so an
/// unclosed `(*` during editing does not consume the rest of the file.
pub(crate) fn find_attribute_close(tokens: &[Token], open_paren_idx: usize) -> Option<usize> {
    let open_paren = tokens.get(open_paren_idx)?;
    let open_star = tokens.get(open_paren_idx + 1)?;
    if open_paren.kind != SyntaxKind::L_PAREN
        || open_star.kind != SyntaxKind::STAR
        || open_paren.end != open_star.start
    {
        return None;
    }
    // Reject `(*)` immediately (wildcards like `@(*)` or bare `(*)`).
    if let Some(next) = tokens.get(open_paren_idx + 2)
        && next.kind == SyntaxKind::R_PAREN
        && open_star.end == next.start
    {
        return None;
    }
    let mut j = open_paren_idx + 2;
    while j + 1 < tokens.len() {
        let cur = tokens[j];
        let next = tokens[j + 1];
        if cur.kind == SyntaxKind::STAR && next.kind == SyntaxKind::R_PAREN && cur.end == next.start
        {
            return Some(j);
        }
        if is_attribute_stop_token(cur.kind) {
            return None;
        }
        j += 1;
    }
    None
}

/// Statement/unit terminators that bound an unclosed `(* ...` attribute instance.
pub(crate) const fn is_attribute_stop_token(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::SEMICOLON
            | SyntaxKind::ENDMODULE_KW
            | SyntaxKind::ENDINTERFACE_KW
            | SyntaxKind::ENDPACKAGE_KW
            | SyntaxKind::ENDCLASS_KW
            | SyntaxKind::EOF
    )
}

/// Block or design-unit delimiter kind tracked by [`SvTokenScanner`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SvScopeKind {
    Brace,
    Paren,
    Begin,
    Module,
    Interface,
    Package,
    Class,
    Program,
    Clocking,
    Property,
    Sequence,
    Specify,
    Covergroup,
    Function,
    Task,
    Generate,
    Case,
    Fork,
    Ifdef,
}

/// Scope transition emitted by [`SvTokenScanner::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SvScopeEvent {
    Open(SvScopeKind),
    Close(SvScopeKind),
}

/// Shared token-level SystemVerilog block and design-unit scanner used by both editor folding and
/// completion context classification so prototype/modifier disambiguation never drifts.
#[derive(Default)]
pub(crate) struct SvTokenScanner {
    in_prototype: bool,
    prototype_paren_depth: usize,
    prototype_brace_depth: usize,
    paren_depth: usize,
}

impl SvTokenScanner {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn paren_depth(&self) -> usize {
        self.paren_depth
    }

    /// Advances the scanner by one non-trivia token and returns any block/unit open or close event.
    pub(crate) fn step(
        &mut self,
        prev_kind: Option<SyntaxKind>,
        tok_kind: SyntaxKind,
        tok_text: &str,
        next_kind: Option<SyntaxKind>,
        next2_kind: Option<SyntaxKind>,
    ) -> Option<SvScopeEvent> {
        if self.in_prototype {
            match tok_kind {
                SyntaxKind::L_PAREN => {
                    self.paren_depth += 1;
                    self.prototype_paren_depth += 1;
                    return Some(SvScopeEvent::Open(SvScopeKind::Paren));
                }
                SyntaxKind::R_PAREN => {
                    self.paren_depth = self.paren_depth.saturating_sub(1);
                    self.prototype_paren_depth = self.prototype_paren_depth.saturating_sub(1);
                    return Some(SvScopeEvent::Close(SvScopeKind::Paren));
                }
                SyntaxKind::L_BRACE | SyntaxKind::APOSTROPHE_L_BRACE => {
                    self.prototype_brace_depth += 1;
                    return Some(SvScopeEvent::Open(SvScopeKind::Brace));
                }
                SyntaxKind::R_BRACE => {
                    self.prototype_brace_depth = self.prototype_brace_depth.saturating_sub(1);
                    return Some(SvScopeEvent::Close(SvScopeKind::Brace));
                }
                SyntaxKind::SEMICOLON
                    if self.prototype_paren_depth == 0 && self.prototype_brace_depth == 0 =>
                {
                    self.in_prototype = false;
                    return None;
                }
                SyntaxKind::ENDMODULE_KW => {
                    self.in_prototype = false;
                    return Some(SvScopeEvent::Close(SvScopeKind::Module));
                }
                SyntaxKind::ENDINTERFACE_KW => {
                    self.in_prototype = false;
                    return Some(SvScopeEvent::Close(SvScopeKind::Interface));
                }
                SyntaxKind::ENDPACKAGE_KW => {
                    self.in_prototype = false;
                    return Some(SvScopeEvent::Close(SvScopeKind::Package));
                }
                SyntaxKind::ENDCLASS_KW => {
                    self.in_prototype = false;
                    return Some(SvScopeEvent::Close(SvScopeKind::Class));
                }
                SyntaxKind::ENDPROGRAM_KW => {
                    self.in_prototype = false;
                    return Some(SvScopeEvent::Close(SvScopeKind::Program));
                }
                _ => return None,
            }
        }

        match tok_kind {
            SyntaxKind::EXTERN_KW | SyntaxKind::PURE_KW | SyntaxKind::TYPEDEF_KW => {
                self.in_prototype = true;
                self.prototype_paren_depth = 0;
                self.prototype_brace_depth = 0;
                None
            }
            SyntaxKind::IMPORT_KW | SyntaxKind::EXPORT_KW
                if next_kind == Some(SyntaxKind::STRING_LITERAL) =>
            {
                // DPI-C / DPI import/export function or task prototype.
                self.in_prototype = true;
                self.prototype_paren_depth = 0;
                self.prototype_brace_depth = 0;
                None
            }
            SyntaxKind::L_BRACE | SyntaxKind::APOSTROPHE_L_BRACE => {
                Some(SvScopeEvent::Open(SvScopeKind::Brace))
            }
            SyntaxKind::R_BRACE => Some(SvScopeEvent::Close(SvScopeKind::Brace)),
            SyntaxKind::L_PAREN => {
                self.paren_depth += 1;
                Some(SvScopeEvent::Open(SvScopeKind::Paren))
            }
            SyntaxKind::R_PAREN => {
                self.paren_depth = self.paren_depth.saturating_sub(1);
                Some(SvScopeEvent::Close(SvScopeKind::Paren))
            }
            SyntaxKind::BEGIN_KW => Some(SvScopeEvent::Open(SvScopeKind::Begin)),
            SyntaxKind::END_KW => Some(SvScopeEvent::Close(SvScopeKind::Begin)),
            SyntaxKind::MODULE_KW | SyntaxKind::MACROMODULE_KW => {
                Some(SvScopeEvent::Open(SvScopeKind::Module))
            }
            SyntaxKind::ENDMODULE_KW => Some(SvScopeEvent::Close(SvScopeKind::Module)),
            SyntaxKind::INTERFACE_KW => {
                // Skip `interface class` (closed by `endclass`), `virtual interface` variables,
                // and generic interface ports (`interface bus`, `interface.mp bus`).
                if self.paren_depth == 0
                    && next_kind != Some(SyntaxKind::CLASS_KW)
                    && next_kind != Some(SyntaxKind::DOT)
                    && prev_kind != Some(SyntaxKind::VIRTUAL_KW)
                {
                    Some(SvScopeEvent::Open(SvScopeKind::Interface))
                } else {
                    None
                }
            }
            SyntaxKind::ENDINTERFACE_KW => Some(SvScopeEvent::Close(SvScopeKind::Interface)),
            SyntaxKind::PACKAGE_KW => Some(SvScopeEvent::Open(SvScopeKind::Package)),
            SyntaxKind::ENDPACKAGE_KW => Some(SvScopeEvent::Close(SvScopeKind::Package)),
            SyntaxKind::CLASS_KW => Some(SvScopeEvent::Open(SvScopeKind::Class)),
            SyntaxKind::ENDCLASS_KW => Some(SvScopeEvent::Close(SvScopeKind::Class)),
            SyntaxKind::PROGRAM_KW => Some(SvScopeEvent::Open(SvScopeKind::Program)),
            SyntaxKind::ENDPROGRAM_KW => Some(SvScopeEvent::Close(SvScopeKind::Program)),
            SyntaxKind::CLOCKING_KW => {
                // Skip `default clocking cb;`, `default clocking \cb ;`, and `default clocking;`.
                let is_default_ref = prev_kind == Some(SyntaxKind::DEFAULT_KW)
                    && (next_kind == Some(SyntaxKind::SEMICOLON)
                        || (matches!(
                            next_kind,
                            Some(SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
                        ) && next2_kind == Some(SyntaxKind::SEMICOLON)));
                (!is_default_ref).then_some(SvScopeEvent::Open(SvScopeKind::Clocking))
            }
            SyntaxKind::ENDCLOCKING_KW => Some(SvScopeEvent::Close(SvScopeKind::Clocking)),
            SyntaxKind::PROPERTY_KW => (!matches!(
                prev_kind,
                Some(
                    SyntaxKind::ASSERT_KW
                        | SyntaxKind::ASSUME_KW
                        | SyntaxKind::COVER_KW
                        | SyntaxKind::RESTRICT_KW
                        | SyntaxKind::EXPECT_KW
                )
            ))
            .then_some(SvScopeEvent::Open(SvScopeKind::Property)),
            SyntaxKind::ENDPROPERTY_KW => Some(SvScopeEvent::Close(SvScopeKind::Property)),
            SyntaxKind::SEQUENCE_KW => (!matches!(
                prev_kind,
                Some(
                    SyntaxKind::ASSERT_KW
                        | SyntaxKind::ASSUME_KW
                        | SyntaxKind::COVER_KW
                        | SyntaxKind::RESTRICT_KW
                        | SyntaxKind::EXPECT_KW
                )
            ))
            .then_some(SvScopeEvent::Open(SvScopeKind::Sequence)),
            SyntaxKind::ENDSEQUENCE_KW => Some(SvScopeEvent::Close(SvScopeKind::Sequence)),
            SyntaxKind::SPECIFY_KW => Some(SvScopeEvent::Open(SvScopeKind::Specify)),
            SyntaxKind::ENDSPECIFY_KW => Some(SvScopeEvent::Close(SvScopeKind::Specify)),
            SyntaxKind::COVERGROUP_KW => Some(SvScopeEvent::Open(SvScopeKind::Covergroup)),
            SyntaxKind::ENDGROUP_KW => Some(SvScopeEvent::Close(SvScopeKind::Covergroup)),
            SyntaxKind::FUNCTION_KW => (!matches!(
                prev_kind,
                Some(SyntaxKind::IMPORT_KW | SyntaxKind::EXPORT_KW)
            ))
            .then_some(SvScopeEvent::Open(SvScopeKind::Function)),
            SyntaxKind::ENDFUNCTION_KW => Some(SvScopeEvent::Close(SvScopeKind::Function)),
            SyntaxKind::TASK_KW => (!matches!(
                prev_kind,
                Some(SyntaxKind::IMPORT_KW | SyntaxKind::EXPORT_KW)
            ))
            .then_some(SvScopeEvent::Open(SvScopeKind::Task)),
            SyntaxKind::ENDTASK_KW => Some(SvScopeEvent::Close(SvScopeKind::Task)),
            SyntaxKind::GENERATE_KW => Some(SvScopeEvent::Open(SvScopeKind::Generate)),
            SyntaxKind::ENDGENERATE_KW => Some(SvScopeEvent::Close(SvScopeKind::Generate)),
            SyntaxKind::CASE_KW
            | SyntaxKind::CASEZ_KW
            | SyntaxKind::CASEX_KW
            | SyntaxKind::RANDCASE_KW => Some(SvScopeEvent::Open(SvScopeKind::Case)),
            SyntaxKind::ENDCASE_KW => Some(SvScopeEvent::Close(SvScopeKind::Case)),
            SyntaxKind::FORK_KW => (!matches!(
                prev_kind,
                Some(SyntaxKind::DISABLE_KW | SyntaxKind::WAIT_KW)
            ))
            .then_some(SvScopeEvent::Open(SvScopeKind::Fork)),
            SyntaxKind::JOIN_KW | SyntaxKind::JOIN_ANY_KW | SyntaxKind::JOIN_NONE_KW => {
                Some(SvScopeEvent::Close(SvScopeKind::Fork))
            }
            SyntaxKind::TICK_IDENT => match tok_text {
                "`ifdef" | "`ifndef" => Some(SvScopeEvent::Open(SvScopeKind::Ifdef)),
                "`endif" => Some(SvScopeEvent::Close(SvScopeKind::Ifdef)),
                _ => None,
            },
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unqualified_identifier_ignores_package_member_comments_and_strings() {
        assert!(contains_unqualified_identifier("W - 1 : 0", "W"));
        assert!(contains_unqualified_identifier(r"\W - 1 : 0", "W"));
        assert!(!contains_unqualified_identifier("pkg::W - 1 : 0", "W"));
        assert!(!contains_unqualified_identifier("bus.W - 1 : 0", "W"));
        assert!(!contains_unqualified_identifier("/* W */ 7 : 0", "W"));
        assert!(!contains_unqualified_identifier("\"W\"", "W"));
        assert!(!contains_unqualified_identifier("WIDTH - 1 : 0", "W"));
        assert!(contains_unqualified_identifier("pkg::W + W - 1 : 0", "W"));
    }
}
