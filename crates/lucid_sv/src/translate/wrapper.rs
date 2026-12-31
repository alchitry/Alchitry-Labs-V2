use std::collections::{HashMap, HashSet};

use lucid_analysis::{
    ModuleId, ModuleKind, module_signature_with_sim, module_types_with_sim, parse_file,
    value::{Value, Width},
};
use lucid_syntax::ast;
use num_bigint::BigInt;

use crate::{
    monomorphize::Specialization,
    names::{module_name, parameter_name, signal_name},
};

use super::{
    ModuleState, ProjectContext, Translator, comma_suffix, expr::constant_literal, find_ast_module,
    types::type_bit_count,
};

/// Emits a zero-modification SystemVerilog dispatch wrapper for a monomorphized
/// Lucid module (RTL or HLS) that is instantiated from unmodified SV code.
///
/// The wrapper preserves the original Lucid module name, parameters, defaults,
/// and ports, and dispatches via `generate if (...)` to the matching concrete
/// monomorphized specialization.
pub(super) fn emit_sv_wrapper<'a>(
    ctx: &ProjectContext<'a>,
    module_id: ModuleId<'a>,
    lucid_name: &str,
    specs: &[&Specialization<'a>],
) -> Option<String> {
    if specs.is_empty() {
        return None;
    }
    let source = module_id.file(ctx.db);
    let sig = module_signature_with_sim(ctx.db, ctx.project, module_id, ctx.options.simulation);
    if sig.kind.is_hls() {
        let parsed = parse_file(ctx.db, source);
        let hls_module = parsed.tree().items().find_map(|item| match item {
            ast::Item::HlsModule(m) if m.name().is_some_and(|n| n.text() == lucid_name) => Some(m),
            _ => None,
        })?;
        return Some(emit_hls_wrapper(
            ctx,
            module_id,
            lucid_name,
            &hls_module,
            specs,
        ));
    }

    let ast_module = find_ast_module(ctx.db, source, lucid_name)?;
    Some(emit_rtl_wrapper(
        ctx,
        module_id,
        lucid_name,
        &ast_module,
        specs,
    ))
}

/// Emits an empty SystemVerilog stub declaration (parameters + ports) for a Lucid
/// RTL or HLS module so `astli` can statically validate SV -> Lucid instantiations.
///
/// Returns `None` if the module's parameter or port header contains syntax errors,
/// in which case callers should fall back to treating the module name as known
/// without emitting a broken stub.
pub(super) fn emit_sv_stub<'a>(
    ctx: &ProjectContext<'a>,
    module_id: ModuleId<'a>,
    lucid_name: &str,
) -> Option<String> {
    let source = module_id.file(ctx.db);
    let sig = module_signature(ctx.db, ctx.project, module_id);
    if sig.kind.is_hls() {
        let parsed = parse_file(ctx.db, source);
        let hls_module = parsed.tree().items().find_map(|item| match item {
            ast::Item::HlsModule(m) if m.name().is_some_and(|n| n.text() == lucid_name) => Some(m),
            _ => None,
        })?;
        if header_has_errors(
            hls_module.param_list().as_ref(),
            hls_module.port_list().as_ref(),
        ) {
            return None;
        }
        let (mut output, _) = emit_hls_header(ctx, module_id, lucid_name, &hls_module, false);
        output.push_str("endmodule\n");
        return Some(output);
    }

    let ast_module = find_ast_module(ctx.db, source, lucid_name)?;
    if header_has_errors(
        ast_module.param_list().as_ref(),
        ast_module.port_list().as_ref(),
    ) {
        return None;
    }
    let (mut output, _) = emit_rtl_header(ctx, module_id, lucid_name, &ast_module, false);
    output.push_str("endmodule\n");
    Some(output)
}

fn header_has_errors(
    param_list: Option<&ast::ParamList>,
    port_list: Option<&ast::PortList>,
) -> bool {
    let has_err = |node: &lucid_syntax::SyntaxNode| {
        node.descendants_with_tokens()
            .any(|el| el.kind() == lucid_syntax::SyntaxKind::ERROR)
    };
    if let Some(params) = param_list
        && (has_err(params.syntax()) || params.params().any(|p| p.name().is_none()))
    {
        return true;
    }
    if let Some(ports) = port_list
        && (has_err(ports.syntax()) || ports.ports().any(|p| p.name().is_none()))
    {
        return true;
    }
    false
}

fn emit_rtl_wrapper<'a>(
    ctx: &ProjectContext<'a>,
    module_id: ModuleId<'a>,
    lucid_name: &str,
    ast_module: &ast::Module,
    specs: &[&Specialization<'a>],
) -> String {
    let (mut output, port_sv_names) = emit_rtl_header(ctx, module_id, lucid_name, ast_module, true);
    emit_dispatch_body(&mut output, &ctx.struct_layouts, specs, &port_sv_names);
    output.push_str("endmodule\n");
    output
}

fn emit_rtl_header<'a>(
    ctx: &ProjectContext<'a>,
    module_id: ModuleId<'a>,
    lucid_name: &str,
    ast_module: &ast::Module,
    fallback_missing_defaults: bool,
) -> (String, Vec<String>) {
    let source = module_id.file(ctx.db);
    let facts = module_types_with_sim(ctx.db, ctx.project, module_id, ctx.options.simulation);
    let param_names: HashSet<String> = ast_module
        .param_list()
        .map(|parameters| {
            parameters
                .params()
                .filter_map(|p| p.name().map(|n| n.text()))
                .collect()
        })
        .unwrap_or_default();
    let param_map: HashMap<String, String> = param_names
        .iter()
        .map(|name| (name.clone(), parameter_name(name)))
        .collect();
    let sv_wrapper_name = module_name(lucid_name);
    let mut state = ModuleState::new(source.id(ctx.db), sv_wrapper_name.clone(), facts);
    state.param_names = param_names;
    state.param_map = param_map;
    state.struct_types = ctx.global_struct_types.clone();
    state.enum_widths = ctx.global_enum_widths.clone();
    state.signal_widths = facts
        .declarations
        .iter()
        .filter(|declaration| declaration.kind != lucid_analysis::SignalKind::Temporary)
        .map(|declaration| (declaration.name.clone(), declaration.width.clone()))
        .collect();
    let mut translator = Translator { ctx, state };

    let mut output = String::new();
    output.push_str(&format!("module {sv_wrapper_name}"));
    if !ctx.global_names.is_empty() {
        output.push_str(" import lucid_globals::*;");
    }

    let params: Vec<_> = ast_module
        .param_list()
        .map(|list| list.params().collect())
        .unwrap_or_default();
    if !params.is_empty() {
        output.push_str(" #(\n");
        for (index, parameter) in params.iter().enumerate() {
            let name = parameter
                .name()
                .map(|n| translator.param_sv(&n.text()))
                .unwrap_or_else(|| "L_missing".to_owned());
            let is_test_only = parameter.default().is_some_and(|d| {
                d.syntax()
                    .children_with_tokens()
                    .any(|t| t.kind() == lucid_syntax::SyntaxKind::TILDE)
            });
            let default = if is_test_only && !fallback_missing_defaults {
                None
            } else {
                parameter
                    .default()
                    .and_then(|d| d.expr())
                    .map(|expr| wrapper_param_default_expr(&expr, &mut translator))
                    .or_else(|| fallback_missing_defaults.then(|| "0".to_owned()))
            };
            if let Some(default) = default {
                output.push_str(&format!(
                    "    parameter {name} = {default}{}\n",
                    comma_suffix(index, params.len())
                ));
            } else {
                output.push_str(&format!(
                    "    parameter {name}{}\n",
                    comma_suffix(index, params.len())
                ));
            }
        }
        output.push(')');
    }

    let ports: Vec<_> = ast_module
        .port_list()
        .map(|list| list.ports().collect())
        .unwrap_or_default();
    let mut port_sv_names = Vec::with_capacity(ports.len());
    output.push_str(" (\n");
    for (index, port) in ports.iter().enumerate() {
        let name = port.name().map(|n| n.text()).unwrap_or_default();
        let direction = port
            .direction()
            .and_then(|d| d.token())
            .map(|t| t.text().to_owned())
            .unwrap_or_else(|| "inout".to_owned());
        let ty = translator.declaration_type_named(&name, port.width(), port.is_signed());
        let ty = if direction == "inout" {
            ty.replacen("logic", "wire", 1)
        } else {
            ty
        };
        let sv_port = signal_name(&[name]);
        output.push_str(&format!(
            "    {direction} {ty} {sv_port}{}\n",
            comma_suffix(index, ports.len())
        ));
        port_sv_names.push(sv_port);
    }
    output.push_str(");\n");
    (output, port_sv_names)
}

fn emit_hls_wrapper<'a>(
    ctx: &ProjectContext<'a>,
    module_id: ModuleId<'a>,
    lucid_name: &str,
    hls_module: &ast::HlsModule,
    specs: &[&Specialization<'a>],
) -> String {
    let (mut output, port_sv_names) = emit_hls_header(ctx, module_id, lucid_name, hls_module, true);
    emit_dispatch_body(&mut output, &ctx.struct_layouts, specs, &port_sv_names);
    output.push_str("endmodule\n");
    output
}

fn emit_hls_header<'a>(
    ctx: &ProjectContext<'a>,
    module_id: ModuleId<'a>,
    lucid_name: &str,
    hls_module: &ast::HlsModule,
    fallback_missing_defaults: bool,
) -> (String, Vec<String>) {
    let source = module_id.file(ctx.db);
    let sig = module_signature_with_sim(ctx.db, ctx.project, module_id, ctx.options.simulation);
    let facts = module_types_with_sim(ctx.db, ctx.project, module_id, ctx.options.simulation);
    let param_names: HashSet<String> = sig.params.iter().map(|p| p.name.clone()).collect();
    let param_map: HashMap<String, String> = param_names
        .iter()
        .map(|name| (name.clone(), parameter_name(name)))
        .collect();
    let sv_wrapper_name = module_name(lucid_name);
    let mut state = ModuleState::new(source.id(ctx.db), sv_wrapper_name.clone(), facts);
    state.param_names = param_names;
    state.param_map = param_map;
    state.struct_types = ctx.global_struct_types.clone();
    state.enum_widths = ctx.global_enum_widths.clone();
    let mut translator = Translator { ctx, state };

    let mut output = String::new();
    output.push_str(&format!("module {sv_wrapper_name}"));
    if !ctx.global_names.is_empty() {
        output.push_str(" import lucid_globals::*;");
    }

    let params: Vec<_> = hls_module
        .param_list()
        .map(|list| list.params().collect())
        .unwrap_or_default();
    if !params.is_empty() {
        output.push_str(" #(\n");
        for (index, parameter) in params.iter().enumerate() {
            let name = parameter
                .name()
                .map(|n| translator.param_sv(&n.text()))
                .unwrap_or_else(|| "L_missing".to_owned());
            let is_test_only = parameter.default().is_some_and(|d| {
                d.syntax()
                    .children_with_tokens()
                    .any(|t| t.kind() == lucid_syntax::SyntaxKind::TILDE)
            });
            let default = if is_test_only && !fallback_missing_defaults {
                None
            } else {
                parameter
                    .default()
                    .and_then(|d| d.expr())
                    .map(|expr| wrapper_param_default_expr(&expr, &mut translator))
                    .or_else(|| fallback_missing_defaults.then(|| "0".to_owned()))
            };
            if let Some(default) = default {
                output.push_str(&format!(
                    "    parameter {name} = {default}{}\n",
                    comma_suffix(index, params.len())
                ));
            } else {
                output.push_str(&format!(
                    "    parameter {name}{}\n",
                    comma_suffix(index, params.len())
                ));
            }
        }
        output.push(')');
    }

    // Build synthesized HLS control ports + user ports (including expanded mem ports).
    let mut port_decls: Vec<(String, String, String)> = Vec::new();
    let declared_names: HashSet<String> = sig.ports.iter().map(|p| p.name.clone()).collect();
    let mut push_ctrl = |name: &str, dir: &str| {
        if !declared_names.contains(name) {
            port_decls.push((dir.to_owned(), "logic".to_owned(), name.to_owned()));
        }
    };
    push_ctrl("clk", "input");
    push_ctrl("rst", "input");
    match sig.kind {
        ModuleKind::HlsModule => {
            push_ctrl("start", "input");
            push_ctrl("done", "output");
            push_ctrl("busy", "output");
        }
        ModuleKind::HlsPipeline => {
            push_ctrl("in_valid", "input");
            push_ctrl("out_valid", "output");
            if sig.hls_attrs.backpressure {
                push_ctrl("in_ready", "output");
                push_ctrl("out_ready", "input");
            }
        }
        ModuleKind::Rtl => {}
    }

    if let Some(port_list) = hls_module.port_list() {
        for port in port_list.ports() {
            let Some(name_node) = port.name() else {
                continue;
            };
            let name = name_node.text();
            let signed = port.is_signed() || port.float_type().is_some();
            let signed_kw = if signed { " signed" } else { "" };
            if port.is_mem() {
                let dims: Vec<String> = port
                    .width()
                    .map(|w| {
                        w.array_sizes()
                            .filter_map(|s| s.expr())
                            .map(|e| translator.dimension_value(&e))
                            .collect()
                    })
                    .unwrap_or_default();
                let addr_ty = dims
                    .first()
                    .map(|entries| format!("logic [($clog2({entries}))-1:0]"))
                    .unwrap_or_else(|| "logic".to_owned());
                let elem_ty = if let Some(ft) = port.float_type().and_then(|ft| ft.kind()) {
                    let bits = u32::from(ft.exp_bits()) + u32::from(ft.mant_bits()) + 1;
                    if dims.len() >= 2 {
                        let mut factors = dims[1..].to_vec();
                        factors.push(bits.to_string());
                        format!("logic [({})-1:0]", factors.join(" * "))
                    } else {
                        format!("logic{signed_kw} [{bits}-1:0]")
                    }
                } else if let Some(ft) = port.fixed_type() {
                    let i = ft
                        .int_bits()
                        .map(|e| translator.dimension_value(&e))
                        .unwrap_or_else(|| "0".to_owned());
                    let f = ft
                        .frac_bits()
                        .map(|e| translator.dimension_value(&e))
                        .unwrap_or_else(|| "0".to_owned());
                    let base_w = format!("(({i}) + ({f}))");
                    if dims.len() >= 2 {
                        let mut factors = dims[1..].to_vec();
                        factors.push(base_w);
                        format!("logic [({})-1:0]", factors.join(" * "))
                    } else {
                        format!("logic{signed_kw} [{base_w}-1:0]")
                    }
                } else if dims.len() >= 2 {
                    format!("logic{signed_kw} [({})-1:0]", dims[1])
                } else {
                    format!("logic{signed_kw}")
                };
                port_decls.push(("output".to_owned(), addr_ty, format!("{name}_addr")));
                port_decls.push(("input".to_owned(), elem_ty.clone(), format!("{name}_rdata")));
                port_decls.push(("output".to_owned(), elem_ty, format!("{name}_wdata")));
                port_decls.push((
                    "output".to_owned(),
                    "logic".to_owned(),
                    format!("{name}_we"),
                ));
                port_decls.push((
                    "output".to_owned(),
                    "logic".to_owned(),
                    format!("{name}_ce"),
                ));
                continue;
            }
            let dir = port
                .direction()
                .and_then(|d| d.token())
                .map(|t| t.text().to_owned())
                .unwrap_or_else(|| "input".to_owned());
            let dims: Vec<String> = port
                .width()
                .map(|w| {
                    w.array_sizes()
                        .filter_map(|s| s.expr())
                        .map(|e| translator.dimension_value(&e))
                        .collect()
                })
                .unwrap_or_default();
            let ty = if let Some(ft) = port.float_type().and_then(|ft| ft.kind()) {
                let bits = u32::from(ft.exp_bits()) + u32::from(ft.mant_bits()) + 1;
                if dims.is_empty() {
                    format!("logic{signed_kw} [{bits}-1:0]")
                } else {
                    let mut factors = dims;
                    factors.push(bits.to_string());
                    format!("logic [({})-1:0]", factors.join(" * "))
                }
            } else if let Some(ft) = port.fixed_type() {
                let i = ft
                    .int_bits()
                    .map(|e| translator.dimension_value(&e))
                    .unwrap_or_else(|| "0".to_owned());
                let f = ft
                    .frac_bits()
                    .map(|e| translator.dimension_value(&e))
                    .unwrap_or_else(|| "0".to_owned());
                let base_w = format!("(({i}) + ({f}))");
                if dims.is_empty() {
                    format!("logic{signed_kw} [{base_w}-1:0]")
                } else {
                    let mut factors = dims;
                    factors.push(base_w);
                    format!("logic [({})-1:0]", factors.join(" * "))
                }
            } else {
                translator.declaration_type_named(&name, port.width(), port.is_signed())
            };
            port_decls.push((dir, ty, signal_name(&[name])));
        }
    }

    output.push_str(" (\n");
    let mut port_sv_names = Vec::with_capacity(port_decls.len());
    for (index, (dir, ty, sv_port)) in port_decls.iter().enumerate() {
        output.push_str(&format!(
            "    {dir} {ty} {sv_port}{}\n",
            comma_suffix(index, port_decls.len())
        ));
        port_sv_names.push(sv_port.clone());
    }
    output.push_str(");\n");
    (output, port_sv_names)
}

fn emit_dispatch_body(
    output: &mut String,
    struct_layouts: &HashMap<u32, lucid_analysis::value::StructType>,
    specs: &[&Specialization<'_>],
    port_sv_names: &[String],
) {
    // Emit any non-scalar localparams needed for equality comparisons.
    let mut conditions = Vec::with_capacity(specs.len());
    for (idx, spec) in specs.iter().enumerate() {
        let mut clauses = Vec::new();
        for (pname, val) in &spec.param_values {
            let sv_param = parameter_name(pname);
            match val {
                Value::Bits(bits) => {
                    if bits.signed
                        && let Some(int) = bits.to_bigint(true)
                        && int < BigInt::from(0)
                    {
                        let mag = -int;
                        let width = bits.bits.len().max(32);
                        clauses.push(format!("($signed({sv_param}) == -{width}'sd{mag})"));
                    } else if let Some(int) = bits.to_bigint(false) {
                        let width = bits.bits.len();
                        if width <= 32 && int <= BigInt::from(i32::MAX) {
                            clauses.push(format!("({sv_param} == {int})"));
                        } else {
                            clauses.push(format!("({sv_param} == {width}'d{int})"));
                        }
                    }
                }
                other => {
                    if let Some(lit) = constant_literal(other) {
                        let lp = format!("__P{idx}_{sv_param}");
                        let ty = match other.width() {
                            Width::Array(..) | Width::Struct(_) => {
                                type_bit_count(&other.width(), struct_layouts)
                                    .map(|bits| format!("logic [{}:0] ", bits.saturating_sub(1)))
                                    .unwrap_or_default()
                            }
                            _ => String::new(),
                        };
                        output.push_str(&format!("    localparam {ty}{lp} = {lit};\n"));
                        clauses.push(format!("({sv_param} == {lp})"));
                    }
                }
            }
        }
        let cond = if clauses.is_empty() {
            "1'b1".to_owned()
        } else {
            clauses.join(" && ")
        };
        conditions.push(cond);
    }

    output.push_str("    generate\n");
    for (idx, (spec, cond)) in specs.iter().zip(&conditions).enumerate() {
        let keyword = if idx == 0 { "if" } else { "end else if" };
        output.push_str(&format!("        {keyword} ({cond}) begin : gen_m{idx}\n"));
        output.push_str(&format!("            {} u_mono (\n", spec.sv_name));
        for (pidx, port) in port_sv_names.iter().enumerate() {
            output.push_str(&format!(
                "                .{port}({port}){}\n",
                comma_suffix(pidx, port_sv_names.len())
            ));
        }
        output.push_str("            );\n");
    }
    output.push_str("        end\n");
    output.push_str("    endgenerate\n");
}

/// Emits a SystemVerilog parameter default expression for a dispatch wrapper
/// without dynamic `$bits(...)` size-cast prefixes (which Yosys rejects/truncates
/// on parameter defaults), preserving 32-bit SV integer arithmetic for dependent
/// defaults such as `DEPTH = WIDTH * 2`.
fn wrapper_param_default_expr(expr: &ast::Expr, translator: &mut Translator<'_, '_>) -> String {
    match expr {
        ast::Expr::Group(group) => group
            .expr()
            .map(|inner| format!("({})", wrapper_param_default_expr(&inner, translator)))
            .unwrap_or_else(|| "0".to_owned()),
        ast::Expr::Literal(literal) => {
            let text = literal.syntax().text().to_string();
            let clean = text.replace('_', "");
            if clean.chars().all(|c| c.is_ascii_digit()) && !clean.is_empty() {
                clean
            } else {
                translator.expression(expr)
            }
        }
        ast::Expr::Signal(signal) => {
            let names: Vec<String> = signal.names().map(|n| n.text()).collect();
            let has_selection = signal
                .syntax()
                .children()
                .any(|c| ast::BitSelection::cast(c).is_some());
            if names.len() == 1
                && !has_selection
                && translator.state.param_names.contains(&names[0])
            {
                translator.param_sv(&names[0])
            } else {
                translator.expression(expr)
            }
        }
        ast::Expr::Prefix(prefix) => {
            let op = match prefix.op() {
                Some(ast::PrefixOp::Negate) => "-",
                Some(ast::PrefixOp::Invert) => "~",
                Some(ast::PrefixOp::Not) => "!",
                _ => return translator.expression(expr),
            };
            let inner = prefix
                .expr()
                .map(|e| wrapper_param_default_expr(&e, translator))
                .unwrap_or_else(|| "0".to_owned());
            format!("({op}({inner}))")
        }
        ast::Expr::Bin(bin) => {
            let op = match bin.op() {
                Some(ast::BinOp::Add) => "+",
                Some(ast::BinOp::Subtract) => "-",
                Some(ast::BinOp::Multiply) => "*",
                Some(ast::BinOp::Divide) => "/",
                Some(ast::BinOp::ShiftLeft) => "<<",
                Some(ast::BinOp::ShiftRight) => ">>",
                Some(ast::BinOp::BitAnd) => "&",
                Some(ast::BinOp::BitOr) => "|",
                Some(ast::BinOp::BitXor) => "^",
                _ => return translator.expression(expr),
            };
            let lhs = bin
                .lhs()
                .map(|e| wrapper_param_default_expr(&e, translator))
                .unwrap_or_else(|| "0".to_owned());
            let rhs = bin
                .rhs()
                .map(|e| wrapper_param_default_expr(&e, translator))
                .unwrap_or_else(|| "0".to_owned());
            format!("({lhs} {op} {rhs})")
        }
        _ => translator.expression(expr),
    }
}
