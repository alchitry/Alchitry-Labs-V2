use crate::{
    SyntaxKind,
    parser::{Marker, Parser, TokenSet},
};

use super::{always, expr, items, stats, types};

const HLS_RECOVERY: TokenSet = TokenSet::new(&[
    SyntaxKind::NEWLINE,
    SyntaxKind::SEMICOLON,
    SyntaxKind::R_BRACE,
    SyntaxKind::MODULE_KW,
    SyntaxKind::GLOBAL_KW,
    SyntaxKind::TESTBENCH_KW,
    SyntaxKind::CONST_KW,
    SyntaxKind::SIG_KW,
    SyntaxKind::SIGNED_KW,
    SyntaxKind::ENUM_KW,
    SyntaxKind::STRUCT_KW,
    SyntaxKind::IF_KW,
    SyntaxKind::CASE_KW,
    SyntaxKind::REPEAT_KW,
    SyntaxKind::FUNCTION_ID,
    SyntaxKind::TYPE_ID,
    SyntaxKind::CONST_ID,
    SyntaxKind::SPACE_ID,
]);

pub(crate) fn at_attribute(parser: &Parser<'_>) -> bool {
    parser.at(SyntaxKind::HASH) && parser.nth(1) == Some(SyntaxKind::L_BRACKET)
}

pub(crate) fn hls_module(parser: &mut Parser<'_>) {
    let marker = parser.start();
    while at_attribute(parser) {
        attribute(parser);
        parser.eat_nls();
    }
    parser.expect_contextual_kw("hls", SyntaxKind::HLS_KW);
    parser.eat_nls();
    if !parser.eat(SyntaxKind::MODULE_KW)
        && !parser.eat_contextual_kw("pipeline", SyntaxKind::PIPELINE_KW)
    {
        parser.error("expected 'module' or 'pipeline'", parser.current_range());
    }
    parser.eat_nls();
    types::name(parser);
    parser.eat_nls();
    if parser.at(SyntaxKind::HASH_PAREN) {
        items::param_list(parser);
        parser.eat_nls();
    }
    hls_port_list(parser);
    parser.eat_nls();
    hls_body(parser);
    marker.complete(parser, SyntaxKind::HLS_MODULE);
}

pub(crate) fn attribute(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::HASH);
    parser.expect(SyntaxKind::L_BRACKET);
    parser.eat_nls();
    types::name(parser);
    parser.eat_nls();
    if parser.eat(SyntaxKind::L_PAREN) {
        parser.eat_nls();
        while !parser.at_eof() && !parser.at(SyntaxKind::R_PAREN) {
            let before = parser.position();
            attr_arg(parser);
            if parser.at_skip_nls(SyntaxKind::R_PAREN) {
                parser.eat_nls();
                break;
            }
            if !parser.at_skip_nls(SyntaxKind::COMMA) {
                break;
            }
            parser.eat_nls();
            parser.eat(SyntaxKind::COMMA);
            parser.eat_nls();
            if parser.at(SyntaxKind::R_PAREN) || parser.position() == before {
                break;
            }
        }
        parser.expect_close(SyntaxKind::R_PAREN, TokenSet::new(&[SyntaxKind::R_BRACKET]));
        parser.eat_nls();
    }
    parser.expect_close(SyntaxKind::R_BRACKET, TokenSet::default());
    marker.complete(parser, SyntaxKind::ATTRIBUTE);
}

fn attr_arg(parser: &mut Parser<'_>) {
    let marker = parser.start();
    if matches!(
        parser.nth(0),
        Some(SyntaxKind::TYPE_ID | SyntaxKind::CONST_ID | SyntaxKind::SPACE_ID)
    ) && parser.nth_skip_nls(1) == Some(SyntaxKind::EQ)
    {
        types::name(parser);
        parser.eat_nls();
        parser.expect(SyntaxKind::EQ);
        parser.eat_nls();
    }
    expr::expr(parser);
    marker.complete(parser, SyntaxKind::ATTR_ARG);
}

fn hls_port_list(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::L_PAREN);
    parser.eat_nls();
    while !parser.at_eof() && !parser.at(SyntaxKind::R_PAREN) && !parser.at_ts(items::ITEM_RECOVERY)
    {
        let before = parser.position();
        hls_port_dec(parser);
        parser.eat_nls();
        if !parser.eat(SyntaxKind::COMMA) {
            break;
        }
        parser.eat_nls();
        if parser.position() == before || parser.at(SyntaxKind::R_PAREN) {
            break;
        }
    }
    parser.expect_close(SyntaxKind::R_PAREN, TokenSet::new(&[SyntaxKind::L_BRACE]));
    marker.complete(parser, SyntaxKind::PORT_LIST);
}

fn hls_port_dec(parser: &mut Parser<'_>) {
    let marker = parser.start();
    if parser.eat(SyntaxKind::SIGNED_KW) {
        parser.eat_nls();
    }
    if types::fixed_type_follows(parser) {
        types::fixed_type(parser);
        parser.eat_nls();
    } else if types::float_type_follows(parser) {
        types::float_type(parser);
        parser.eat_nls();
    }
    if parser.at_contextual_kw("stream")
        && matches!(
            parser.nth_skip_nls(1),
            Some(SyntaxKind::INPUT_KW | SyntaxKind::OUTPUT_KW)
        )
    {
        parser.bump_remap(SyntaxKind::STREAM_KW);
        parser.eat_nls();
    }
    hls_port_direction(parser);
    parser.eat_nls();
    types::name(parser);
    types::signal_width(parser);
    marker.complete(parser, SyntaxKind::PORT_DEC);
}

fn hls_port_direction(parser: &mut Parser<'_>) {
    let marker = parser.start();
    match parser.nth(0) {
        Some(SyntaxKind::INPUT_KW | SyntaxKind::OUTPUT_KW | SyntaxKind::INOUT_KW) => {
            parser.bump();
        }
        Some(SyntaxKind::TYPE_ID) if parser.at_contextual_kw("mem") => {
            parser.bump_remap(SyntaxKind::MEM_KW);
        }
        _ => {
            parser.expect(SyntaxKind::INPUT_KW);
        }
    }
    marker.complete(parser, SyntaxKind::PORT_DIRECTION);
}

fn hls_body(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::L_BRACE);
    while !parser.at_eof()
        && !parser.at(SyntaxKind::R_BRACE)
        && !matches!(
            parser.nth(0),
            Some(SyntaxKind::MODULE_KW | SyntaxKind::GLOBAL_KW | SyntaxKind::TESTBENCH_KW)
        )
        && !(parser.at_contextual_kw("hls")
            && (parser.nth_skip_nls(1) == Some(SyntaxKind::MODULE_KW)
                || parser.nth_skip_nls_is_contextual_kw(1, "pipeline")))
    {
        let before = parser.position();
        if parser.eat(SyntaxKind::NEWLINE) {
            parser.assert_progress(before);
            continue;
        }
        hls_stat(parser);
        if parser.position() == before && !parser.at_eof() && !parser.at(SyntaxKind::R_BRACE) {
            parser.recover_balanced("expected HLS statement", HLS_RECOVERY, true);
            if parser.position() == before && !parser.at_eof() {
                parser.bump();
            }
        }
        parser.assert_progress(before);
    }
    parser.expect(SyntaxKind::R_BRACE);
    marker.complete(parser, SyntaxKind::HLS_BODY);
}

fn hls_block(parser: &mut Parser<'_>) {
    let marker = parser.start();
    if parser.eat(SyntaxKind::L_BRACE) {
        while !parser.at_eof() && !parser.at(SyntaxKind::R_BRACE) {
            let before = parser.position();
            if parser.eat(SyntaxKind::NEWLINE) {
                parser.assert_progress(before);
                continue;
            }
            hls_stat(parser);
            if parser.position() == before && !parser.at(SyntaxKind::R_BRACE) {
                parser.recover_balanced("expected HLS statement", HLS_RECOVERY, true);
                if parser.position() == before && !parser.at_eof() {
                    parser.bump();
                }
            }
            parser.assert_progress(before);
        }
        parser.expect(SyntaxKind::R_BRACE);
    } else {
        hls_stat(parser);
    }
    marker.complete(parser, SyntaxKind::BLOCK);
}

fn hls_stat(parser: &mut Parser<'_>) {
    if at_attribute(parser) {
        attributed_hls_stat(parser);
        return;
    }

    match parser.nth(0) {
        Some(SyntaxKind::CONST_KW) => stats::const_dec(parser),
        Some(SyntaxKind::ENUM_KW) => stats::enum_dec(parser),
        Some(SyntaxKind::STRUCT_KW) => stats::struct_dec(parser),
        Some(SyntaxKind::SIG_KW) => hls_sig_dec(parser),
        Some(SyntaxKind::SIGNED_KW) => qualified_decl(parser),
        Some(SyntaxKind::IF_KW) => hls_if_stat(parser),
        Some(SyntaxKind::CASE_KW) => hls_case_stat(parser),
        Some(SyntaxKind::REPEAT_KW) => hls_repeat_stat(parser),
        Some(SyntaxKind::L_BRACE) => hls_block(parser),
        Some(SyntaxKind::FUNCTION_ID) => always::function_stat(parser),
        Some(SyntaxKind::TYPE_ID)
            if types::fixed_type_follows(parser) || types::float_type_follows(parser) =>
        {
            qualified_decl(parser)
        }
        Some(SyntaxKind::TYPE_ID) if parser.at_contextual_kw("var") => var_dec(parser),
        Some(SyntaxKind::TYPE_ID) if parser.at_contextual_kw("mem") => mem_dec(parser),
        Some(SyntaxKind::TYPE_ID)
            if parser.at_contextual_kw("par")
                && parser.nth_skip_nls(1) == Some(SyntaxKind::L_BRACE) =>
        {
            par_stat(parser)
        }
        Some(SyntaxKind::TYPE_ID)
            if parser.at_contextual_kw("while")
                && parser.nth_skip_nls(1) == Some(SyntaxKind::L_PAREN) =>
        {
            while_stat(parser, None)
        }
        Some(SyntaxKind::TYPE_ID)
            if parser.at_contextual_kw("for")
                && parser.nth_skip_nls(1) == Some(SyntaxKind::L_PAREN) =>
        {
            for_stat(parser, None)
        }
        Some(SyntaxKind::TYPE_ID)
            if parser.at_contextual_kw("pipeline")
                && parser.nth_skip_nls_is_contextual_kw(1, "for") =>
        {
            for_stat(parser, None)
        }
        Some(SyntaxKind::TYPE_ID | SyntaxKind::CONST_ID | SyntaxKind::SPACE_ID) => {
            if parser.nth(1) == Some(SyntaxKind::L_PAREN) {
                call_stat(parser);
            } else if matches!(
                parser.nth(1),
                Some(SyntaxKind::TYPE_ID | SyntaxKind::CONST_ID | SyntaxKind::SPACE_ID)
            ) {
                stats::module_inst(parser);
            } else {
                always::assign_stat(parser);
            }
        }
        _ => parser.recover_balanced("unexpected HLS statement", HLS_RECOVERY, true),
    }
}

fn attributed_hls_stat(parser: &mut Parser<'_>) {
    let marker = parser.start();
    while at_attribute(parser) {
        attribute(parser);
        parser.eat_nls();
    }
    if (parser.at_contextual_kw("for") && parser.nth_skip_nls(1) == Some(SyntaxKind::L_PAREN))
        || (parser.at_contextual_kw("pipeline") && parser.nth_skip_nls_is_contextual_kw(1, "for"))
    {
        for_stat(parser, Some(marker));
    } else if parser.at_contextual_kw("while")
        && parser.nth_skip_nls(1) == Some(SyntaxKind::L_PAREN)
    {
        while_stat(parser, Some(marker));
    } else {
        parser.error(
            "attributes on statements are only supported before 'for', 'pipeline for', or 'while'",
            parser.current_range(),
        );
        marker.complete(parser, SyntaxKind::ERROR);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeclKind {
    Sig,
    Var,
    Mem,
}

/// Peeks past optional `signed` and optional `fixed<INT, FRAC>` / `float32` /
/// `float16` / `bfloat16` qualifiers to determine whether the declaration is
/// `sig`, `var`, or `mem`.
fn peek_decl_kind(parser: &Parser<'_>) -> DeclKind {
    let mut index = 0usize;
    if parser.nth_skip_nls(index) == Some(SyntaxKind::SIGNED_KW) {
        index += 1;
    }
    if parser.nth_skip_nls_is_contextual_kw(index, "fixed")
        && parser.nth_skip_nls(index + 1) == Some(SyntaxKind::LT)
    {
        index += 2;
        let mut angle_depth = 1usize;
        let mut paren_depth = 0usize;
        while let Some(kind) = parser.nth_skip_nls(index) {
            index += 1;
            match kind {
                SyntaxKind::L_PAREN | SyntaxKind::L_BRACKET => paren_depth += 1,
                SyntaxKind::R_PAREN | SyntaxKind::R_BRACKET => {
                    paren_depth = paren_depth.saturating_sub(1);
                }
                SyntaxKind::LT if paren_depth == 0 => angle_depth += 1,
                SyntaxKind::GT if paren_depth == 0 => {
                    angle_depth -= 1;
                    if angle_depth == 0 {
                        break;
                    }
                }
                SyntaxKind::SEMICOLON | SyntaxKind::L_BRACE | SyntaxKind::R_BRACE => break,
                _ => {}
            }
        }
    } else if parser.nth_skip_nls_is_contextual_kw(index, "float32")
        || parser.nth_skip_nls_is_contextual_kw(index, "float16")
        || parser.nth_skip_nls_is_contextual_kw(index, "bfloat16")
    {
        index += 1;
    }
    if parser.nth_skip_nls_is_contextual_kw(index, "var") {
        DeclKind::Var
    } else if parser.nth_skip_nls_is_contextual_kw(index, "mem") {
        DeclKind::Mem
    } else {
        DeclKind::Sig
    }
}

fn qualified_decl(parser: &mut Parser<'_>) {
    match peek_decl_kind(parser) {
        DeclKind::Var => var_dec(parser),
        DeclKind::Mem => mem_dec(parser),
        DeclKind::Sig => hls_sig_dec(parser),
    }
}

fn hls_sig_dec(parser: &mut Parser<'_>) {
    let marker = parser.start();
    if parser.eat(SyntaxKind::SIGNED_KW) {
        parser.eat_nls();
    }
    if types::fixed_type_follows(parser) {
        types::fixed_type(parser);
        parser.eat_nls();
    } else if types::float_type_follows(parser) {
        types::float_type(parser);
        parser.eat_nls();
    }
    parser.expect(SyntaxKind::SIG_KW);
    parser.eat_nls();
    types::name(parser);
    types::signal_width(parser);
    if parser.at_skip_nls(SyntaxKind::EQ) {
        parser.eat_nls();
        parser.expect(SyntaxKind::EQ);
        parser.eat_nls();
        expr::expr(parser);
    }
    stats::semi(parser);
    marker.complete(parser, SyntaxKind::SIG_DEC);
}

fn var_dec(parser: &mut Parser<'_>) {
    let marker = parser.start();
    if parser.eat(SyntaxKind::SIGNED_KW) {
        parser.eat_nls();
    }
    if types::fixed_type_follows(parser) {
        types::fixed_type(parser);
        parser.eat_nls();
    } else if types::float_type_follows(parser) {
        types::float_type(parser);
        parser.eat_nls();
    }
    parser.expect_contextual_kw("var", SyntaxKind::VAR_KW);
    parser.eat_nls();
    types::name(parser);
    types::signal_width(parser);
    if parser.at_skip_nls(SyntaxKind::EQ) {
        parser.eat_nls();
        parser.expect(SyntaxKind::EQ);
        parser.eat_nls();
        expr::expr(parser);
    }
    stats::semi(parser);
    marker.complete(parser, SyntaxKind::VAR_DEC);
}

fn mem_dec(parser: &mut Parser<'_>) {
    let marker = parser.start();
    if parser.eat(SyntaxKind::SIGNED_KW) {
        parser.eat_nls();
    }
    if types::fixed_type_follows(parser) {
        types::fixed_type(parser);
        parser.eat_nls();
    } else if types::float_type_follows(parser) {
        types::float_type(parser);
        parser.eat_nls();
    }
    parser.expect_contextual_kw("mem", SyntaxKind::MEM_KW);
    parser.eat_nls();
    types::name(parser);
    types::signal_width(parser);
    if parser.at_skip_nls(SyntaxKind::EQ) {
        parser.eat_nls();
        parser.expect(SyntaxKind::EQ);
        parser.eat_nls();
        expr::expr(parser);
    }
    stats::semi(parser);
    marker.complete(parser, SyntaxKind::MEM_DEC);
}

fn par_stat(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect_contextual_kw("par", SyntaxKind::PAR_KW);
    parser.eat_nls();
    hls_block(parser);
    marker.complete(parser, SyntaxKind::PAR_STAT);
}

fn while_stat(parser: &mut Parser<'_>, existing_marker: Option<Marker>) {
    let marker = existing_marker.unwrap_or_else(|| parser.start());
    parser.expect_contextual_kw("while", SyntaxKind::WHILE_KW);
    parser.eat_nls();
    parser.expect(SyntaxKind::L_PAREN);
    parser.eat_nls();
    expr::expr(parser);
    parser.eat_nls_before(SyntaxKind::R_PAREN);
    parser.expect_close(SyntaxKind::R_PAREN, TokenSet::new(&[SyntaxKind::L_BRACE]));
    parser.eat_nls();
    hls_block(parser);
    marker.complete(parser, SyntaxKind::WHILE_STAT);
}

fn for_stat(parser: &mut Parser<'_>, existing_marker: Option<Marker>) {
    let marker = existing_marker.unwrap_or_else(|| parser.start());
    if parser.eat_contextual_kw("pipeline", SyntaxKind::PIPELINE_KW) {
        parser.eat_nls();
    }
    parser.expect_contextual_kw("for", SyntaxKind::FOR_KW);
    parser.eat_nls();
    parser.expect(SyntaxKind::L_PAREN);
    parser.eat_nls();
    while !parser.at_eof() && !parser.at(SyntaxKind::R_PAREN) {
        let before = parser.position();
        expr::expr(parser);
        if parser.at_skip_nls(SyntaxKind::R_PAREN) {
            parser.eat_nls();
            break;
        }
        if !parser.at_skip_nls(SyntaxKind::COMMA) {
            break;
        }
        parser.eat_nls();
        parser.eat(SyntaxKind::COMMA);
        parser.eat_nls();
        if parser.at(SyntaxKind::R_PAREN) || parser.position() == before {
            break;
        }
    }
    parser.expect_close(SyntaxKind::R_PAREN, TokenSet::new(&[SyntaxKind::L_BRACE]));
    parser.eat_nls();
    hls_block(parser);
    marker.complete(parser, SyntaxKind::FOR_STAT);
}

fn call_stat(parser: &mut Parser<'_>) {
    let marker = parser.start();
    expr::call_expr(parser);
    stats::semi(parser);
    marker.complete(parser, SyntaxKind::CALL_STAT);
}

fn hls_if_stat(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::IF_KW);
    parser.eat_nls();
    parser.expect(SyntaxKind::L_PAREN);
    parser.eat_nls();
    expr::expr(parser);
    parser.eat_nls_before(SyntaxKind::R_PAREN);
    parser.expect_close(SyntaxKind::R_PAREN, TokenSet::new(&[SyntaxKind::L_BRACE]));
    parser.eat_nls();
    hls_block(parser);
    if parser.at_skip_nls(SyntaxKind::ELSE_KW) {
        parser.eat_nls();
        hls_else_stat(parser);
    }
    marker.complete(parser, SyntaxKind::IF_STAT);
}

fn hls_else_stat(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::ELSE_KW);
    parser.eat_nls();
    hls_block(parser);
    marker.complete(parser, SyntaxKind::ELSE_STAT);
}

fn hls_repeat_stat(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::REPEAT_KW);
    parser.eat_nls();
    parser.expect(SyntaxKind::L_PAREN);
    parser.eat_nls();
    while !parser.at_eof() && !parser.at(SyntaxKind::R_PAREN) {
        let before = parser.position();
        expr::expr(parser);
        if parser.at_skip_nls(SyntaxKind::R_PAREN) {
            parser.eat_nls();
            break;
        }
        if !parser.at_skip_nls(SyntaxKind::COMMA) {
            break;
        }
        parser.eat_nls();
        parser.eat(SyntaxKind::COMMA);
        parser.eat_nls();
        if parser.at(SyntaxKind::R_PAREN) || parser.position() == before {
            break;
        }
    }
    parser.expect_close(SyntaxKind::R_PAREN, TokenSet::new(&[SyntaxKind::L_BRACE]));
    parser.eat_nls();
    hls_block(parser);
    marker.complete(parser, SyntaxKind::REPEAT_STAT);
}

fn hls_case_stat(parser: &mut Parser<'_>) {
    let marker = parser.start();
    parser.expect(SyntaxKind::CASE_KW);
    parser.eat_nls();
    parser.expect(SyntaxKind::L_PAREN);
    parser.eat_nls();
    expr::expr(parser);
    parser.eat_nls_before(SyntaxKind::R_PAREN);
    parser.expect_close(SyntaxKind::R_PAREN, TokenSet::new(&[SyntaxKind::L_BRACE]));
    parser.eat_nls();
    parser.expect(SyntaxKind::L_BRACE);
    parser.eat_nls();
    while !parser.at_eof() && !parser.at(SyntaxKind::R_BRACE) {
        let before = parser.position();
        hls_case_elem(parser);
        parser.eat_nls();
        if parser.position() == before {
            parser.recover_balanced("expected case element", HLS_RECOVERY, true);
            if parser.position() == before && !parser.at_eof() {
                parser.bump();
            }
        }
        parser.assert_progress(before);
    }
    parser.expect(SyntaxKind::R_BRACE);
    marker.complete(parser, SyntaxKind::CASE_STAT);
}

fn hls_case_elem(parser: &mut Parser<'_>) {
    let marker = parser.start();
    if !parser.eat(SyntaxKind::DEFAULT_KW) {
        expr::expr(parser);
    }
    parser.expect(SyntaxKind::COLON);
    hls_case_block(parser);
    marker.complete(parser, SyntaxKind::CASE_ELEM);
}

fn hls_case_block(parser: &mut Parser<'_>) {
    let marker = parser.start();
    while !parser.at_eof() && !parser.at(SyntaxKind::R_BRACE) {
        let before = parser.position();
        if !starts_hls_keyword_stat(parser) && always::case_label_follows(parser) {
            break;
        }
        if parser.eat(SyntaxKind::NEWLINE) {
            parser.assert_progress(before);
            continue;
        }
        if always::case_junk_follows(parser)
            && !always::assignment_follows(parser)
            && parser.nth(1) != Some(SyntaxKind::L_PAREN)
        {
            always::case_junk(parser);
            break;
        }
        let before = parser.position();
        hls_stat(parser);
        if parser.position() == before {
            parser.recover_balanced("expected statement in case block", HLS_RECOVERY, true);
            if parser.position() == before && !parser.at_eof() {
                parser.bump();
            }
        }
        parser.assert_progress(before);
    }
    marker.complete(parser, SyntaxKind::CASE_BLOCK);
}

fn starts_hls_keyword_stat(parser: &Parser<'_>) -> bool {
    at_attribute(parser)
        || matches!(
            parser.nth(0),
            Some(
                SyntaxKind::CONST_KW
                    | SyntaxKind::ENUM_KW
                    | SyntaxKind::STRUCT_KW
                    | SyntaxKind::SIG_KW
                    | SyntaxKind::SIGNED_KW
                    | SyntaxKind::IF_KW
                    | SyntaxKind::CASE_KW
                    | SyntaxKind::REPEAT_KW
                    | SyntaxKind::L_BRACE
            )
        )
        || types::fixed_type_follows(parser)
        || types::float_type_follows(parser)
        || parser.at_contextual_kw("var")
        || parser.at_contextual_kw("mem")
        || (parser.at_contextual_kw("par") && parser.nth_skip_nls(1) == Some(SyntaxKind::L_BRACE))
        || (parser.at_contextual_kw("while") && parser.nth_skip_nls(1) == Some(SyntaxKind::L_PAREN))
        || (parser.at_contextual_kw("for") && parser.nth_skip_nls(1) == Some(SyntaxKind::L_PAREN))
        || (parser.at_contextual_kw("pipeline") && parser.nth_skip_nls_is_contextual_kw(1, "for"))
}
