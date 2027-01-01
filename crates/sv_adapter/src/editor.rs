use std::ops::Range as ByteRange;

use astli::syntax::{SyntaxKind, Token, tokenize};

/// A single highlighted SystemVerilog token span and theme capture name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvHighlightToken {
    pub range: ByteRange<usize>,
    pub capture: &'static str,
}

/// Logical bracket / block delimiter kind for SystemVerilog bracket matching.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvBracketKind {
    Paren,
    Bracket,
    Brace,
    BeginEnd,
    CaseEndcase,
    ForkJoin,
    GenerateEndgenerate,
}

/// A single SystemVerilog bracket or keyword block delimiter token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvBracketToken {
    pub range: ByteRange<usize>,
    pub kind: SvBracketKind,
    pub open: bool,
}

/// Tokenizes SystemVerilog/Verilog source into theme-aligned syntax highlight spans
/// using `astli_syntax::tokenize` without leaking `astli` types.
pub fn sv_highlight_tokens(text: &str) -> Vec<SvHighlightToken> {
    let raw = tokenize(text);
    let mut out = Vec::with_capacity(raw.len());
    let mut prev_sig: Option<SyntaxKind> = None;
    let mut i = 0usize;

    while i < raw.len() {
        let tok = raw[i];
        if tok.kind == SyntaxKind::EOF || tok.start >= tok.end {
            i += 1;
            continue;
        }

        // Detect SV attribute instance `(* ... *)` while carefully avoiding
        // wildcard sensitivity lists `always @(*)` and `always @ (*)`.
        if tok.kind == SyntaxKind::L_PAREN
            && prev_sig != Some(SyntaxKind::AT)
            && let Some(close_idx) = find_attribute_close(&raw, i)
        {
            // Opening `(*`
            let open_start = tok.start as usize;
            let open_end = raw[i + 1].end as usize;
            out.push(SvHighlightToken {
                range: open_start..open_end,
                capture: "annotation",
            });
            // Interior tokens between `(*` and `*)`
            for inner in &raw[(i + 2)..close_idx] {
                if inner.start >= inner.end || inner.kind == SyntaxKind::WHITESPACE {
                    continue;
                }
                let capture = match inner.kind {
                    SyntaxKind::LINE_COMMENT | SyntaxKind::BLOCK_COMMENT | SyntaxKind::ENVELOPE => {
                        "comment"
                    }
                    SyntaxKind::STRING_LITERAL
                    | SyntaxKind::MACRO_QUOTE
                    | SyntaxKind::MACRO_ESCAPED_QUOTE
                    | SyntaxKind::MACRO_STRING_ESCAPE => "string",
                    SyntaxKind::INT_LITERAL
                    | SyntaxKind::BASED_LITERAL
                    | SyntaxKind::INT_BASE
                    | SyntaxKind::UNBASED_UNSIZED_LITERAL
                    | SyntaxKind::TIME_LITERAL
                    | SyntaxKind::ONE_STEP_KW => "number",
                    SyntaxKind::REAL_LITERAL => "real",
                    _ => "annotation",
                };
                out.push(SvHighlightToken {
                    range: (inner.start as usize)..(inner.end as usize),
                    capture,
                });
            }
            // Closing `*)`
            let close_start = raw[close_idx].start as usize;
            let close_end = raw[close_idx + 1].end as usize;
            out.push(SvHighlightToken {
                range: close_start..close_end,
                capture: "annotation",
            });
            prev_sig = Some(SyntaxKind::R_PAREN);
            i = close_idx + 2;
            continue;
        }

        if let Some(capture) = sv_token_capture(tok.kind) {
            out.push(SvHighlightToken {
                range: (tok.start as usize)..(tok.end as usize),
                capture,
            });
        }
        if !tok.kind.is_trivia() {
            prev_sig = Some(tok.kind);
        }
        i += 1;
    }

    out
}

fn find_attribute_close(tokens: &[Token], open_paren_idx: usize) -> Option<usize> {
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
        // Stop searching if we hit a statement terminator or design-unit end so
        // an unclosed `(*` while editing does not consume the rest of the file.
        if matches!(
            cur.kind,
            SyntaxKind::SEMICOLON
                | SyntaxKind::ENDMODULE_KW
                | SyntaxKind::ENDINTERFACE_KW
                | SyntaxKind::ENDPACKAGE_KW
                | SyntaxKind::ENDCLASS_KW
                | SyntaxKind::EOF
        ) {
            return None;
        }
        j += 1;
    }
    None
}

fn sv_token_capture(kind: SyntaxKind) -> Option<&'static str> {
    match kind {
        SyntaxKind::WHITESPACE
        | SyntaxKind::EOF
        | SyntaxKind::IDENT
        | SyntaxKind::ESCAPED_IDENT
        | SyntaxKind::UDP_SYMBOL
        | SyntaxKind::LINE_CONTINUATION
        | SyntaxKind::LEX_ERROR => None,

        SyntaxKind::LINE_COMMENT | SyntaxKind::BLOCK_COMMENT | SyntaxKind::ENVELOPE => {
            Some("comment")
        }

        SyntaxKind::STRING_LITERAL
        | SyntaxKind::MACRO_QUOTE
        | SyntaxKind::MACRO_ESCAPED_QUOTE
        | SyntaxKind::MACRO_STRING_ESCAPE => Some("string"),

        SyntaxKind::INT_LITERAL
        | SyntaxKind::BASED_LITERAL
        | SyntaxKind::INT_BASE
        | SyntaxKind::UNBASED_UNSIZED_LITERAL
        | SyntaxKind::TIME_LITERAL
        | SyntaxKind::ONE_STEP_KW => Some("number"),

        SyntaxKind::REAL_LITERAL => Some("real"),

        SyntaxKind::TICK_IDENT | SyntaxKind::MACRO_PASTE | SyntaxKind::DIRECTIVE_TRIVIA => {
            Some("namespace")
        }

        SyntaxKind::SYSTEM_IDENT => Some("function"),

        SyntaxKind::MODULE_KW
        | SyntaxKind::ENDMODULE_KW
        | SyntaxKind::MACROMODULE_KW
        | SyntaxKind::INTERFACE_KW
        | SyntaxKind::ENDINTERFACE_KW
        | SyntaxKind::PACKAGE_KW
        | SyntaxKind::ENDPACKAGE_KW
        | SyntaxKind::PROGRAM_KW
        | SyntaxKind::ENDPROGRAM_KW
        | SyntaxKind::CLASS_KW
        | SyntaxKind::ENDCLASS_KW
        | SyntaxKind::PRIMITIVE_KW
        | SyntaxKind::ENDPRIMITIVE_KW
        | SyntaxKind::CONFIG_KW
        | SyntaxKind::ENDCONFIG_KW
        | SyntaxKind::CHECKER_KW
        | SyntaxKind::ENDCHECKER_KW => Some("module"),

        SyntaxKind::INPUT_KW
        | SyntaxKind::OUTPUT_KW
        | SyntaxKind::INOUT_KW
        | SyntaxKind::REF_KW
        | SyntaxKind::LOGIC_KW
        | SyntaxKind::WIRE_KW
        | SyntaxKind::REG_KW
        | SyntaxKind::BIT_KW
        | SyntaxKind::BYTE_KW
        | SyntaxKind::SHORTINT_KW
        | SyntaxKind::INT_KW
        | SyntaxKind::INTEGER_KW
        | SyntaxKind::LONGINT_KW
        | SyntaxKind::REAL_KW
        | SyntaxKind::SHORTREAL_KW
        | SyntaxKind::REALTIME_KW
        | SyntaxKind::TIME_KW
        | SyntaxKind::STRING_KW
        | SyntaxKind::VOID_KW
        | SyntaxKind::CHANDLE_KW
        | SyntaxKind::EVENT_KW
        | SyntaxKind::TRI_KW
        | SyntaxKind::TRI0_KW
        | SyntaxKind::TRI1_KW
        | SyntaxKind::TRIAND_KW
        | SyntaxKind::TRIOR_KW
        | SyntaxKind::TRIREG_KW
        | SyntaxKind::SUPPLY0_KW
        | SyntaxKind::SUPPLY1_KW
        | SyntaxKind::WAND_KW
        | SyntaxKind::WOR_KW
        | SyntaxKind::UWIRE_KW
        | SyntaxKind::INTERCONNECT_KW
        | SyntaxKind::VAR_KW
        | SyntaxKind::STRUCT_KW
        | SyntaxKind::UNION_KW
        | SyntaxKind::ENUM_KW
        | SyntaxKind::TYPEDEF_KW
        | SyntaxKind::PACKED_KW
        | SyntaxKind::PARAMETER_KW
        | SyntaxKind::LOCALPARAM_KW
        | SyntaxKind::SPECPARAM_KW
        | SyntaxKind::GENVAR_KW
        | SyntaxKind::TYPE_KW
        | SyntaxKind::CONST_KW
        | SyntaxKind::STATIC_KW
        | SyntaxKind::AUTOMATIC_KW
        | SyntaxKind::MODPORT_KW
        | SyntaxKind::NETTYPE_KW
        | SyntaxKind::LOCAL_KW
        | SyntaxKind::PROTECTED_KW
        | SyntaxKind::VIRTUAL_KW
        | SyntaxKind::RAND_KW
        | SyntaxKind::RANDC_KW => Some("declaration"),

        SyntaxKind::SIGNED_KW | SyntaxKind::UNSIGNED_KW => Some("signed"),

        k if k.is_keyword() => Some("keyword"),

        SyntaxKind::L_PAREN
        | SyntaxKind::R_PAREN
        | SyntaxKind::L_BRACK
        | SyntaxKind::R_BRACK
        | SyntaxKind::L_BRACE
        | SyntaxKind::R_BRACE
        | SyntaxKind::APOSTROPHE_L_BRACE
        | SyntaxKind::SEMICOLON
        | SyntaxKind::COMMA
        | SyntaxKind::DOT
        | SyntaxKind::COLON
        | SyntaxKind::COLON_COLON
        | SyntaxKind::HASH
        | SyntaxKind::AT
        | SyntaxKind::AT_AT => Some("punctuation"),

        _ => Some("operator"),
    }
}

/// Computes `(start_line, end_line)` 0-based foldable ranges for SystemVerilog/Verilog
/// using `astli_syntax::tokenize`.
///
/// Handles all SV design-unit and procedural blocks, preprocessor `` `ifdef ``..`` `endif ``
/// regions, multi-line `{...}` and `#(...)`/`(...)` lists, and block comments, while
/// skipping `extern`, `pure virtual`, DPI `import`/`export`, `typedef` forward declarations,
/// `virtual interface`, `disable/wait fork`, and `default clocking` references so they
/// never corrupt fold nesting.
pub fn sv_fold_ranges(text: &str) -> Vec<(usize, usize)> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum SvFoldKind {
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

    let starts = line_starts(text);
    let raw = tokenize(text);
    let mut stack: Vec<(SvFoldKind, usize)> = Vec::new();
    let mut folds: Vec<(usize, usize)> = Vec::new();

    // Collect significant token indices so lookbehind/lookahead skips trivia cleanly.
    let sig_indices: Vec<usize> = raw
        .iter()
        .enumerate()
        .filter_map(|(idx, tok)| {
            (!tok.kind.is_trivia() && tok.kind != SyntaxKind::EOF).then_some(idx)
        })
        .collect();

    // Fold multi-line block comments directly.
    for tok in &raw {
        if tok.kind == SyntaxKind::BLOCK_COMMENT && tok.start < tok.end {
            let start_line = line_for_offset(&starts, tok.start as usize);
            let end_line = line_for_offset(&starts, (tok.end as usize).saturating_sub(1));
            if end_line.saturating_sub(start_line) >= 2 {
                folds.push((start_line, end_line));
            }
        }
    }

    let mut in_prototype = false;
    let mut prototype_paren_depth = 0usize;

    let close_fold = |stack: &mut Vec<(SvFoldKind, usize)>,
                      target: SvFoldKind,
                      end_line: usize,
                      folds: &mut Vec<(usize, usize)>| {
        if let Some(pos) = stack.iter().rposition(|(kind, _)| *kind == target) {
            let (_, start_line) = stack.remove(pos);
            if end_line.saturating_sub(start_line) >= 2 {
                folds.push((start_line, end_line));
            }
        }
    };

    for (sig_pos, &raw_idx) in sig_indices.iter().enumerate() {
        let tok = raw[raw_idx];
        let line = line_for_offset(&starts, tok.start as usize);
        let prev_kind = sig_pos.checked_sub(1).map(|p| raw[sig_indices[p]].kind);
        let next_kind = sig_indices.get(sig_pos + 1).map(|&idx| raw[idx].kind);
        let next2_kind = sig_indices.get(sig_pos + 2).map(|&idx| raw[idx].kind);

        // Track statement-scoped prototype modifiers: `extern`, `pure`, `typedef`,
        // and DPI `import "DPI-C" ...` / `export "DPI-C" ...`.
        if in_prototype {
            match tok.kind {
                SyntaxKind::L_PAREN => {
                    prototype_paren_depth += 1;
                    stack.push((SvFoldKind::Paren, line));
                    continue;
                }
                SyntaxKind::R_PAREN => {
                    prototype_paren_depth = prototype_paren_depth.saturating_sub(1);
                    close_fold(&mut stack, SvFoldKind::Paren, line, &mut folds);
                    continue;
                }
                SyntaxKind::L_BRACE | SyntaxKind::APOSTROPHE_L_BRACE => {
                    stack.push((SvFoldKind::Brace, line));
                    continue;
                }
                SyntaxKind::R_BRACE => {
                    close_fold(&mut stack, SvFoldKind::Brace, line, &mut folds);
                    continue;
                }
                SyntaxKind::SEMICOLON if prototype_paren_depth == 0 => {
                    in_prototype = false;
                    continue;
                }
                _ => continue,
            }
        }

        match tok.kind {
            SyntaxKind::EXTERN_KW | SyntaxKind::PURE_KW | SyntaxKind::TYPEDEF_KW => {
                in_prototype = true;
                prototype_paren_depth = 0;
            }
            SyntaxKind::IMPORT_KW | SyntaxKind::EXPORT_KW
                if next_kind == Some(SyntaxKind::STRING_LITERAL) =>
            {
                // DPI-C / DPI import/export function or task prototype.
                in_prototype = true;
                prototype_paren_depth = 0;
            }
            SyntaxKind::L_BRACE | SyntaxKind::APOSTROPHE_L_BRACE => {
                stack.push((SvFoldKind::Brace, line));
            }
            SyntaxKind::R_BRACE => {
                close_fold(&mut stack, SvFoldKind::Brace, line, &mut folds);
            }
            SyntaxKind::L_PAREN => {
                stack.push((SvFoldKind::Paren, line));
            }
            SyntaxKind::R_PAREN => {
                close_fold(&mut stack, SvFoldKind::Paren, line, &mut folds);
            }
            SyntaxKind::BEGIN_KW => stack.push((SvFoldKind::Begin, line)),
            SyntaxKind::END_KW => close_fold(&mut stack, SvFoldKind::Begin, line, &mut folds),
            SyntaxKind::MODULE_KW | SyntaxKind::MACROMODULE_KW => {
                stack.push((SvFoldKind::Module, line));
            }
            SyntaxKind::ENDMODULE_KW => {
                close_fold(&mut stack, SvFoldKind::Module, line, &mut folds);
            }
            SyntaxKind::INTERFACE_KW => {
                // Skip `interface class` (closed by `endclass`), `virtual interface` variables,
                // and generic interface ports (`interface bus`, `interface.mp bus`).
                let in_paren = stack.iter().any(|(kind, _)| *kind == SvFoldKind::Paren);
                if !in_paren
                    && next_kind != Some(SyntaxKind::CLASS_KW)
                    && next_kind != Some(SyntaxKind::DOT)
                    && prev_kind != Some(SyntaxKind::VIRTUAL_KW)
                {
                    stack.push((SvFoldKind::Interface, line));
                }
            }
            SyntaxKind::ENDINTERFACE_KW => {
                close_fold(&mut stack, SvFoldKind::Interface, line, &mut folds);
            }
            SyntaxKind::PACKAGE_KW => stack.push((SvFoldKind::Package, line)),
            SyntaxKind::ENDPACKAGE_KW => {
                close_fold(&mut stack, SvFoldKind::Package, line, &mut folds);
            }
            SyntaxKind::CLASS_KW => stack.push((SvFoldKind::Class, line)),
            SyntaxKind::ENDCLASS_KW => {
                close_fold(&mut stack, SvFoldKind::Class, line, &mut folds);
            }
            SyntaxKind::PROGRAM_KW => stack.push((SvFoldKind::Program, line)),
            SyntaxKind::ENDPROGRAM_KW => {
                close_fold(&mut stack, SvFoldKind::Program, line, &mut folds);
            }
            SyntaxKind::CLOCKING_KW => {
                // Skip `default clocking cb;`, `default clocking \cb ;`, and `default clocking;`.
                let is_default_ref = prev_kind == Some(SyntaxKind::DEFAULT_KW)
                    && (next_kind == Some(SyntaxKind::SEMICOLON)
                        || (matches!(
                            next_kind,
                            Some(SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
                        ) && next2_kind == Some(SyntaxKind::SEMICOLON)));
                if !is_default_ref {
                    stack.push((SvFoldKind::Clocking, line));
                }
            }
            SyntaxKind::ENDCLOCKING_KW => {
                close_fold(&mut stack, SvFoldKind::Clocking, line, &mut folds);
            }
            SyntaxKind::PROPERTY_KW => {
                if !matches!(
                    prev_kind,
                    Some(
                        SyntaxKind::ASSERT_KW
                            | SyntaxKind::ASSUME_KW
                            | SyntaxKind::COVER_KW
                            | SyntaxKind::RESTRICT_KW
                            | SyntaxKind::EXPECT_KW
                    )
                ) {
                    stack.push((SvFoldKind::Property, line));
                }
            }
            SyntaxKind::ENDPROPERTY_KW => {
                close_fold(&mut stack, SvFoldKind::Property, line, &mut folds);
            }
            SyntaxKind::SEQUENCE_KW => {
                if !matches!(
                    prev_kind,
                    Some(
                        SyntaxKind::ASSERT_KW
                            | SyntaxKind::ASSUME_KW
                            | SyntaxKind::COVER_KW
                            | SyntaxKind::RESTRICT_KW
                            | SyntaxKind::EXPECT_KW
                    )
                ) {
                    stack.push((SvFoldKind::Sequence, line));
                }
            }
            SyntaxKind::ENDSEQUENCE_KW => {
                close_fold(&mut stack, SvFoldKind::Sequence, line, &mut folds);
            }
            SyntaxKind::SPECIFY_KW => stack.push((SvFoldKind::Specify, line)),
            SyntaxKind::ENDSPECIFY_KW => {
                close_fold(&mut stack, SvFoldKind::Specify, line, &mut folds);
            }
            SyntaxKind::COVERGROUP_KW => stack.push((SvFoldKind::Covergroup, line)),
            SyntaxKind::ENDGROUP_KW => {
                close_fold(&mut stack, SvFoldKind::Covergroup, line, &mut folds);
            }
            SyntaxKind::FUNCTION_KW => {
                if !matches!(
                    prev_kind,
                    Some(SyntaxKind::IMPORT_KW | SyntaxKind::EXPORT_KW)
                ) {
                    stack.push((SvFoldKind::Function, line));
                }
            }
            SyntaxKind::ENDFUNCTION_KW => {
                close_fold(&mut stack, SvFoldKind::Function, line, &mut folds);
            }
            SyntaxKind::TASK_KW => {
                if !matches!(
                    prev_kind,
                    Some(SyntaxKind::IMPORT_KW | SyntaxKind::EXPORT_KW)
                ) {
                    stack.push((SvFoldKind::Task, line));
                }
            }
            SyntaxKind::ENDTASK_KW => {
                close_fold(&mut stack, SvFoldKind::Task, line, &mut folds);
            }
            SyntaxKind::GENERATE_KW => stack.push((SvFoldKind::Generate, line)),
            SyntaxKind::ENDGENERATE_KW => {
                close_fold(&mut stack, SvFoldKind::Generate, line, &mut folds);
            }
            SyntaxKind::CASE_KW
            | SyntaxKind::CASEZ_KW
            | SyntaxKind::CASEX_KW
            | SyntaxKind::RANDCASE_KW => {
                stack.push((SvFoldKind::Case, line));
            }
            SyntaxKind::ENDCASE_KW => {
                close_fold(&mut stack, SvFoldKind::Case, line, &mut folds);
            }
            SyntaxKind::FORK_KW => {
                if !matches!(
                    prev_kind,
                    Some(SyntaxKind::DISABLE_KW | SyntaxKind::WAIT_KW)
                ) {
                    stack.push((SvFoldKind::Fork, line));
                }
            }
            SyntaxKind::JOIN_KW | SyntaxKind::JOIN_ANY_KW | SyntaxKind::JOIN_NONE_KW => {
                close_fold(&mut stack, SvFoldKind::Fork, line, &mut folds);
            }
            SyntaxKind::TICK_IDENT => match tok.text(text) {
                "`ifdef" | "`ifndef" => stack.push((SvFoldKind::Ifdef, line)),
                "`endif" => close_fold(&mut stack, SvFoldKind::Ifdef, line, &mut folds),
                _ => {}
            },
            _ => {}
        }
    }

    // Sort by start line ascending, preferring the outermost (largest end_line) fold
    // when two constructs begin on the same line (e.g. `module top (`).
    folds.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| right.1.cmp(&left.1)));
    folds.dedup_by_key(|fold| fold.0);
    folds
}

/// Collects token-accurate bracket and block-keyword delimiters for SystemVerilog/Verilog
/// using `astli_syntax::tokenize`, ignoring comments, strings, and `\escaped ` identifiers.
pub fn sv_bracket_tokens(text: &str) -> Vec<SvBracketToken> {
    let raw = tokenize(text);
    let mut out = Vec::new();
    let mut prev_sig: Option<SyntaxKind> = None;

    for tok in raw {
        if tok.kind == SyntaxKind::EOF || tok.start >= tok.end {
            continue;
        }
        let range = (tok.start as usize)..(tok.end as usize);
        let entry = match tok.kind {
            SyntaxKind::L_PAREN => Some((SvBracketKind::Paren, true)),
            SyntaxKind::R_PAREN => Some((SvBracketKind::Paren, false)),
            SyntaxKind::L_BRACK => Some((SvBracketKind::Bracket, true)),
            SyntaxKind::R_BRACK => Some((SvBracketKind::Bracket, false)),
            SyntaxKind::L_BRACE | SyntaxKind::APOSTROPHE_L_BRACE => {
                Some((SvBracketKind::Brace, true))
            }
            SyntaxKind::R_BRACE => Some((SvBracketKind::Brace, false)),
            SyntaxKind::BEGIN_KW => Some((SvBracketKind::BeginEnd, true)),
            SyntaxKind::END_KW => Some((SvBracketKind::BeginEnd, false)),
            SyntaxKind::CASE_KW
            | SyntaxKind::CASEZ_KW
            | SyntaxKind::CASEX_KW
            | SyntaxKind::RANDCASE_KW => Some((SvBracketKind::CaseEndcase, true)),
            SyntaxKind::ENDCASE_KW => Some((SvBracketKind::CaseEndcase, false)),
            SyntaxKind::FORK_KW
                if !matches!(prev_sig, Some(SyntaxKind::DISABLE_KW | SyntaxKind::WAIT_KW)) =>
            {
                Some((SvBracketKind::ForkJoin, true))
            }
            SyntaxKind::JOIN_KW | SyntaxKind::JOIN_ANY_KW | SyntaxKind::JOIN_NONE_KW => {
                Some((SvBracketKind::ForkJoin, false))
            }
            SyntaxKind::GENERATE_KW => Some((SvBracketKind::GenerateEndgenerate, true)),
            SyntaxKind::ENDGENERATE_KW => Some((SvBracketKind::GenerateEndgenerate, false)),
            _ => None,
        };
        if let Some((kind, open)) = entry {
            out.push(SvBracketToken { range, kind, open });
        }
        if !tok.kind.is_trivia() {
            prev_sig = Some(tok.kind);
        }
    }

    out
}

fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(index + 1);
        }
    }
    starts
}

fn line_for_offset(starts: &[usize], offset: usize) -> usize {
    match starts.binary_search(&offset) {
        Ok(line) => line,
        Err(next) => next.saturating_sub(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_tokens_handle_attributes_escaped_idents_and_stop_all_caps_type_bug() {
        let src = r#"(* ASYNC_REG = "TRUE", astli_allow = "inferred-latch" *)
module top #(parameter int WIDTH = 8) (
    input  logic \my+clk ,
    output logic [WIDTH-1:0] DATA_OUT
);
    always @(*) begin
        DATA_OUT = `MY_MACRO + $clog2(WIDTH) + 8'hFF + 1.5;
    end
endmodule
"#;
        let tokens = sv_highlight_tokens(src);
        let at_text = |needle: &str| {
            let start = src.find(needle).expect(needle);
            let end = start + needle.len();
            tokens
                .iter()
                .find(|t| t.range == (start..end))
                .map(|t| t.capture)
        };

        assert_eq!(at_text("(*"), Some("annotation"));
        assert_eq!(at_text("ASYNC_REG"), Some("annotation"));
        assert_eq!(at_text("\"TRUE\""), Some("string"));
        assert_eq!(at_text("*)"), Some("annotation"));
        assert_eq!(at_text("module"), Some("module"));
        assert_eq!(at_text("parameter"), Some("declaration"));
        assert_eq!(at_text("logic"), Some("declaration"));
        // ALL_CAPS identifiers must NOT be miscolored as "type".
        assert_eq!(at_text("WIDTH"), None);
        assert_eq!(at_text("DATA_OUT"), None);
        // `always @(*)` must NOT trigger attribute annotation styling.
        let at_star = src.find("@(*)").unwrap();
        assert!(
            !tokens.iter().any(|t| t.range.start >= at_star
                && t.range.end <= at_star + 4
                && t.capture == "annotation"),
            "always @(*) must not be colored as annotation"
        );
        assert_eq!(at_text("`MY_MACRO"), Some("namespace"));
        assert_eq!(at_text("$clog2"), Some("function"));
        assert_eq!(at_text("1.5"), Some("real"));
    }

    #[test]
    fn fold_ranges_cover_sv_blocks_ifdef_multiline_parens_and_skip_prototypes() {
        let src = r#"`ifdef SYNTHESIS
package my_pkg;
    typedef struct packed {
        logic a;
        logic b;
    } pair_t;
endpackage
`endif

interface bus_if;
    logic valid;
    logic ready;
endinterface

module top #(
    parameter int A = 1,
    parameter int B = 2
) (
    input  logic clk,
    output logic out
);
    import "DPI-C" function int c_add(int a, int b);
    extern function void helper();
    default clocking;
    assert property (@(posedge clk) out);
    cover sequence (@(posedge clk) out);

    function automatic logic foo(logic x);
        fork
            out = x;
            out = ~x;
        join_none
        return x;
    endfunction
endmodule

interface modport_fn_if;
    modport mp (import function void ping());
endinterface
"#;
        let folds = sv_fold_ranges(src);
        let lines: Vec<&str> = src.lines().collect();
        let line_of = |needle: &str| lines.iter().position(|l| l.contains(needle)).unwrap();

        assert!(folds.contains(&(line_of("`ifdef SYNTHESIS"), line_of("`endif"))));
        assert!(folds.contains(&(line_of("package my_pkg"), line_of("endpackage"))));
        assert!(folds.contains(&(line_of("typedef struct"), line_of("} pair_t;"))));
        assert!(folds.contains(&(line_of("interface bus_if"), line_of("endinterface"))));
        assert!(folds.contains(&(line_of("module top"), line_of("endmodule"))));
        assert!(folds.contains(&(line_of(") ("), line_of(");"))));
        assert!(folds.contains(&(line_of("function automatic"), line_of("endfunction"))));
        assert!(folds.contains(&(line_of("fork"), line_of("join_none"))));
        // DPI import, extern, SVA, default clocking, and modport import prototypes must not start bogus folds.
        assert!(!folds.iter().any(|&(s, _)| s == line_of("import \"DPI-C\"")));
        assert!(!folds.iter().any(|&(s, _)| s == line_of("extern function")));
        assert!(
            !folds
                .iter()
                .any(|&(s, _)| s == line_of("default clocking;"))
        );
        assert!(!folds.iter().any(|&(s, _)| s == line_of("assert property")));
        assert!(!folds.iter().any(|&(s, _)| s == line_of("cover sequence")));
        assert!(!folds.iter().any(|&(s, _)| s == line_of("modport mp")));
    }

    #[test]
    fn bracket_tokens_match_delimiters_and_keywords_while_ignoring_comments_and_escaped_idents() {
        let src = r#"module m;
    // begin ( [ {
    localparam string S = "end ) ] }";
    logic \begin ;
    always_comb begin
        case (1'b1)
            default: ;
        endcase
    end
    initial begin
        fork
            disable fork;
        join_any
    end
endmodule
"#;
        let tokens = sv_bracket_tokens(src);
        let kinds: Vec<(SvBracketKind, bool)> = tokens.iter().map(|t| (t.kind, t.open)).collect();
        assert_eq!(
            kinds,
            vec![
                (SvBracketKind::BeginEnd, true),
                (SvBracketKind::CaseEndcase, true),
                (SvBracketKind::Paren, true),
                (SvBracketKind::Paren, false),
                (SvBracketKind::CaseEndcase, false),
                (SvBracketKind::BeginEnd, false),
                (SvBracketKind::BeginEnd, true),
                (SvBracketKind::ForkJoin, true),
                (SvBracketKind::ForkJoin, false),
                (SvBracketKind::BeginEnd, false),
            ]
        );
    }

    #[test]
    fn fold_ranges_ignores_generic_interface_port_in_port_list() {
        let src = r#"module consumer (
    input logic clk,
    interface.slave bus,
    interface raw_bus
);
    always_ff @(posedge clk) begin
        // body
    end
endmodule
"#;
        let folds = sv_fold_ranges(src);
        let module_fold = folds.iter().find(|&&(s, _)| s == 0).copied();
        assert_eq!(module_fold, Some((0, 8)), "folds: {folds:?}");
        // Must NOT create any bogus fold starting on `interface.slave` or `interface raw_bus` lines.
        assert!(
            !folds.iter().any(|&(s, _)| s == 2 || s == 3),
            "folds: {folds:?}"
        );
    }
}
