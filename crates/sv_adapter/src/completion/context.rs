use std::collections::HashSet;

use astli::syntax::{SyntaxKind, Token, tokenize};

use crate::syntax_util::{SvScopeEvent, SvScopeKind, SvTokenScanner, is_attribute_stop_token};

use super::{SvCompletionContext, index::WorkspaceSvIndex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SyntacticContext {
    TopLevel,
    HeaderTopLevel,
    PortOrParamHeader,
    ModuleBody,
    ModuleStmtStart,
    Procedural,
    PackageBody,
    InterfaceBody,
}

pub(super) enum ConnectionContext {
    Param {
        target_module: String,
        already_used: HashSet<String>,
        dot_typed: bool,
    },
    Port {
        target_module: String,
        already_used: HashSet<String>,
        dot_typed: bool,
    },
}

/// Fast lexical check returning `true` when completion at `offset` in `text` is in a
/// package-scope (`pkg::`) or member-access (`expr.`) position that benefits from a
/// semantic [`crate::SvElaborationSession`].
pub fn sv_completion_uses_semantic_session(text: &str, offset: usize) -> bool {
    let cursor = floor_char_boundary(text, offset);
    let tokens = tokenize(text);
    if cursor_in_comment_or_string(text, &tokens, cursor) {
        return false;
    }
    let (prefix_start, prefix) = extract_prefix(text, cursor);
    if prefix.starts_with('`') || prefix.starts_with('$') {
        return false;
    }
    let sig_before: Vec<Token> = tokens
        .iter()
        .copied()
        .filter(|tok| {
            !tok.kind.is_trivia()
                && tok.kind != SyntaxKind::EOF
                && (tok.end as usize) <= prefix_start
        })
        .collect();
    if is_attribute_name_context(&sig_before) || is_macro_name_directive_context(&sig_before, text)
    {
        return false;
    }
    package_scope_before(&sig_before, text).is_some()
        || member_access_chain(&sig_before, text).is_some()
}

pub(super) fn cursor_in_comment_or_string(text: &str, tokens: &[Token], cursor: usize) -> bool {
    for tok in tokens {
        let start = tok.start as usize;
        let end = tok.end as usize;
        match tok.kind {
            SyntaxKind::LINE_COMMENT => {
                if cursor > start && cursor <= end {
                    return true;
                }
            }
            SyntaxKind::BLOCK_COMMENT | SyntaxKind::STRING_LITERAL | SyntaxKind::ENVELOPE => {
                if cursor > start && cursor < end {
                    return true;
                }
            }
            SyntaxKind::LEX_ERROR => {
                let slice = &text[start..end];
                if (slice.starts_with("/*") || slice.starts_with('"'))
                    && cursor > start
                    && cursor <= end
                {
                    return true;
                }
            }
            _ => {}
        }
        if start > cursor {
            break;
        }
    }
    false
}

pub(super) fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

pub(super) fn extract_prefix(text: &str, cursor: usize) -> (usize, &str) {
    let cursor = floor_char_boundary(text, cursor);
    let before = &text[..cursor];
    let mut start = before
        .char_indices()
        .rev()
        .take_while(|(_, ch)| ch.is_alphanumeric() || matches!(ch, '_' | '$'))
        .last()
        .map(|(idx, _)| idx)
        .unwrap_or(before.len());
    // Include a leading `` ` `` trigger character in the prefix.
    if start > 0 && before.as_bytes()[start - 1] == b'`' {
        start -= 1;
    }
    (start, &before[start..])
}

pub(super) fn is_attribute_name_context(sig_before: &[Token]) -> bool {
    // Walk backwards to find an unclosed `(*` before any `*)`, `;`, or unit end.
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut i = sig_before.len();
    while i > 0 {
        i -= 1;
        let tok = sig_before[i];
        match tok.kind {
            SyntaxKind::STAR
                if i > 0 && paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 =>
            {
                let prev = sig_before[i - 1];
                if prev.kind == SyntaxKind::L_PAREN && prev.end == tok.start {
                    // Reject `@(*`.
                    let before_open = i.checked_sub(2).map(|k| sig_before[k].kind);
                    if before_open == Some(SyntaxKind::AT) {
                        return false;
                    }
                    // Attribute name position is right after `(*`, or right after a
                    // top-level `,` inside the attribute block.
                    if i + 1 == sig_before.len() {
                        return true;
                    }
                    if sig_before.last().map(|t| t.kind) != Some(SyntaxKind::COMMA) {
                        return false;
                    }
                    let mut p = 0usize;
                    let mut b = 0usize;
                    let mut c = 0usize;
                    for inner in &sig_before[(i + 1)..sig_before.len() - 1] {
                        match inner.kind {
                            SyntaxKind::L_PAREN => p += 1,
                            SyntaxKind::R_PAREN => p = p.saturating_sub(1),
                            SyntaxKind::L_BRACK => b += 1,
                            SyntaxKind::R_BRACK => b = b.saturating_sub(1),
                            SyntaxKind::L_BRACE => c += 1,
                            SyntaxKind::R_BRACE => c = c.saturating_sub(1),
                            _ => {}
                        }
                    }
                    return p == 0 && b == 0 && c == 0;
                }
            }
            SyntaxKind::R_PAREN if i > 0 => {
                let prev = sig_before[i - 1];
                if prev.kind == SyntaxKind::STAR && prev.end == tok.start {
                    return false;
                }
                paren_depth += 1;
            }
            SyntaxKind::L_PAREN => {
                paren_depth = paren_depth.saturating_sub(1);
            }
            SyntaxKind::R_BRACK => bracket_depth += 1,
            SyntaxKind::L_BRACK => bracket_depth = bracket_depth.saturating_sub(1),
            SyntaxKind::R_BRACE => brace_depth += 1,
            SyntaxKind::L_BRACE => brace_depth = brace_depth.saturating_sub(1),
            kind if is_attribute_stop_token(kind) => return false,
            _ => {}
        }
    }
    false
}

pub(super) fn package_scope_before<'a>(sig_before: &[Token], text: &'a str) -> Option<&'a str> {
    if sig_before.len() < 2 {
        return None;
    }
    let last = sig_before[sig_before.len() - 1];
    let prev = sig_before[sig_before.len() - 2];
    if last.kind == SyntaxKind::COLON_COLON
        && matches!(prev.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
    {
        Some(prev.text(text).trim())
    } else {
        None
    }
}

pub(super) fn is_macro_name_directive_context(sig_before: &[Token], text: &str) -> bool {
    sig_before.last().is_some_and(|tok| {
        tok.kind == SyntaxKind::TICK_IDENT
            && matches!(tok.text(text), "`ifdef" | "`ifndef" | "`elsif" | "`undef")
    })
}

pub(super) fn detect_connection_list_context(
    tokens: &[Token],
    text: &str,
    prefix_start: usize,
    ctx: &SvCompletionContext<'_>,
    index: &WorkspaceSvIndex,
) -> Option<ConnectionContext> {
    let sig: Vec<Token> = tokens
        .iter()
        .copied()
        .filter(|t| !t.kind.is_trivia() && t.kind != SyntaxKind::EOF)
        .collect();

    // Find index of first significant token at or after `prefix_start`.
    let cursor_sig_idx = sig.partition_point(|t| (t.end as usize) <= prefix_start);

    // Find the innermost unmatched `(` before `cursor_sig_idx`.
    let mut depth = 0usize;
    let mut open_idx = None;
    for idx in (0..cursor_sig_idx).rev() {
        match sig[idx].kind {
            SyntaxKind::R_PAREN => depth += 1,
            SyntaxKind::L_PAREN => {
                if depth == 0 {
                    open_idx = Some(idx);
                    break;
                }
                depth -= 1;
            }
            SyntaxKind::SEMICOLON | SyntaxKind::BEGIN_KW | SyntaxKind::END_KW => break,
            _ => {}
        }
    }
    let open_idx = open_idx?;

    // Determine whether we are at formal-name position inside this `(...)`:
    // right after `(`, `,`, or `.` (at depth 0 inside this `(...)`).
    let prev_tok = cursor_sig_idx.checked_sub(1).map(|i| sig[i]);
    let (dot_typed, at_entry_start) = match prev_tok.map(|t| t.kind) {
        Some(SyntaxKind::DOT) => {
            // Confirm the token right before `.` is `(` or `,` (NOT an expression like `foo.`).
            let before_dot = cursor_sig_idx.checked_sub(2).map(|i| sig[i].kind);
            if matches!(before_dot, Some(SyntaxKind::L_PAREN | SyntaxKind::COMMA)) {
                (true, true)
            } else {
                return None;
            }
        }
        Some(SyntaxKind::L_PAREN | SyntaxKind::COMMA) => (false, true),
        _ => (false, false),
    };
    if !at_entry_start {
        return None;
    }

    // Collect already-used `.name(...)` formals inside this paren list, excluding the active token.
    let already_used = collect_named_formals_in_parens(&sig, text, open_idx, prefix_start);

    // Case A: `#(` parameter override list -> `<mod_name> #(` (not a `module`/`interface` header!).
    if open_idx >= 2 && sig[open_idx - 1].kind == SyntaxKind::HASH {
        let mod_tok = sig[open_idx - 2];
        if !matches!(mod_tok.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
            return None;
        }
        // Reject module/interface/class/program declarations (`module foo #(`).
        if open_idx >= 3
            && matches!(
                sig[open_idx - 3].kind,
                SyntaxKind::MODULE_KW
                    | SyntaxKind::MACROMODULE_KW
                    | SyntaxKind::INTERFACE_KW
                    | SyntaxKind::CLASS_KW
                    | SyntaxKind::PROGRAM_KW
                    | SyntaxKind::AUTOMATIC_KW
                    | SyntaxKind::STATIC_KW
            )
        {
            return None;
        }
        let target_module = mod_tok.text(text).trim().to_owned();
        if is_known_instantiable(&target_module, ctx, index) {
            return Some(ConnectionContext::Param {
                target_module,
                already_used,
                dot_typed,
            });
        }
        return None;
    }

    // Case B: `<mod_name> [#(...)] <inst_name> [[...]] (` port connection list.
    let mut scan = open_idx;
    // Skip optional instance array dimensions `[...]` before `(`.
    while scan > 0 && sig[scan - 1].kind == SyntaxKind::R_BRACK {
        let mut bdepth = 1usize;
        scan -= 1;
        while scan > 0 && bdepth > 0 {
            scan -= 1;
            match sig[scan].kind {
                SyntaxKind::R_BRACK => bdepth += 1,
                SyntaxKind::L_BRACK => bdepth -= 1,
                _ => {}
            }
        }
    }
    // Must have an instance name IDENT immediately before `(`.
    if scan == 0
        || !matches!(
            sig[scan - 1].kind,
            SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT
        )
    {
        return None;
    }
    scan -= 1;

    // Skip optional `#(...)` parameter override list before instance name.
    if scan > 0 && sig[scan - 1].kind == SyntaxKind::R_PAREN {
        let mut pdepth = 1usize;
        scan -= 1;
        while scan > 0 && pdepth > 0 {
            scan -= 1;
            match sig[scan].kind {
                SyntaxKind::R_PAREN => pdepth += 1,
                SyntaxKind::L_PAREN => pdepth -= 1,
                _ => {}
            }
        }
        if scan > 0 && sig[scan - 1].kind == SyntaxKind::HASH {
            scan -= 1;
        } else {
            return None;
        }
    }

    // Must have a module/interface type name IDENT before that.
    if scan == 0
        || !matches!(
            sig[scan - 1].kind,
            SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT
        )
    {
        return None;
    }
    let target_module = sig[scan - 1].text(text).trim().to_owned();
    if is_known_instantiable(&target_module, ctx, index) {
        return Some(ConnectionContext::Port {
            target_module,
            already_used,
            dot_typed,
        });
    }
    None
}

fn collect_named_formals_in_parens(
    sig: &[Token],
    text: &str,
    open_idx: usize,
    prefix_start: usize,
) -> HashSet<String> {
    let mut used = HashSet::new();
    let mut depth = 0usize;
    let mut i = open_idx + 1;
    while i < sig.len() {
        match sig[i].kind {
            SyntaxKind::L_PAREN => depth += 1,
            SyntaxKind::R_PAREN => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            SyntaxKind::DOT if depth == 0 => {
                if let Some(name_tok) = sig.get(i + 1)
                    && matches!(name_tok.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
                {
                    let tok_start = name_tok.start as usize;
                    let tok_end = name_tok.end as usize;
                    if tok_start <= prefix_start && prefix_start <= tok_end {
                        i += 1;
                        continue;
                    }
                    // Only count as already connected if followed by `(` or `,` or `)` (not the incomplete prefix being typed).
                    if let Some(after) = sig.get(i + 2)
                        && matches!(
                            after.kind,
                            SyntaxKind::L_PAREN | SyntaxKind::COMMA | SyntaxKind::R_PAREN
                        )
                    {
                        used.insert(name_tok.text(text).trim().to_owned());
                    }
                }
            }
            SyntaxKind::SEMICOLON if depth == 0 => break,
            _ => {}
        }
        i += 1;
    }
    used
}

fn is_known_instantiable(
    name: &str,
    ctx: &SvCompletionContext<'_>,
    index: &WorkspaceSvIndex,
) -> bool {
    ctx.modules.iter().any(|m| m.name == name)
        || ctx.external_modules.iter().any(|m| m.name == name)
        || index.interfaces.contains_key(name)
}

pub(super) fn member_access_chain(
    sig_before: &[Token],
    text: &str,
) -> Option<Vec<(String, usize)>> {
    if sig_before.last().map(|t| t.kind) != Some(SyntaxKind::DOT) {
        return None;
    }
    let mut chain = Vec::new();
    let mut idx = sig_before.len() - 1;
    loop {
        if idx == 0 {
            break;
        }
        // Skip optional `[...]` index expressions before `.`, counting scalar element subscripts
        // (ignoring part-select slices like `[1:0]`, `[i+:4]`, `[i-:4]` which keep array rank,
        // while allowing ternary expressions like `[sel ? 1 : 0]`).
        let mut scalar_indices = 0usize;
        while idx > 0 && sig_before[idx - 1].kind == SyntaxKind::R_BRACK {
            let mut depth = 1usize;
            let mut is_indexed_part_select = false;
            let mut colon_count = 0usize;
            let mut question_count = 0usize;
            idx -= 1;
            while idx > 0 && depth > 0 {
                idx -= 1;
                match sig_before[idx].kind {
                    SyntaxKind::R_BRACK => depth += 1,
                    SyntaxKind::L_BRACK => depth -= 1,
                    SyntaxKind::PLUS_COLON | SyntaxKind::MINUS_COLON if depth == 1 => {
                        is_indexed_part_select = true;
                    }
                    SyntaxKind::COLON if depth == 1 => {
                        colon_count += 1;
                    }
                    SyntaxKind::QUESTION if depth == 1 => {
                        question_count += 1;
                    }
                    _ => {}
                }
            }
            let is_slice = is_indexed_part_select || colon_count > question_count;
            if !is_slice {
                scalar_indices += 1;
            }
        }
        if idx == 0 {
            break;
        }
        let tok = sig_before[idx - 1];
        if !matches!(tok.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
            break;
        }
        chain.push((tok.text(text).trim().to_owned(), scalar_indices));
        idx -= 1;
        if idx > 0 && sig_before[idx - 1].kind == SyntaxKind::DOT {
            idx -= 1;
        } else {
            break;
        }
    }
    chain.reverse();
    (!chain.is_empty()).then_some(chain)
}

pub(super) fn classify_syntactic_context(sig_before: &[Token], text: &str) -> SyntacticContext {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Unit {
        Module,
        Interface,
        Package,
        Class,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ProcBlock {
        Begin,
        Case,
        Fork,
    }

    let mut scanner = SvTokenScanner::new();
    let mut unit_stack: Vec<Unit> = Vec::new();
    let mut in_header = false;
    let mut header_paren_depth = 0usize;
    let mut proc_blocks: Vec<ProcBlock> = Vec::new();
    let mut pending_proc_stmt = false;
    let mut proc_if_depth = 0usize;
    let mut awaiting_else = false;
    let mut in_subroutine = false;

    for (idx, tok) in sig_before.iter().enumerate() {
        let prev = idx.checked_sub(1).map(|i| sig_before[i].kind);
        let next = sig_before.get(idx + 1).map(|t| t.kind);
        let next2 = sig_before.get(idx + 2).map(|t| t.kind);
        if awaiting_else && tok.kind != SyntaxKind::ELSE_KW {
            awaiting_else = false;
            proc_if_depth = 0;
        }

        let event = scanner.step(prev, tok.kind, tok.text(text), next, next2);
        match event {
            Some(SvScopeEvent::Open(SvScopeKind::Module)) => {
                unit_stack.push(Unit::Module);
                in_header = true;
                header_paren_depth = 0;
            }
            Some(SvScopeEvent::Close(SvScopeKind::Module)) => {
                unit_stack.pop();
                in_header = false;
                proc_blocks.clear();
                pending_proc_stmt = false;
                proc_if_depth = 0;
                awaiting_else = false;
                in_subroutine = false;
            }
            Some(SvScopeEvent::Open(SvScopeKind::Interface)) if !in_header => {
                unit_stack.push(Unit::Interface);
                in_header = true;
                header_paren_depth = 0;
            }
            Some(SvScopeEvent::Close(SvScopeKind::Interface)) => {
                unit_stack.pop();
                in_header = false;
                proc_blocks.clear();
                pending_proc_stmt = false;
                proc_if_depth = 0;
                awaiting_else = false;
                in_subroutine = false;
            }
            Some(SvScopeEvent::Open(SvScopeKind::Package)) => {
                unit_stack.push(Unit::Package);
                in_header = false;
            }
            Some(SvScopeEvent::Close(SvScopeKind::Package)) => {
                unit_stack.pop();
                proc_blocks.clear();
                pending_proc_stmt = false;
                proc_if_depth = 0;
                awaiting_else = false;
                in_subroutine = false;
            }
            Some(SvScopeEvent::Open(SvScopeKind::Class)) => {
                unit_stack.push(Unit::Class);
                in_header = false;
            }
            Some(SvScopeEvent::Close(SvScopeKind::Class)) => {
                unit_stack.pop();
                proc_blocks.clear();
                pending_proc_stmt = false;
                proc_if_depth = 0;
                awaiting_else = false;
                in_subroutine = false;
            }
            Some(SvScopeEvent::Open(SvScopeKind::Paren)) => {
                if in_header {
                    header_paren_depth += 1;
                }
            }
            Some(SvScopeEvent::Close(SvScopeKind::Paren)) => {
                if in_header {
                    header_paren_depth = header_paren_depth.saturating_sub(1);
                }
            }
            Some(SvScopeEvent::Open(SvScopeKind::Function | SvScopeKind::Task)) => {
                in_subroutine = true;
            }
            Some(SvScopeEvent::Close(SvScopeKind::Function | SvScopeKind::Task)) => {
                in_subroutine = false;
            }
            Some(SvScopeEvent::Open(SvScopeKind::Begin)) => {
                if pending_proc_stmt || !proc_blocks.is_empty() || in_subroutine {
                    proc_blocks.push(ProcBlock::Begin);
                    pending_proc_stmt = false;
                }
            }
            Some(SvScopeEvent::Close(SvScopeKind::Begin)) => {
                if proc_blocks.last() == Some(&ProcBlock::Begin) {
                    proc_blocks.pop();
                    if proc_blocks.is_empty() && proc_if_depth > 0 {
                        awaiting_else = true;
                    }
                }
            }
            Some(SvScopeEvent::Open(SvScopeKind::Case))
                if pending_proc_stmt || !proc_blocks.is_empty() || in_subroutine =>
            {
                proc_blocks.push(ProcBlock::Case);
                pending_proc_stmt = false;
            }
            Some(SvScopeEvent::Close(SvScopeKind::Case))
                if proc_blocks.last() == Some(&ProcBlock::Case) =>
            {
                proc_blocks.pop();
                if proc_blocks.is_empty() && proc_if_depth > 0 {
                    awaiting_else = true;
                }
            }
            Some(SvScopeEvent::Open(SvScopeKind::Fork))
                if pending_proc_stmt || !proc_blocks.is_empty() || in_subroutine =>
            {
                proc_blocks.push(ProcBlock::Fork);
                pending_proc_stmt = false;
            }
            Some(SvScopeEvent::Close(SvScopeKind::Fork))
                if proc_blocks.last() == Some(&ProcBlock::Fork) =>
            {
                proc_blocks.pop();
                if proc_blocks.is_empty() && proc_if_depth > 0 {
                    awaiting_else = true;
                }
            }
            _ => match tok.kind {
                SyntaxKind::SEMICOLON => {
                    if in_header && header_paren_depth == 0 {
                        in_header = false;
                    }
                    if pending_proc_stmt && proc_blocks.is_empty() && scanner.paren_depth() == 0 {
                        pending_proc_stmt = false;
                        if proc_if_depth > 0 {
                            awaiting_else = true;
                        }
                    }
                }
                SyntaxKind::ALWAYS_KW
                | SyntaxKind::ALWAYS_COMB_KW
                | SyntaxKind::ALWAYS_FF_KW
                | SyntaxKind::ALWAYS_LATCH_KW
                | SyntaxKind::INITIAL_KW
                | SyntaxKind::FINAL_KW => {
                    pending_proc_stmt = true;
                    proc_if_depth = 0;
                    awaiting_else = false;
                }
                SyntaxKind::IF_KW if pending_proc_stmt && proc_blocks.is_empty() => {
                    proc_if_depth += 1;
                }
                SyntaxKind::ELSE_KW if awaiting_else => {
                    awaiting_else = false;
                    proc_if_depth = proc_if_depth.saturating_sub(1);
                    pending_proc_stmt = true;
                }
                _ => {}
            },
        }
    }

    let in_proc_block = !proc_blocks.is_empty();
    match unit_stack.last().copied() {
        None => SyntacticContext::TopLevel,
        Some(Unit::Package) => {
            if in_subroutine || in_proc_block {
                SyntacticContext::Procedural
            } else {
                SyntacticContext::PackageBody
            }
        }
        Some(Unit::Interface) => {
            if in_header {
                SyntacticContext::PortOrParamHeader
            } else if in_subroutine || in_proc_block || pending_proc_stmt {
                SyntacticContext::Procedural
            } else {
                SyntacticContext::InterfaceBody
            }
        }
        Some(Unit::Class) => SyntacticContext::Procedural,
        Some(Unit::Module) => {
            if in_header {
                SyntacticContext::PortOrParamHeader
            } else if in_subroutine || in_proc_block || pending_proc_stmt {
                SyntacticContext::Procedural
            } else {
                let stmt_start = scanner.paren_depth() == 0
                    && matches!(
                        sig_before.last().map(|t| t.kind),
                        Some(
                            SyntaxKind::SEMICOLON
                                | SyntaxKind::GENERATE_KW
                                | SyntaxKind::ENDGENERATE_KW
                                | SyntaxKind::BEGIN_KW
                                | SyntaxKind::END_KW
                                | SyntaxKind::ENDFUNCTION_KW
                                | SyntaxKind::ENDTASK_KW
                                | SyntaxKind::ENDCASE_KW
                        )
                    );
                if stmt_start {
                    SyntacticContext::ModuleStmtStart
                } else {
                    SyntacticContext::ModuleBody
                }
            }
        }
    }
}
