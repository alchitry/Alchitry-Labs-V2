use std::collections::{BTreeMap, HashMap, HashSet};

use astli::syntax::{
    SyntaxKind,
    ast::{self, AstNode},
    tokenize,
};

use crate::syntax_util::clean_text;

use super::SvWaveformEnum;

/// Infers `localparam`/`parameter` FSM state tables for non-enum signals by inspecting
/// `case`, `==`/`!=`, and `=`/`<=` usages within `module`.
pub(super) fn infer_localparam_fsm_usage(
    module: &ast::ModuleDecl,
    known_signals: &HashSet<String>,
    declared_module_params: &HashMap<String, u64>,
    local_params: &HashMap<String, u64>,
    pkg_params: &HashMap<(String, String), u64>,
    fsm_map: &mut BTreeMap<String, SvWaveformEnum>,
) {
    if local_params.is_empty() && pkg_params.is_empty() {
        return;
    }
    // Track per-signal matched constant `(value, label)` pairs and whether any came from a `case`.
    let mut hits: HashMap<String, (BTreeMap<u64, String>, bool)> = HashMap::new();

    let lookup_const = |text: &str| -> Option<(u64, String)> {
        let trimmed = text.trim();
        if let Some((pkg, sym)) = trimmed.split_once("::") {
            let pkg = clean_text(pkg.trim());
            let sym = clean_text(sym.trim());
            let &val = pkg_params.get(&(pkg, sym.clone()))?;
            return Some((val, sym));
        }
        let name = clean_text(trimmed);
        if name.is_empty() || known_signals.contains(&name) {
            return None;
        }
        let &val = declared_module_params
            .get(&name)
            .or_else(|| local_params.get(&name))?;
        Some((val, name))
    };

    let mut record = |sig: &str, val: u64, label: String, from_case: bool| {
        if fsm_map.contains_key(sig) || !known_signals.contains(sig) {
            return;
        }
        if !from_case && is_generic_non_fsm_param(&label) {
            return;
        }
        let entry = hits.entry(sig.to_owned()).or_default();
        entry.0.entry(val).or_insert(label);
        entry.1 |= from_case;
    };

    // 1. Scan `case` / `casez` / `casex` statements (`case (state) S_IDLE: ...`).
    for case_stmt in module
        .syntax()
        .descendants()
        .filter_map(ast::CaseStmt::cast)
    {
        let Some(paren) = case_stmt.paren_expr() else {
            continue;
        };
        let Some(sig_name) = simple_ident_in_parens(&paren.syntax().text().to_string()) else {
            continue;
        };
        if !known_signals.contains(&sig_name) {
            continue;
        }
        for case_item in case_stmt.case_items() {
            for expr in case_item.exprs() {
                let expr_text = expr.syntax().text().to_string();
                if let Some((val, label)) = lookup_const(&expr_text) {
                    record(&sig_name, val, label, true);
                }
            }
        }
    }

    // 2. Scan comparisons (`state == S_IDLE`, `S_IDLE == state`, `state != S_RUN`) and
    //    assignments (`state <= S_NEXT`, `next_state = S_RUN`) via token stream over module body.
    let body_text = module.syntax().text().to_string();
    let sig: Vec<_> = tokenize(&body_text)
        .into_iter()
        .filter(|tok| !tok.kind.is_trivia() && tok.kind != SyntaxKind::EOF)
        .collect();
    for i in 0..sig.len() {
        match sig[i].kind {
            SyntaxKind::EQ_EQ
            | SyntaxKind::BANG_EQ
            | SyntaxKind::EQ_EQ_EQ
            | SyntaxKind::BANG_EQ_EQ => {
                let lhs = simple_ident_before(&sig, i, &body_text);
                let rhs = ident_or_pkg_after(&sig, i, &body_text);
                if let (Some(l), Some(r)) = (lhs, rhs) {
                    if known_signals.contains(&l)
                        && let Some((val, label)) = lookup_const(&r)
                    {
                        record(&l, val, label, false);
                    } else if known_signals.contains(&r)
                        && let Some((val, label)) = lookup_const(&l)
                    {
                        record(&r, val, label, false);
                    }
                }
            }
            SyntaxKind::LT_EQ | SyntaxKind::EQ => {
                // Skip `parameter`/`localparam` initializer `=` and relational `<=` inside `if (...)`
                // by ensuring the RHS is a standalone constant followed by `;`.
                if let Some(lhs) = simple_ident_before(&sig, i, &body_text)
                    && known_signals.contains(&lhs)
                    && let Some((rhs, next_idx)) = ident_or_pkg_after_with_end(&sig, i, &body_text)
                    && sig
                        .get(next_idx)
                        .is_some_and(|t| t.kind == SyntaxKind::SEMICOLON)
                    && let Some((val, label)) = lookup_const(&rhs)
                {
                    record(&lhs, val, label, false);
                }
            }
            _ => {}
        }
    }

    for (sig_name, (states_map, from_case)) in hits {
        if states_map.len() < 2 {
            continue;
        }
        // Without a `case` statement, require at least 2 distinct constants where not all values
        // are just trivial 0/1 boolean flags unless the constant names look state-like.
        if !from_case
            && states_map.len() == 2
            && states_map.contains_key(&0)
            && states_map.contains_key(&1)
            && states_map
                .values()
                .all(|label| !looks_like_state_name(label))
        {
            continue;
        }
        let states: Vec<(u64, String)> = states_map.into_iter().collect();
        fsm_map.insert(
            sig_name.clone(),
            SvWaveformEnum {
                name: format!("{sig_name} states"),
                states,
            },
        );
    }
}

fn is_generic_non_fsm_param(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "WIDTH"
            | "DEPTH"
            | "SIZE"
            | "COUNT"
            | "MAX"
            | "MIN"
            | "LEN"
            | "LENGTH"
            | "BITS"
            | "DATA_WIDTH"
            | "ADDR_WIDTH"
            | "CLK_FREQ"
            | "BAUD"
            | "DIV"
            | "N"
            | "W"
            | "M"
    )
}

fn looks_like_state_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.starts_with("S_")
        || upper.starts_with("ST_")
        || upper.starts_with("STATE_")
        || upper.contains("IDLE")
        || upper.contains("WAIT")
        || upper.contains("RUN")
        || upper.contains("DONE")
        || upper.contains("BUSY")
        || upper.contains("START")
        || upper.contains("STOP")
        || upper.contains("INIT")
}

fn simple_ident_in_parens(text: &str) -> Option<String> {
    let trimmed = text.trim().strip_prefix('(')?.strip_suffix(')')?.trim();
    let sig: Vec<_> = tokenize(trimmed)
        .into_iter()
        .filter(|tok| !tok.kind.is_trivia() && tok.kind != SyntaxKind::EOF)
        .collect();
    if sig.len() == 1 && matches!(sig[0].kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
        Some(clean_text(sig[0].text(trimmed)))
    } else {
        None
    }
}

fn simple_ident_before(
    sig: &[astli::syntax::Token],
    op_idx: usize,
    source: &str,
) -> Option<String> {
    if op_idx == 0 {
        return None;
    }
    let prev = sig[op_idx - 1];
    if !matches!(prev.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
        return None;
    }
    // Reject member/scope/indexed expressions (`a.b == C`, `a[0] == C`).
    if op_idx >= 2
        && matches!(
            sig[op_idx - 2].kind,
            SyntaxKind::DOT | SyntaxKind::COLON_COLON | SyntaxKind::R_BRACK
        )
    {
        return None;
    }
    Some(clean_text(prev.text(source)))
}

fn ident_or_pkg_after(sig: &[astli::syntax::Token], op_idx: usize, source: &str) -> Option<String> {
    ident_or_pkg_after_with_end(sig, op_idx, source).map(|(name, _)| name)
}

fn ident_or_pkg_after_with_end(
    sig: &[astli::syntax::Token],
    op_idx: usize,
    source: &str,
) -> Option<(String, usize)> {
    let first = *sig.get(op_idx + 1)?;
    if !matches!(first.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
        return None;
    }
    if sig
        .get(op_idx + 2)
        .is_some_and(|t| t.kind == SyntaxKind::COLON_COLON)
    {
        let rhs = *sig.get(op_idx + 3)?;
        if !matches!(rhs.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
            return None;
        }
        if sig.get(op_idx + 4).is_some_and(|t| {
            matches!(
                t.kind,
                SyntaxKind::DOT | SyntaxKind::L_BRACK | SyntaxKind::L_PAREN
            )
        }) {
            return None;
        }
        return Some((
            format!(
                "{}::{}",
                clean_text(first.text(source)),
                clean_text(rhs.text(source))
            ),
            op_idx + 4,
        ));
    }
    if sig.get(op_idx + 2).is_some_and(|t| {
        matches!(
            t.kind,
            SyntaxKind::DOT | SyntaxKind::L_BRACK | SyntaxKind::L_PAREN
        )
    }) {
        return None;
    }
    Some((clean_text(first.text(source)), op_idx + 2))
}
