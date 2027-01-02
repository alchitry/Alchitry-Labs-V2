mod const_eval;
mod fsm_infer;
mod index;

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use alchitry_diagnostics::FileId;
use astli::{
    preproc::{Build, ExpandedToken, Session},
    syntax::{
        SyntaxKind,
        ast::{self, AstNode},
    },
    text::{Origins, clean},
};

use crate::{OverlayReader, SvElaborationSession, SvSource, syntax_util::clean_ident};

pub use index::extract_sv_waveform_index;

use const_eval::eval_sv_const_i128;
use index::collect_param_constants;

/// Decoded SystemVerilog enum or usage-inferred `localparam`/`parameter` FSM state table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvWaveformEnum {
    pub name: String,
    pub states: Vec<(u64, String)>,
}

/// Source declaration site and signedness for a SystemVerilog signal/port/variable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvWaveformDecl {
    pub name: String,
    pub offset: usize,
    pub signed: bool,
}

/// Child module instantiation inside a SystemVerilog module (including generate scopes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvWaveformInstance {
    pub instance_name: String,
    pub module_name: String,
    pub gen_prefix: Vec<String>,
}

/// AST + CTFE-extracted waveform metadata for one SystemVerilog module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvWaveformModuleInfo {
    pub file: FileId,
    pub name: String,
    pub module_offset: usize,
    pub declarations: Vec<SvWaveformDecl>,
    pub instances: Vec<SvWaveformInstance>,
    pub fsm_signals: Vec<(String, SvWaveformEnum)>,
    pub signed_signals: Vec<String>,
}

/// Parameter override extracted from a SystemVerilog module instantiation (`#(.W(16))` or `#(16)`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SvParamOverride {
    Named(String, i128),
    /// `(positional_slot_index, evaluated_value)` preserving slot indices when earlier
    /// positional arguments (such as type parameters or non-constant expressions) are skipped.
    Positional(usize, i128),
}

fn expand_single_file_tokens(
    path: &Path,
    text: &str,
    headers: &[SvSource],
    defines: &[(String, String)],
    include_dirs: &[PathBuf],
) -> (Vec<ExpandedToken>, Origins) {
    let reader = OverlayReader::new(headers.iter());
    let mut build =
        Build::new().include_files(headers.iter().map(|h| h.path.clone()).collect::<Vec<_>>());
    let mut seen_dirs = HashSet::new();
    for dir in include_dirs {
        let cleaned = clean(dir);
        if !cleaned.as_os_str().is_empty() && seen_dirs.insert(cleaned.clone()) {
            build = build.include_dir(cleaned);
        }
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let cleaned = clean(parent);
        if seen_dirs.insert(cleaned.clone()) {
            build = build.include_dir(cleaned);
        }
    }
    for header in headers {
        if let Some(parent) = header.path.parent()
            && !parent.as_os_str().is_empty()
        {
            let cleaned = clean(parent);
            if seen_dirs.insert(cleaned.clone()) {
                build = build.include_dir(cleaned);
            }
        }
    }
    for (name, value) in defines {
        if !name.trim().is_empty() {
            build = build.define(name.clone(), value.clone());
        }
    }
    let mut session = Session::reading(&reader).building(build);
    let src_id = session.add(path.to_path_buf(), text.to_owned());
    let expanded = session.expand(src_id);
    (expanded.tokens, session.into_origins())
}

/// Returns `true` when preprocessed SystemVerilog source text contains an active `$dumpfile`
/// or `$dumpvars` system task call (ignoring comments, string literals, and inactive `` `ifdef ``
/// branches).
pub fn has_dump_calls(text: &str) -> bool {
    has_dump_calls_with_config(Path::new("__tb.sv"), text, &[], &[], &[])
}

/// Like [`has_dump_calls`], preprocessing with the supplied headers, defines, and include dirs.
pub fn has_dump_calls_with_config(
    path: &Path,
    text: &str,
    headers: &[SvSource],
    defines: &[(String, String)],
    include_dirs: &[PathBuf],
) -> bool {
    let (tokens, origins) = expand_single_file_tokens(path, text, headers, defines, include_dirs);
    tokens.into_iter().any(|tok| {
        tok.kind == SyntaxKind::SYSTEM_IDENT
            && matches!(origins.slice(tok.span), "$dumpfile" | "$dumpvars")
    })
}

/// Extracts the static string path argument from the first active `$dumpfile("...")` call in
/// `text`, ignoring comments, non-literal arguments, and inactive `` `ifdef `` branches.
pub fn extract_dumpfile_path(text: &str) -> Option<String> {
    extract_dumpfile_path_with_config(Path::new("__tb.sv"), text, &[], &[], &[])
}

/// Like [`extract_dumpfile_path`], preprocessing with the supplied headers, defines, and
/// include dirs.
pub fn extract_dumpfile_path_with_config(
    path: &Path,
    text: &str,
    headers: &[SvSource],
    defines: &[(String, String)],
    include_dirs: &[PathBuf],
) -> Option<String> {
    let (tokens, origins) = expand_single_file_tokens(path, text, headers, defines, include_dirs);
    let sig: Vec<ExpandedToken> = tokens
        .into_iter()
        .filter(|tok| !tok.kind.is_trivia() && tok.kind != SyntaxKind::EOF)
        .collect();
    for i in 0..sig.len() {
        if sig[i].kind == SyntaxKind::SYSTEM_IDENT
            && origins.slice(sig[i].span) == "$dumpfile"
            && sig
                .get(i + 1)
                .is_some_and(|t| t.kind == SyntaxKind::L_PAREN)
            && let Some(arg) = sig.get(i + 2)
            && arg.kind == SyntaxKind::STRING_LITERAL
            && sig
                .get(i + 3)
                .is_some_and(|t| t.kind == SyntaxKind::R_PAREN)
        {
            let raw = origins.slice(arg.span);
            if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                let unescaped = unescape_sv_string(inner);
                if !unescaped.is_empty() {
                    return Some(unescaped);
                }
            }
        }
    }
    None
}

fn unescape_sv_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Extracts constant integer parameter overrides from an instantiation of `instance_name`
/// inside `top_module` in `text` (evaluating via `astli`'s IEEE-1800 CTFE engine first and
/// falling back to the CST evaluator only if elaboration is unavailable).
pub fn extract_sv_instance_param_overrides(
    bench: &Path,
    text: &str,
    headers: &[SvSource],
    defines: &[(String, String)],
    include_dirs: &[PathBuf],
    top_module: &str,
    instance_name: &str,
) -> Vec<SvParamOverride> {
    let bench_src = SvSource {
        file: FileId(0),
        path: bench.to_path_buf(),
        text: text.to_owned(),
    };
    if let Some(session) = SvElaborationSession::new_with_config(
        std::slice::from_ref(&bench_src),
        headers,
        &[],
        defines,
        include_dirs,
        &[],
    ) && let Some(overrides) = session.instance_param_overrides(top_module, instance_name)
    {
        return overrides;
    }

    extract_sv_instance_param_overrides_fallback(
        &bench_src,
        headers,
        defines,
        include_dirs,
        top_module,
        instance_name,
    )
}

fn extract_sv_instance_param_overrides_fallback(
    bench_src: &SvSource,
    headers: &[SvSource],
    defines: &[(String, String)],
    include_dirs: &[PathBuf],
    top_module: &str,
    instance_name: &str,
) -> Vec<SvParamOverride> {
    let reader = OverlayReader::new(std::iter::once(bench_src).chain(headers.iter()));
    let mut build = Build::new().include_files(
        std::iter::once(bench_src)
            .chain(headers.iter())
            .map(|s| s.path.clone())
            .collect::<Vec<_>>(),
    );
    let mut all_inc = Vec::new();
    for dir in include_dirs {
        let dir = clean(dir);
        if !dir.as_os_str().is_empty() && !all_inc.contains(&dir) {
            all_inc.push(dir);
        }
    }
    for src in std::iter::once(bench_src).chain(headers.iter()) {
        if let Some(parent) = src.path.parent() {
            let parent = clean(parent);
            if !all_inc.contains(&parent) {
                all_inc.push(parent);
            }
        }
    }
    for dir in all_inc {
        build = build.include_dir(dir);
    }
    for (name, val) in defines {
        if !name.trim().is_empty() {
            build = build.define(name.clone(), val.clone());
        }
    }
    let mut session = Session::reading(&reader).building(build);
    let file_id = session.add(bench_src.path.clone(), bench_src.text.clone());
    let expanded = session.expand(file_id);
    let parsed = astli::parse::parse_expanded(&session, &expanded.tokens);
    let Some(file) = ast::SourceFile::cast(parsed.root.clone()) else {
        return Vec::new();
    };

    let mut global_params: HashMap<String, u64> = HashMap::new();
    let mut pkg_params: HashMap<(String, String), u64> = HashMap::new();
    for item in file.items() {
        match item {
            ast::Item::ParamDecl(param) => {
                let _ = collect_param_constants(&param, &mut global_params, &pkg_params);
            }
            ast::Item::PackageDecl(pkg) => {
                let Some(pkg_name) = pkg.name().map(|t| clean_ident(&t)) else {
                    continue;
                };
                if pkg_name.is_empty() {
                    continue;
                }
                let mut local_pkg = global_params.clone();
                for pkg_item in pkg.items() {
                    if let ast::Item::ParamDecl(param) = pkg_item {
                        for (k, v) in collect_param_constants(&param, &mut local_pkg, &pkg_params) {
                            pkg_params.insert((pkg_name.clone(), k), v);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let Some(module) = file.items().find_map(|item| match item {
        ast::Item::ModuleDecl(m) if m.name().is_some_and(|n| clean_ident(&n) == top_module) => {
            Some(m)
        }
        _ => None,
    }) else {
        return Vec::new();
    };

    let mut local_params = global_params;
    for child in module.syntax().children() {
        if child.kind() == SyntaxKind::PARAM_PORT_LIST {
            for decl in child.children().filter_map(ast::ParamDecl::cast) {
                let _ = collect_param_constants(&decl, &mut local_params, &pkg_params);
            }
        }
    }
    for item in module.items() {
        if let ast::Item::ParamDecl(decl) = item {
            let _ = collect_param_constants(&decl, &mut local_params, &pkg_params);
        }
    }

    let Some(inst) = module
        .syntax()
        .descendants()
        .filter_map(ast::Instantiation::cast)
        .find(|inst| {
            inst.instances()
                .any(|i| i.name().is_some_and(|n| clean_ident(&n) == instance_name))
        })
    else {
        return Vec::new();
    };

    let Some(param_list) = inst
        .syntax()
        .children()
        .find(|n| n.kind() == SyntaxKind::ARG_LIST)
    else {
        return Vec::new();
    };

    let mut overrides = Vec::new();
    let mut positional_slot = 0usize;
    for arg in param_list.children().filter_map(ast::Arg::cast) {
        if arg.dot_token().is_some() {
            let Some(name_tok) = arg.name() else {
                continue;
            };
            let formal = clean_ident(&name_tok);
            if formal.is_empty() {
                continue;
            }
            let expr_text = if let Some(expr) = arg.exprs().next() {
                expr.syntax().text().to_string()
            } else if arg
                .syntax()
                .children_with_tokens()
                .any(|e| e.kind() == SyntaxKind::L_PAREN)
            {
                // Explicit empty `.W()` leaves the parameter at its default value.
                continue;
            } else {
                // Implicit `.W` override binds to same-named identifier in enclosing scope.
                formal.clone()
            };
            if let Some(val) = eval_sv_const_i128(&expr_text, &local_params, &pkg_params) {
                overrides.push(SvParamOverride::Named(formal, val));
            }
        } else {
            let slot = positional_slot;
            positional_slot += 1;
            if let Some(expr) = arg.exprs().next() {
                let expr_text = expr.syntax().text().to_string();
                if let Some(val) = eval_sv_const_i128(&expr_text, &local_params, &pkg_params) {
                    overrides.push(SvParamOverride::Positional(slot, val));
                }
            }
        }
    }
    overrides
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use alchitry_diagnostics::FileId;

    use super::{
        SvParamOverride, const_eval::eval_sv_const_expr, extract_dumpfile_path,
        extract_dumpfile_path_with_config, extract_sv_instance_param_overrides,
        extract_sv_waveform_index, has_dump_calls, has_dump_calls_with_config,
    };
    use crate::SvSource;

    #[test]
    fn detects_dump_calls_and_extracts_path_ignoring_comments() {
        let commented = r#"
module tb;
    // $dumpfile("ignored.vcd");
    /* $dumpvars(0, tb); */
    initial $display("$dumpfile(\"also_ignored.vcd\")");
endmodule
"#;
        assert!(!has_dump_calls(commented));
        assert_eq!(extract_dumpfile_path(commented), None);

        let active = r#"
module tb;
    initial begin
        $dumpfile("out/my_wave.fst");
        $dumpvars(0, tb);
    end
endmodule
"#;
        assert!(has_dump_calls(active));
        assert_eq!(
            extract_dumpfile_path(active).as_deref(),
            Some("out/my_wave.fst")
        );
    }

    #[test]
    fn extracts_one_hot_enums_pkg_enums_localparam_fsms_multi_decls_and_signedness() {
        let pkg_src = SvSource {
            file: FileId(1),
            path: PathBuf::from("source/fsm_pkg.sv"),
            text: r#"
package fsm_pkg;
    typedef enum logic [3:0] {
        ST_IDLE = 4'b0001 << 0,
        ST_LOAD = 4'b0001 << 1,
        ST_EXEC = 4'b0001 << 2,
        ST_DONE = 4'b0001 << 3
    } state_t;

    typedef struct packed {
        logic valid;
        logic [7:0] data;
    } pkt_t;

    typedef logic signed [15:0] sample_t;
endpackage
"#
            .to_owned(),
        };
        let mod_src = SvSource {
            file: FileId(2),
            path: PathBuf::from("source/controller.sv"),
            text: r#"
module controller (
    input  logic               clk,
    input  logic signed [7:0]  delta,
    input  fsm_pkg::state_t    ext_st,
    output logic [7:0]         out_a, out_b
);
    import fsm_pkg::*;

    localparam logic [1:0] LP_INIT = 2'd0, LP_BUSY = 2'd1, LP_END = 2'd2;
    logic [1:0] lp_state;
    state_t cur_state, next_state;
    pkt_t cur_pkt;
    sample_t acc_s;
    logic [7:0] x, y, z;
    int loop_cnt;

    sub_mod u0 (.clk(clk)), u1 (.clk(clk));

    generate
        if (1) begin : gen_lane
            logic [3:0] lane_sig;
            worker u_work (.clk(clk));
        end
    endgenerate

    always_ff @(posedge clk) begin
        case (lp_state)
            LP_INIT: lp_state <= LP_BUSY;
            LP_BUSY: lp_state <= LP_END;
            default: lp_state <= LP_INIT;
        endcase
    end
endmodule
"#
            .to_owned(),
        };

        let infos = extract_sv_waveform_index(&[pkg_src, mod_src], &[], &[], &[]);
        let ctrl = infos
            .iter()
            .find(|m| m.name == "controller")
            .expect("controller module");

        // 1. One-hot package enum values + package-qualified table name.
        let (_, cur_enum) = ctrl
            .fsm_signals
            .iter()
            .find(|(s, _)| s == "cur_state")
            .expect("cur_state enum");
        assert_eq!(cur_enum.name, "fsm_pkg::state_t");
        assert_eq!(
            cur_enum.states,
            vec![
                (1, "ST_IDLE".to_owned()),
                (2, "ST_LOAD".to_owned()),
                (4, "ST_EXEC".to_owned()),
                (8, "ST_DONE".to_owned()),
            ]
        );
        assert!(ctrl.fsm_signals.iter().any(|(s, _)| s == "next_state"));
        assert!(ctrl.fsm_signals.iter().any(|(s, _)| s == "ext_st"));

        // 2. Localparam usage-inferred FSM states.
        let (_, lp_enum) = ctrl
            .fsm_signals
            .iter()
            .find(|(s, _)| s == "lp_state")
            .expect("lp_state localparam FSM");
        assert_eq!(
            lp_enum.states,
            vec![
                (0, "LP_INIT".to_owned()),
                (1, "LP_BUSY".to_owned()),
                (2, "LP_END".to_owned()),
            ]
        );

        // 3. Multi-var lines, typedef variables, generate-scoped signals, and multi-instances.
        let decl_names: Vec<&str> = ctrl.declarations.iter().map(|d| d.name.as_str()).collect();
        for expected in [
            "clk",
            "delta",
            "ext_st",
            "out_a",
            "out_b",
            "cur_state",
            "next_state",
            "cur_pkt",
            "acc_s",
            "x",
            "y",
            "z",
            "loop_cnt",
            "gen_lane.lane_sig",
        ] {
            assert!(
                decl_names.contains(&expected),
                "missing decl {expected:?} in {decl_names:?}"
            );
        }

        assert!(
            ctrl.instances
                .iter()
                .any(|i| i.instance_name == "u0" && i.module_name == "sub_mod")
        );
        assert!(
            ctrl.instances
                .iter()
                .any(|i| i.instance_name == "u1" && i.module_name == "sub_mod")
        );
        assert!(ctrl.instances.iter().any(|i| {
            i.instance_name == "u_work"
                && i.module_name == "worker"
                && i.gen_prefix == vec!["gen_lane".to_owned()]
        }));

        // 4. Signedness for explicit `signed`, signed typedef (`sample_t`), and `int`.
        for expected_signed in ["delta", "acc_s", "loop_cnt"] {
            assert!(
                ctrl.signed_signals.iter().any(|s| s == expected_signed),
                "expected {expected_signed:?} in signed_signals: {:?}",
                ctrl.signed_signals
            );
        }
        assert!(!ctrl.signed_signals.iter().any(|s| s == "x"));
    }

    #[test]
    fn isolates_generate_block_signedness_and_enums_and_preserves_shadowed_pkg_params() {
        let src = r#"
localparam int WIDTH = 4;

package my_pkg;
    localparam int WIDTH = 8;
    typedef enum logic [3:0] {
        P_ZERO = 0,
        P_VAL  = WIDTH
    } pkg_mode_t;
endpackage

module gen_iso (
    input logic clk
);
    logic [7:0] tmp;
    my_pkg::pkg_mode_t mode;

    generate
        if (1) begin : gen_a
            logic signed [7:0] tmp;
            typedef enum logic [1:0] { GA_0, GA_1 } ga_t;
            ga_t st;
        end
        if (1) begin : gen_b
            logic [7:0] tmp;
            logic [1:0] st;
        end
    endgenerate
endmodule
"#;
        let modules = extract_sv_waveform_index(
            &[SvSource {
                file: FileId(1),
                path: PathBuf::from("gen_iso.sv"),
                text: src.to_owned(),
            }],
            &[],
            &[],
            &[],
        );
        let m = modules.iter().find(|m| m.name == "gen_iso").unwrap();

        // Package parameter `my_pkg::WIDTH` shadowing global `WIDTH` resolves to 8.
        let (_, mode_enum) = m
            .fsm_signals
            .iter()
            .find(|(s, _)| s == "mode")
            .expect("pkg_mode_t enum");
        assert_eq!(
            mode_enum.states,
            vec![(0, "P_ZERO".to_owned()), (8, "P_VAL".to_owned())]
        );

        // `gen_a.tmp` is signed, while `gen_b.tmp` and module-scope `tmp` remain unsigned!
        assert!(m.signed_signals.iter().any(|s| s == "gen_a.tmp"));
        assert!(!m.signed_signals.iter().any(|s| s == "gen_b.tmp"));
        assert!(!m.signed_signals.iter().any(|s| s == "tmp"));

        // `gen_a.st` has its enum table, without leaking onto bare `st` or `gen_b.st`!
        assert!(m.fsm_signals.iter().any(|(s, _)| s == "gen_a.st"));
        assert!(!m.fsm_signals.iter().any(|(s, _)| s == "gen_b.st"));
        assert!(!m.fsm_signals.iter().any(|(s, _)| s == "st"));
    }

    #[test]
    fn packed_struct_member_and_dimension_casts_do_not_override_outer_signedness() {
        let src = r#"
package p_sign;
    typedef logic signed [7:0] psigned_t;
endpackage

module struct_sign #(parameter int W = 8) (
    input logic clk
);
    typedef logic signed [7:0] signed_t;
    typedef enum logic [1:0] { ST_A = 2'd0, ST_B = 2'd1 } state_t;

    typedef struct packed {
        int count;
        logic signed [7:0] x;
    } unsigned_pkt_t;

    typedef struct packed signed {
        int unsigned u;
        logic [7:0] a;
    } signed_pkt_t;

    typedef struct packed {
        enum logic [1:0] { E_A = 2'd0, E_B = 2'd1 } st;
        logic [5:0] d;
    } inline_enum_struct_t;

    unsigned_pkt_t u_pkt;
    signed_pkt_t s_pkt;
    inline_enum_struct_t s_inline_enum;
    struct packed { signed_t x; logic [7:0] y; } inline_signed_member;
    struct packed { p_sign::psigned_t x; logic [7:0] y; } inline_pkg_signed_member;
    struct packed { state_t st; logic [5:0] d; } inline_enum_typedef_member;
    logic [int'(W)-1:0] u_vec;
    logic signed [int'(W)-1:0] s_vec;
    state_t real_state;
endmodule
"#;
        let modules = extract_sv_waveform_index(
            &[SvSource {
                file: FileId(1),
                path: PathBuf::from("struct_sign.sv"),
                text: src.to_owned(),
            }],
            &[],
            &[],
            &[],
        );
        let m = modules.iter().find(|m| m.name == "struct_sign").unwrap();
        assert!(
            !m.signed_signals.iter().any(|s| s == "u_pkt"),
            "struct packed with signed members is unsigned unless `struct packed signed`"
        );
        assert!(
            m.signed_signals.iter().any(|s| s == "s_pkt"),
            "struct packed signed must remain signed even with unsigned members"
        );
        assert!(
            !m.signed_signals.iter().any(|s| s == "inline_signed_member"),
            "inline struct packed with signed typedef member must remain unsigned"
        );
        assert!(
            !m.signed_signals
                .iter()
                .any(|s| s == "inline_pkg_signed_member"),
            "inline struct packed with pkg signed typedef member must remain unsigned"
        );
        assert!(
            !m.signed_signals.iter().any(|s| s == "u_vec"),
            "logic [int'(W)-1:0] must remain unsigned"
        );
        assert!(
            m.signed_signals.iter().any(|s| s == "s_vec"),
            "logic signed [int'(W)-1:0] must remain signed"
        );
        assert!(
            !m.fsm_signals.iter().any(|(s, _)| s == "s_inline_enum"),
            "struct containing an inline enum member must not be registered as an enum"
        );
        assert!(
            !m.fsm_signals
                .iter()
                .any(|(s, _)| s == "inline_enum_typedef_member"),
            "inline struct containing an enum typedef member must not inherit the enum table"
        );
        assert!(
            m.fsm_signals.iter().any(|(s, _)| s == "real_state"),
            "actual enum variable `real_state` must still have its enum table"
        );
    }

    #[test]
    fn const_expr_ops_resilient_enums_and_unlabeled_generate_blocks() {
        let env = std::collections::HashMap::from([("N".to_owned(), 4u64)]);
        let pkg = std::collections::HashMap::new();
        assert_eq!(eval_sv_const_expr("2 ** 4", &env, &pkg), Some(16));
        assert_eq!(eval_sv_const_expr("$clog2(16)", &env, &pkg), Some(4));
        assert_eq!(eval_sv_const_expr("$clog2(1)", &env, &pkg), Some(0));
        assert_eq!(
            eval_sv_const_expr("(1 && 2) + (0 || 5)", &env, &pkg),
            Some(2)
        );
        assert_eq!(eval_sv_const_expr("2'd5", &env, &pkg), Some(1));
        assert_eq!(eval_sv_const_expr("3'(7 + 2)", &env, &pkg), Some(1));
        assert_eq!(eval_sv_const_expr("int'(4'hA)", &env, &pkg), Some(10));

        // Resilient enum: one unevaluable member (`BAD = UNKNOWN_SYM`) must NOT drop the rest!
        // Unlabeled generate block: localparam + typedef enum inside unlabeled `if (1) begin`
        // must still be resolved for signals inside that block.
        let src = r#"
module edge_mod (input logic clk);
    typedef enum logic [2:0] {
        S_IDLE = 3'd0,
        S_BAD  = UNKNOWN_SYM,
        S_DONE = 3'd5
    } partial_e;
    partial_e partial_st;

    generate
        if (1) begin
            localparam int BASE = 2 ** 2;
            typedef enum logic [3:0] {
                G_ZERO = 4'd0,
                G_BASE = BASE
            } gen_e;
            gen_e unlabeled_st;
        end
    endgenerate
endmodule
"#;
        let modules = extract_sv_waveform_index(
            &[SvSource {
                file: FileId(1),
                path: PathBuf::from("edge_mod.sv"),
                text: src.to_owned(),
            }],
            &[],
            &[],
            &[],
        );
        let m = modules.iter().find(|m| m.name == "edge_mod").unwrap();
        let (_, partial) = m
            .fsm_signals
            .iter()
            .find(|(s, _)| s == "partial_st")
            .expect("partial enum should survive single bad variant");
        assert_eq!(
            partial.states,
            vec![(0, "S_IDLE".to_owned()), (5, "S_DONE".to_owned())]
        );
        let (_, gen_fsm) = m
            .fsm_signals
            .iter()
            .find(|(s, _)| s == "unlabeled_st")
            .expect("typedef/localparam inside unlabeled generate block must be resolved");
        assert_eq!(
            gen_fsm.states,
            vec![(0, "G_ZERO".to_owned()), (4, "G_BASE".to_owned())]
        );
    }

    #[test]
    fn waveform_index_and_dump_detection_respect_defines_and_preserve_source_offsets() {
        let tb_src = r#"
module tb;
    initial begin
`ifdef ENABLE_WAVES
        $dumpfile("gated.fst");
        $dumpvars(0, tb);
`endif
    end
endmodule
"#;
        assert!(
            !has_dump_calls(tb_src),
            "inactive `ifdef $dumpvars must not count as active dump call"
        );
        assert_eq!(extract_dumpfile_path(tb_src), None);
        assert!(
            has_dump_calls_with_config(
                std::path::Path::new("tb.sv"),
                tb_src,
                &[],
                &[("ENABLE_WAVES".to_owned(), "1".to_owned())],
                &[],
            ),
            "active `ifdef $dumpvars must be detected when define is set"
        );
        assert_eq!(
            extract_dumpfile_path_with_config(
                std::path::Path::new("tb.sv"),
                tb_src,
                &[],
                &[("ENABLE_WAVES".to_owned(), "1".to_owned())],
                &[],
            )
            .as_deref(),
            Some("gated.fst")
        );

        let src = r#"
module gated_mod (
    input logic clk
);
`ifdef ALT_MODE
    typedef enum logic [1:0] { ALT_A = 2'd0, ALT_B = 2'd3 } mode_e;
    logic signed [7:0] active_sig;
`else
    typedef enum logic [1:0] { STD_X = 2'd1, STD_Y = 2'd2 } mode_e;
    logic [7:0] active_sig;
`endif
    mode_e cur_mode;
endmodule
"#;
        let sources = [SvSource {
            file: FileId(7),
            path: PathBuf::from("gated_mod.sv"),
            text: src.to_owned(),
        }];

        let default_mods = extract_sv_waveform_index(&sources, &[], &[], &[]);
        let default_m = default_mods
            .iter()
            .find(|m| m.name == "gated_mod")
            .expect("gated_mod in default config");
        assert!(!default_m.signed_signals.contains(&"active_sig".to_owned()));
        let (_, default_fsm) = default_m
            .fsm_signals
            .iter()
            .find(|(s, _)| s == "cur_mode")
            .expect("default cur_mode enum");
        assert_eq!(
            default_fsm.states,
            vec![(1, "STD_X".to_owned()), (2, "STD_Y".to_owned())]
        );

        let alt_mods = extract_sv_waveform_index(
            &sources,
            &[],
            &[("ALT_MODE".to_owned(), "1".to_owned())],
            &[],
        );
        let alt_m = alt_mods
            .iter()
            .find(|m| m.name == "gated_mod")
            .expect("gated_mod in ALT_MODE");
        assert!(alt_m.signed_signals.contains(&"active_sig".to_owned()));
        let (_, alt_fsm) = alt_m
            .fsm_signals
            .iter()
            .find(|(s, _)| s == "cur_mode")
            .expect("ALT_MODE cur_mode enum");
        assert_eq!(
            alt_fsm.states,
            vec![(0, "ALT_A".to_owned()), (3, "ALT_B".to_owned())]
        );
        // Verify declaration offsets map back to original un-preprocessed source text!
        let cur_decl = alt_m
            .declarations
            .iter()
            .find(|d| d.name == "cur_mode")
            .expect("cur_mode decl");
        assert_eq!(
            &src[cur_decl.offset..cur_decl.offset + "cur_mode".len()],
            "cur_mode"
        );
        assert_eq!(
            &src[alt_m.module_offset..alt_m.module_offset + "gated_mod".len()],
            "gated_mod"
        );
    }

    #[test]
    fn empty_named_override_and_ieee_signed_ctfe_overrides() {
        let tb = r#"
module tb;
    localparam int W = 32;
    dut #(
        .W(),
        .NEG_A(-64'sd1),
        .NEG_B(int'(-1)),
        .POS(64'hffff_ffff_ffff_ffff),
        .POS_ADD(64'h8000_0000_0000_0000 + 64'd1),
        .UNSIG_NEG(-64'd1),
        .UNSIG_CAST(unsigned'(-1))
    ) u_dut ();
endmodule
"#;
        let overrides = extract_sv_instance_param_overrides(
            std::path::Path::new("tb.sv"),
            tb,
            &[],
            &[],
            &[],
            "tb",
            "u_dut",
        );
        assert_eq!(
            overrides,
            vec![
                SvParamOverride::Named("NEG_A".to_owned(), -1),
                SvParamOverride::Named("NEG_B".to_owned(), -1),
                SvParamOverride::Named("POS".to_owned(), i128::from(u64::MAX)),
                SvParamOverride::Named("POS_ADD".to_owned(), i128::from(0x8000_0000_0000_0001u64)),
                SvParamOverride::Named("UNSIG_NEG".to_owned(), i128::from(u64::MAX)),
                SvParamOverride::Named("UNSIG_CAST".to_owned(), i128::from(u32::MAX)),
            ]
        );
    }

    #[test]
    fn lazy_fallback_and_cross_file_unit_isolation() {
        // 1. Per-module fallback when `session` is `Some(...)` (elaborating `other_mod` +
        //    `shared_pkg`), while `target_mod` (ordered BEFORE `other_mod`) has no elaborated
        //    metadata in `session`:
        //    - `target_mod` must still lazily populate unit/package enums and signed typedefs.
        //    - `target_mod`'s `$unit` `CODE_RUN = 99` must NOT leak into the subsequent
        //      elaborated `other_mod` or override `other_mod`'s `import shared_pkg::*;` (`CODE_RUN = 2`).
        let pkg_src = SvSource {
            file: FileId(2),
            path: PathBuf::from("shared_pkg.sv"),
            text: r#"
package shared_pkg;
    localparam int CODE_IDLE = 0;
    localparam int CODE_RUN  = 2;
    typedef enum logic [1:0] {
        S_IDLE = 2'd0,
        S_RUN  = 2'd1
    } state_e;
    typedef logic signed [7:0] sbyte_t;
endpackage
"#
            .to_owned(),
        };
        let other_src = SvSource {
            file: FileId(1),
            path: PathBuf::from("other.sv"),
            text: r#"
import shared_pkg::*;
module other_mod(input logic clk);
    logic [7:0] mode;
    always_comb begin
        case (mode)
            CODE_IDLE: mode = CODE_RUN;
            default: mode = CODE_IDLE;
        endcase
    end
endmodule
"#
            .to_owned(),
        };
        let target_src = SvSource {
            file: FileId(3),
            path: PathBuf::from("target.sv"),
            text: r#"
localparam int CODE_RUN = 99;
import shared_pkg::*;
module target_mod (
    input  logic   clk,
    output state_e st,
    output sbyte_t sample
);
    assign st = S_RUN;
    assign sample = 8'sd1;
endmodule
"#
            .to_owned(),
        };
        // Build a session containing `pkg_src` + `other_src` only, so `target_mod` misses
        // elaboration even though `session.is_some()` and triggers lazy fallback BEFORE
        // `other_mod` is indexed.
        let partial_session =
            crate::SvElaborationSession::new(&[pkg_src.clone(), other_src.clone()], &[], &[]);
        assert!(partial_session.is_some());

        let modules = super::index::extract_sv_waveform_index_with_session(
            &[target_src, pkg_src, other_src],
            &[],
            &[],
            &[],
            partial_session.as_ref(),
        );
        let target = modules
            .iter()
            .find(|m| m.name == "target_mod")
            .expect("target_mod indexed");
        let (_, st_enum) = target
            .fsm_signals
            .iter()
            .find(|(sig, _)| sig == "st")
            .expect("lazy fallback should resolve package enum for target_mod");
        assert_eq!(
            st_enum.states,
            vec![(0, "S_IDLE".to_owned()), (1, "S_RUN".to_owned())]
        );
        assert!(
            target.signed_signals.contains(&"sample".to_owned()),
            "lazy fallback should resolve package signed typedef for target_mod: {:?}",
            target.signed_signals
        );

        let other = modules
            .iter()
            .find(|m| m.name == "other_mod")
            .expect("other_mod indexed");
        let (_, mode_fsm) = other
            .fsm_signals
            .iter()
            .find(|(sig, _)| sig == "mode")
            .expect("other_mod localparam FSM inferred");
        assert_eq!(
            mode_fsm.states,
            vec![(0, "CODE_IDLE".to_owned()), (2, "CODE_RUN".to_owned())],
            "earlier fallback file's $unit CODE_RUN=99 must not override elaborated other_mod's shared_pkg::CODE_RUN=2"
        );

        // 2. Cross-file `$unit` isolation and duplicate module names across files:
        //    each `tb` sees its own file's `$unit` constant without overwriting the other.
        let file_a = SvSource {
            file: FileId(10),
            path: PathBuf::from("tb_a.sv"),
            text: r#"
localparam int UNIT_CODE = 1;
module tb;
    localparam int ST_ZERO = 0;
    localparam int ST_ONE  = UNIT_CODE;
    logic [3:0] st;
    always_comb begin
        case (st)
            ST_ZERO: st = ST_ONE;
            default: st = ST_ZERO;
        endcase
    end
endmodule
"#
            .to_owned(),
        };
        let file_b = SvSource {
            file: FileId(11),
            path: PathBuf::from("tb_b.sv"),
            text: r#"
localparam int UNIT_CODE = 3;
module tb;
    localparam int ST_ZERO  = 0;
    localparam int ST_THREE = UNIT_CODE;
    logic [3:0] st;
    always_comb begin
        case (st)
            ST_ZERO: st = ST_THREE;
            default: st = ST_ZERO;
        endcase
    end
endmodule
"#
            .to_owned(),
        };
        let dup_mods = extract_sv_waveform_index(&[file_a, file_b], &[], &[], &[]);
        let mod_a = dup_mods
            .iter()
            .find(|m| m.file == FileId(10) && m.name == "tb")
            .expect("tb in tb_a.sv");
        let mod_b = dup_mods
            .iter()
            .find(|m| m.file == FileId(11) && m.name == "tb")
            .expect("tb in tb_b.sv");
        let (_, fsm_a) = mod_a
            .fsm_signals
            .iter()
            .find(|(s, _)| s == "st")
            .expect("fsm in tb_a");
        let (_, fsm_b) = mod_b
            .fsm_signals
            .iter()
            .find(|(s, _)| s == "st")
            .expect("fsm in tb_b");
        assert_eq!(
            fsm_a.states,
            vec![(0, "ST_ZERO".to_owned()), (1, "ST_ONE".to_owned())]
        );
        assert_eq!(
            fsm_b.states,
            vec![(0, "ST_ZERO".to_owned()), (3, "ST_THREE".to_owned())]
        );
    }
}
