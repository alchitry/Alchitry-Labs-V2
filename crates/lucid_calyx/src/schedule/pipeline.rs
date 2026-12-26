//! Hardware lowering for Phase 2 scheduled pipelines:
//! 1. [`emit_feedforward_pipeline`]: generates true `II = 1` pipelined
//!    SystemVerilog modules for feed-forward `hls pipeline`s, with an optional
//!    registered 2-entry output skid buffer when `#[backpressure]` is enabled
//!    (breaking combinational `out_ready -> in_ready` paths with zero bubbles).
//! 2. [`emit_core_pipeline_wrapper`]: upgrades Calyx-backed `hls pipeline`
//!    wrappers with a registered 2-entry output skid buffer for `#[backpressure]`.
//! 3. [`lower_pipelined_for`]: lowers modulo-scheduled `pipeline for` loops
//!    directly into overlapped Calyx IR pipeline groups supporting `II = 1`,
//!    `II > 1` resource sharing, loop-carried recurrences, local & external
//!    memories, and arbitrary short trip counts (`N < S`).

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;

use calyx_ir::{Assignment, Builder, Cell, Control, Guard, Nothing, Port, RRC};

use crate::compile::CompileError;
use crate::hir::{FloatFormat, HlsBinOp, HlsExpr, HlsModuleIr, HlsPort, HlsUnaryOp, ScalarTy};
use crate::schedule::dfg::{LoopDfg, NodeId, NodeOp};
use crate::schedule::sdc::ScheduledDfg;

/// Result of emitting a feed-forward `II = 1` streaming `hls pipeline` module.
pub struct EmittedPipelineSv {
    pub sv: String,
    /// Names of embedded primitives instantiated by this pipeline (e.g.
    /// `alchitry_pipe_mult`, `alchitry_pipe_smult`).
    pub used_primitives: BTreeSet<String>,
    /// Waveform `NameMap` entries for ports and outputs.
    pub signal_map: Vec<(String, String, String)>,
}

/// Generates a true `II = 1` pipelined SystemVerilog module directly from a
/// timing-scheduled feed-forward [`LoopDfg`].
pub fn emit_feedforward_pipeline(
    module: &HlsModuleIr,
    dfg: &LoopDfg,
    sched: &ScheduledDfg,
    backpressure: bool,
) -> EmittedPipelineSv {
    let mut used_primitives = BTreeSet::new();
    let mut signal_map = vec![
        ("clk".to_owned(), "clk".to_owned(), "Input".to_owned()),
        ("rst".to_owned(), "rst".to_owned(), "Input".to_owned()),
        (
            "in_valid".to_owned(),
            "in_valid".to_owned(),
            "Input".to_owned(),
        ),
        (
            "out_valid".to_owned(),
            "out_valid".to_owned(),
            "Output".to_owned(),
        ),
    ];
    let s_total = sched.stage_count.max(1);
    let internal_stages = s_total.saturating_sub(1);

    let mut port_decls: Vec<(String, String, String)> = vec![
        ("input".to_owned(), "logic".to_owned(), "clk".to_owned()),
        ("input".to_owned(), "logic".to_owned(), "rst".to_owned()),
        (
            "input".to_owned(),
            "logic".to_owned(),
            "in_valid".to_owned(),
        ),
        (
            "output".to_owned(),
            "logic".to_owned(),
            "out_valid".to_owned(),
        ),
    ];
    if backpressure {
        port_decls.push((
            "output".to_owned(),
            "logic".to_owned(),
            "in_ready".to_owned(),
        ));
        port_decls.push((
            "input".to_owned(),
            "logic".to_owned(),
            "out_ready".to_owned(),
        ));
        signal_map.push((
            "in_ready".to_owned(),
            "in_ready".to_owned(),
            "Output".to_owned(),
        ));
        signal_map.push((
            "out_ready".to_owned(),
            "out_ready".to_owned(),
            "Input".to_owned(),
        ));
    }

    let mut data_outputs: Vec<(String, ScalarTy)> = Vec::new();
    for port in &module.ports {
        match port {
            HlsPort::Input { name, ty } => {
                port_decls.push(("input".to_owned(), sv_logic_ty(*ty), name.clone()));
                signal_map.push((name.clone(), name.clone(), "Input".to_owned()));
            }
            HlsPort::Output { name, ty } => {
                port_decls.push(("output".to_owned(), sv_logic_ty(*ty), name.clone()));
                data_outputs.push((name.clone(), *ty));
                signal_map.push((name.clone(), name.clone(), "Output".to_owned()));
            }
            HlsPort::Mem { .. } => {}
        }
    }

    let mut decls = String::new();
    let mut assigns = String::new();
    let mut seq_reset = String::new();
    let mut seq_step = String::new();
    let mut instances = String::new();

    // Valid & stall control wires.
    if backpressure {
        writeln!(decls, "  logic _skid_valid;").unwrap();
        writeln!(decls, "  logic _main_valid;").unwrap();
        writeln!(decls, "  logic _pipe_en;").unwrap();
        writeln!(decls, "  logic _v_in;").unwrap();
        writeln!(assigns, "  assign in_ready = !_skid_valid;").unwrap();
        writeln!(assigns, "  assign _pipe_en = !_skid_valid;").unwrap();
        writeln!(assigns, "  assign _v_in = in_valid && in_ready;").unwrap();
        writeln!(assigns, "  assign out_valid = _main_valid;").unwrap();
    } else {
        writeln!(decls, "  logic _pipe_en;").unwrap();
        writeln!(decls, "  logic _v_in;").unwrap();
        writeln!(assigns, "  assign _pipe_en = 1'b1;").unwrap();
        writeln!(assigns, "  assign _v_in = in_valid;").unwrap();
    }

    // Internal valid shift register across `0..internal_stages`.
    let tail_valid = if internal_stages == 0 {
        "_v_in".to_owned()
    } else {
        writeln!(decls, "  logic [{}:0] _valid_sr;", internal_stages - 1).unwrap();
        writeln!(seq_reset, "      _valid_sr <= '0;").unwrap();
        writeln!(seq_step, "      _valid_sr[0] <= _v_in;").unwrap();
        for k in 1..internal_stages {
            writeln!(seq_step, "      _valid_sr[{k}] <= _valid_sr[{}];", k - 1).unwrap();
        }
        format!("_valid_sr[{}]", internal_stages - 1)
    };

    // Emit combinational / sequential node wires in topological order.
    let mut prod_expr: Vec<String> = vec![String::new(); dfg.nodes.len()];
    let mut prod_stage: Vec<u32> = vec![0; dfg.nodes.len()];
    let mut stage_regs: HashMap<(NodeId, u32), String> = HashMap::new();

    let get_at = |node_id: NodeId,
                  target_stage: u32,
                  prod_expr: &[String],
                  prod_stage: &[u32],
                  stage_regs: &mut HashMap<(NodeId, u32), String>,
                  decls: &mut String,
                  seq_reset: &mut String,
                  seq_step: &mut String|
     -> String {
        let node = &dfg.nodes[node_id];
        if matches!(node.op, NodeOp::Const(_)) {
            return prod_expr[node_id].clone();
        }
        let p_stage = prod_stage[node_id];
        if target_stage <= p_stage {
            return prod_expr[node_id].clone();
        }
        let w = node.ty.total_bits().max(1);
        let ty_s = sv_logic_ty(node.ty);
        let mut cur = prod_expr[node_id].clone();
        for st in (p_stage + 1)..=target_stage {
            let reg_name = if let Some(existing) = stage_regs.get(&(node_id, st)) {
                existing.clone()
            } else {
                let r = format!("_r_n{node_id}_s{st}");
                writeln!(decls, "  {ty_s} {r};").unwrap();
                writeln!(seq_reset, "      {r} <= {w}'d0;").unwrap();
                writeln!(seq_step, "      {r} <= {cur};").unwrap();
                stage_regs.insert((node_id, st), r.clone());
                r
            };
            cur = reg_name;
        }
        cur
    };

    for node in &dfg.nodes {
        let id = node.id;
        let st = sched.node_stage[id];
        let w = node.ty.total_bits().max(1);
        let ty_s = sv_logic_ty(node.ty);
        let wire = format!("_n{id}");
        prod_stage[id] = st + node.latency;

        match &node.op {
            NodeOp::Const(val) => {
                writeln!(decls, "  {ty_s} {wire};").unwrap();
                writeln!(assigns, "  assign {wire} = {};", sv_const(*val, w)).unwrap();
                prod_expr[id] = wire;
            }
            NodeOp::InvariantRead { name } => {
                prod_expr[id] = name.clone();
            }
            NodeOp::Slice { expr, low, high } => {
                let src = get_at(
                    *expr,
                    st,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                let in_w = dfg.nodes[*expr].ty.total_bits().max(1);
                let hi = (*high).min(in_w - 1);
                let lo = (*low).min(hi);
                writeln!(decls, "  {ty_s} {wire};").unwrap();
                if in_w == 1 {
                    writeln!(assigns, "  assign {wire} = {src};").unwrap();
                } else if hi == lo {
                    writeln!(assigns, "  assign {wire} = {src}[{lo}];").unwrap();
                } else {
                    writeln!(assigns, "  assign {wire} = {src}[{hi}:{lo}];").unwrap();
                }
                prod_expr[id] = wire;
            }
            NodeOp::DynSlice {
                expr,
                offset,
                width,
            } => {
                let src = get_at(
                    *expr,
                    st,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                let off = get_at(
                    *offset,
                    st,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                let tmp = format!("_ds{id}");
                let in_w = dfg.nodes[*expr].ty.total_bits().max(1);
                writeln!(decls, "  logic [{}:0] {tmp};", in_w - 1).unwrap();
                writeln!(decls, "  {ty_s} {wire};").unwrap();
                writeln!(assigns, "  assign {tmp} = ({src}) >> ({off});").unwrap();
                let out_w = (*width).min(in_w).max(1);
                writeln!(assigns, "  assign {wire} = {tmp}[{}:0];", out_w - 1).unwrap();
                prod_expr[id] = wire;
            }
            NodeOp::Concat { parts } => {
                let rendered: Vec<String> = parts
                    .iter()
                    .map(|&p| {
                        get_at(
                            p,
                            st,
                            &prod_expr,
                            &prod_stage,
                            &mut stage_regs,
                            &mut decls,
                            &mut seq_reset,
                            &mut seq_step,
                        )
                    })
                    .collect();
                writeln!(decls, "  {ty_s} {wire};").unwrap();
                writeln!(assigns, "  assign {wire} = {{{}}};", rendered.join(", ")).unwrap();
                prod_expr[id] = wire;
            }
            NodeOp::Bitcast { expr } => {
                let src = get_at(
                    *expr,
                    st,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                let src_w = dfg.nodes[*expr].ty.total_bits().max(1);
                writeln!(decls, "  {ty_s} {wire};").unwrap();
                let expr_sv = sv_resize_expr(&src, src_w, w, false);
                writeln!(assigns, "  assign {wire} = {expr_sv};").unwrap();
                prod_expr[id] = wire;
            }
            NodeOp::Cast { expr } => {
                let src = get_at(
                    *expr,
                    st,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                let src_ty = dfg.nodes[*expr].ty;
                writeln!(decls, "  {ty_s} {wire};").unwrap();
                if src_ty.is_float() || node.ty.is_float() {
                    emit_sv_fp_cast(
                        id,
                        &src,
                        src_ty,
                        node.ty,
                        &wire,
                        &mut instances,
                        &mut assigns,
                        &mut used_primitives,
                    );
                } else {
                    let expr_sv = sv_cast_expr_safe(
                        &format!("_c{id}"),
                        &src,
                        src_ty,
                        node.ty,
                        &mut decls,
                        &mut assigns,
                    );
                    writeln!(assigns, "  assign {wire} = {expr_sv};").unwrap();
                }
                prod_expr[id] = wire;
            }
            NodeOp::Unary { op, expr } => {
                let src = get_at(
                    *expr,
                    st,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                writeln!(decls, "  {ty_s} {wire};").unwrap();
                let rhs = match op {
                    HlsUnaryOp::Not => format!("!({src})"),
                    HlsUnaryOp::BitNot => format!("~({src})"),
                    HlsUnaryOp::Neg => format!("-({src})"),
                    HlsUnaryOp::ReduceAnd => format!("&({src})"),
                    HlsUnaryOp::ReduceOr => format!("|({src})"),
                    HlsUnaryOp::ReduceXor => format!("^({src})"),
                    HlsUnaryOp::Sqrt => unreachable!("sqrt rejected in DFG"),
                };
                writeln!(assigns, "  assign {wire} = {rhs};").unwrap();
                prod_expr[id] = wire;
            }
            NodeOp::FpNeg { fmt, expr } => {
                let src = get_at(
                    *expr,
                    st,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                let prim = format!("std_{}_neg", fmt.prim_prefix());
                used_primitives.insert(prim.clone());
                writeln!(decls, "  {ty_s} {wire};").unwrap();
                writeln!(
                    instances,
                    "  {prim} u_fneg_{id} (\n    .in({src}),\n    .out({wire})\n  );"
                )
                .unwrap();
                prod_expr[id] = wire;
            }
            NodeOp::FpCmp { op, fmt, lhs, rhs } => {
                let l_src = get_at(
                    *lhs,
                    st,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                let r_src = get_at(
                    *rhs,
                    st,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                let prim = fp_cmp_prim(*fmt, *op);
                used_primitives.insert(prim.clone());
                writeln!(decls, "  {ty_s} {wire};").unwrap();
                writeln!(
                    instances,
                    "  {prim} u_fcmp_{id} (\n    .left({l_src}),\n    .right({r_src}),\n    .out({wire})\n  );"
                )
                .unwrap();
                prod_expr[id] = wire;
            }
            NodeOp::PipeFp {
                op, fmt, lhs, rhs, ..
            } => {
                let l_src = get_at(
                    *lhs,
                    st,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                let r_src = get_at(
                    *rhs,
                    st,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                let prim = fp_pipe_prim(*fmt, *op);
                used_primitives.insert(prim.clone());
                writeln!(decls, "  {ty_s} {wire};").unwrap();
                writeln!(
                    instances,
                    "  {prim} u_pfp_{id} (\n    .clk(clk),\n    .reset(rst),\n    .en(_pipe_en),\n    .left({l_src}),\n    .right({r_src}),\n    .out({wire})\n  );"
                )
                .unwrap();
                prod_expr[id] = wire;
            }
            NodeOp::Binary { op, lhs, rhs } => {
                let l_src = get_at(
                    *lhs,
                    st,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                let r_src = get_at(
                    *rhs,
                    st,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                let lt = dfg.nodes[*lhs].ty;
                let rt = dfg.nodes[*rhs].ty;
                writeln!(decls, "  {ty_s} {wire};").unwrap();
                let expr_sv = sv_binop_expr_safe(
                    id,
                    *op,
                    &l_src,
                    lt,
                    &r_src,
                    rt,
                    node.ty,
                    &mut decls,
                    &mut assigns,
                );
                writeln!(assigns, "  assign {wire} = {expr_sv};").unwrap();
                prod_expr[id] = wire;
            }
            NodeOp::PipeMul { lhs, rhs, stages } => {
                let l_src = get_at(
                    *lhs,
                    st,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                let r_src = get_at(
                    *rhs,
                    st,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                let lt = dfg.nodes[*lhs].ty;
                let rt = dfg.nodes[*rhs].ty;
                let is_signed = lt.is_signed() || rt.is_signed() || node.ty.is_signed();
                let lf = lt.frac_bits();
                let rf = rt.frac_bits();
                let out_f = node.ty.frac_bits();
                let shift = (lf + rf).saturating_sub(out_f);
                let full_w = lt
                    .total_bits()
                    .saturating_add(rt.total_bits())
                    .max(w.saturating_add(shift))
                    .max(1);
                let prim = if is_signed {
                    "alchitry_pipe_smult"
                } else {
                    "alchitry_pipe_mult"
                };
                used_primitives.insert(prim.to_owned());

                let l_wide = format!("_ml_{id}");
                let r_wide = format!("_mr_{id}");
                let p_raw = format!("_mp_{id}");
                let wide_ty = ScalarTy::Int {
                    width: full_w,
                    signed: is_signed,
                };
                writeln!(decls, "  {} {l_wide};", sv_logic_ty(wide_ty)).unwrap();
                writeln!(decls, "  {} {r_wide};", sv_logic_ty(wide_ty)).unwrap();
                writeln!(decls, "  {} {p_raw};", sv_logic_ty(wide_ty)).unwrap();
                writeln!(
                    assigns,
                    "  assign {l_wide} = {};",
                    sv_resize_expr(&l_src, lt.total_bits(), full_w, lt.is_signed())
                )
                .unwrap();
                writeln!(
                    assigns,
                    "  assign {r_wide} = {};",
                    sv_resize_expr(&r_src, rt.total_bits(), full_w, rt.is_signed())
                )
                .unwrap();
                writeln!(
                    instances,
                    "  {prim} #(.WIDTH({full_w}), .STAGES({stages})) u_pmul_{id} (\n    .clk(clk),\n    .reset(rst),\n    .en(_pipe_en),\n    .left({l_wide}),\n    .right({r_wide}),\n    .out({p_raw})\n  );"
                )
                .unwrap();
                writeln!(decls, "  {ty_s} {wire};").unwrap();
                if shift == 0 {
                    writeln!(
                        assigns,
                        "  assign {wire} = {};",
                        sv_resize_expr(&p_raw, full_w, w, is_signed)
                    )
                    .unwrap();
                } else {
                    let hi = (shift + w - 1).min(full_w - 1);
                    let lo = shift.min(hi);
                    writeln!(assigns, "  assign {wire} = {p_raw}[{hi}:{lo}];").unwrap();
                }
                prod_expr[id] = wire;
            }
            NodeOp::Mux { cond, tru, fal } => {
                let c_src = get_at(
                    *cond,
                    st,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                let t_src = get_at(
                    *tru,
                    st,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                let f_src = get_at(
                    *fal,
                    st,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                writeln!(decls, "  {ty_s} {wire};").unwrap();
                writeln!(
                    assigns,
                    "  assign {wire} = (|({c_src})) ? ({t_src}) : ({f_src});"
                )
                .unwrap();
                prod_expr[id] = wire;
            }
            NodeOp::OutputWrite { value, .. } => {
                let src = get_at(
                    *value,
                    internal_stages,
                    &prod_expr,
                    &prod_stage,
                    &mut stage_regs,
                    &mut decls,
                    &mut seq_reset,
                    &mut seq_step,
                );
                let src_ty = dfg.nodes[*value].ty;
                writeln!(decls, "  {ty_s} {wire};").unwrap();
                if src_ty == node.ty {
                    writeln!(assigns, "  assign {wire} = {src};").unwrap();
                } else if src_ty.is_float() || node.ty.is_float() {
                    emit_sv_fp_cast(
                        id,
                        &src,
                        src_ty,
                        node.ty,
                        &wire,
                        &mut instances,
                        &mut assigns,
                        &mut used_primitives,
                    );
                } else {
                    let casted = sv_cast_expr_safe(
                        &format!("_ow{id}"),
                        &src,
                        src_ty,
                        node.ty,
                        &mut decls,
                        &mut assigns,
                    );
                    writeln!(assigns, "  assign {wire} = {casted};").unwrap();
                }
                prod_expr[id] = wire;
            }
            NodeOp::LoopVar { .. }
            | NodeOp::RecRead { .. }
            | NodeOp::RecWrite { .. }
            | NodeOp::MemRead { .. }
            | NodeOp::MemWrite { .. } => {}
        }
    }

    // Map each declared output port to its final tail expression at `internal_stages`.
    let mut output_exprs: Vec<(String, ScalarTy, String)> = Vec::new();
    for (out_name, out_ty) in &data_outputs {
        let expr_str = dfg
            .output_writes
            .iter()
            .rev()
            .find(|(n, _)| n == out_name)
            .map(|&(_, out_id)| prod_expr[out_id].clone())
            .unwrap_or_else(|| sv_const(0, out_ty.total_bits().max(1)));
        output_exprs.push((out_name.clone(), *out_ty, expr_str));
    }

    // Assemble output stage: direct output registers (non-backpressure) or
    // true 2-entry registered skid buffer (backpressure).
    let mut out_stage = String::new();
    if !backpressure {
        writeln!(out_stage, "  always_ff @(posedge clk) begin").unwrap();
        writeln!(out_stage, "    if (rst) begin").unwrap();
        writeln!(out_stage, "      out_valid <= 1'b0;").unwrap();
        for (name, ty, _) in &output_exprs {
            writeln!(out_stage, "      {name} <= {}'d0;", ty.total_bits().max(1)).unwrap();
        }
        writeln!(out_stage, "    end else begin").unwrap();
        writeln!(out_stage, "      out_valid <= {tail_valid};").unwrap();
        for (name, _, expr_s) in &output_exprs {
            writeln!(out_stage, "      {name} <= {expr_s};").unwrap();
        }
        writeln!(out_stage, "    end").unwrap();
        writeln!(out_stage, "  end").unwrap();
    } else {
        for (name, ty, _) in &output_exprs {
            let ty_s = sv_logic_ty(*ty);
            writeln!(decls, "  {ty_s} _main_{name};").unwrap();
            writeln!(decls, "  {ty_s} _skid_{name};").unwrap();
            writeln!(assigns, "  assign {name} = _main_{name};").unwrap();
        }
        writeln!(out_stage, "  always_ff @(posedge clk) begin").unwrap();
        writeln!(out_stage, "    if (rst) begin").unwrap();
        writeln!(out_stage, "      _main_valid <= 1'b0;").unwrap();
        writeln!(out_stage, "      _skid_valid <= 1'b0;").unwrap();
        for (name, ty, _) in &output_exprs {
            let w = ty.total_bits().max(1);
            writeln!(out_stage, "      _main_{name} <= {w}'d0;").unwrap();
            writeln!(out_stage, "      _skid_{name} <= {w}'d0;").unwrap();
        }
        writeln!(out_stage, "    end else if (_skid_valid) begin").unwrap();
        writeln!(out_stage, "      if (out_ready) begin").unwrap();
        writeln!(out_stage, "        _main_valid <= 1'b1;").unwrap();
        writeln!(out_stage, "        _skid_valid <= 1'b0;").unwrap();
        for (name, _, _) in &output_exprs {
            writeln!(out_stage, "        _main_{name} <= _skid_{name};").unwrap();
        }
        writeln!(out_stage, "      end").unwrap();
        writeln!(
            out_stage,
            "    end else if (_main_valid && !out_ready) begin"
        )
        .unwrap();
        writeln!(out_stage, "      if ({tail_valid}) begin").unwrap();
        writeln!(out_stage, "        _skid_valid <= 1'b1;").unwrap();
        for (name, _, expr_s) in &output_exprs {
            writeln!(out_stage, "        _skid_{name} <= {expr_s};").unwrap();
        }
        writeln!(out_stage, "      end").unwrap();
        writeln!(out_stage, "    end else begin").unwrap();
        writeln!(out_stage, "      _main_valid <= {tail_valid};").unwrap();
        for (name, _, expr_s) in &output_exprs {
            writeln!(out_stage, "      _main_{name} <= {expr_s};").unwrap();
        }
        writeln!(out_stage, "    end").unwrap();
        writeln!(out_stage, "  end").unwrap();
    }

    // Build complete module SV text.
    let mut sv = String::new();
    writeln!(
        sv,
        "// Auto-generated II=1 streaming HLS pipeline (stages={}, target_clk={:.1}ns, cuts={})",
        s_total, sched.report.effective_clock_ns, sched.timing_cuts
    )
    .unwrap();
    writeln!(sv, "module {} (", module.name).unwrap();
    for (idx, (dir, ty_s, name)) in port_decls.iter().enumerate() {
        let comma = if idx + 1 < port_decls.len() { "," } else { "" };
        writeln!(sv, "  {dir} {ty_s} {name}{comma}").unwrap();
    }
    writeln!(sv, ");").unwrap();
    sv.push_str(&decls);
    sv.push_str(&assigns);
    if !seq_step.is_empty() {
        writeln!(sv, "  always_ff @(posedge clk) begin").unwrap();
        writeln!(sv, "    if (rst) begin").unwrap();
        sv.push_str(&seq_reset);
        writeln!(sv, "    end else if (_pipe_en) begin").unwrap();
        sv.push_str(&seq_step);
        writeln!(sv, "    end").unwrap();
        writeln!(sv, "  end").unwrap();
    }
    sv.push_str(&instances);
    sv.push_str(&out_stage);
    writeln!(sv, "endmodule").unwrap();

    EmittedPipelineSv {
        sv,
        used_primitives,
        signal_map,
    }
}

/// Emits the streaming wrapper around `{name}__core` for Calyx-backed
/// `hls pipeline`s (those containing loops, iterative division/sqrt, memory
/// accesses, stateful registers, or sub-calls). Latches scalar/packed data
/// inputs on `_core_start` so multi-cycle cores observe stable sample operands
/// after upstream advances, and uses a registered 2-entry output skid buffer
/// when `backpressure` is true.
pub fn emit_core_pipeline_wrapper(
    module: &HlsModuleIr,
    core_name: &str,
    backpressure: bool,
) -> String {
    let mut port_decls: Vec<(String, String, String)> = vec![
        ("input".to_owned(), "logic".to_owned(), "clk".to_owned()),
        ("input".to_owned(), "logic".to_owned(), "rst".to_owned()),
        (
            "input".to_owned(),
            "logic".to_owned(),
            "in_valid".to_owned(),
        ),
        (
            "output".to_owned(),
            "logic".to_owned(),
            "out_valid".to_owned(),
        ),
    ];
    if backpressure {
        port_decls.push((
            "output".to_owned(),
            "logic".to_owned(),
            "in_ready".to_owned(),
        ));
        port_decls.push((
            "input".to_owned(),
            "logic".to_owned(),
            "out_ready".to_owned(),
        ));
    }

    let mut data_inputs: Vec<(String, ScalarTy)> = Vec::new();
    let mut data_outputs: Vec<(String, u32)> = Vec::new();
    let mut mem_pass_ports: Vec<String> = Vec::new();
    for port in &module.ports {
        match port {
            HlsPort::Input { name, ty } => {
                port_decls.push(("input".to_owned(), sv_logic_ty(*ty), name.clone()));
                data_inputs.push((name.clone(), *ty));
            }
            HlsPort::Output { name, ty } => {
                port_decls.push(("output".to_owned(), sv_logic_ty(*ty), name.clone()));
                data_outputs.push((name.clone(), ty.total_bits().max(1)));
            }
            HlsPort::Mem {
                name,
                addr_width,
                elem_ty,
                ..
            } => {
                let aw = (*addr_width).max(1);
                let ew = elem_ty.total_bits().max(1);
                let a_ty = sv_logic_ty(ScalarTy::uint(aw));
                let e_ty = sv_logic_ty(ScalarTy::uint(ew));
                for (dir, ty_s, pname) in [
                    ("output", a_ty, format!("{name}_addr")),
                    ("input", e_ty.clone(), format!("{name}_rdata")),
                    ("output", e_ty, format!("{name}_wdata")),
                    ("output", "logic".to_owned(), format!("{name}_we")),
                    ("output", "logic".to_owned(), format!("{name}_ce")),
                ] {
                    port_decls.push((dir.to_owned(), ty_s, pname.clone()));
                    mem_pass_ports.push(pname);
                }
            }
        }
    }

    let mut out = String::new();
    writeln!(out, "module {} (", module.name).unwrap();
    for (idx, (dir, ty_s, name)) in port_decls.iter().enumerate() {
        let comma = if idx + 1 < port_decls.len() { "," } else { "" };
        writeln!(out, "  {dir} {ty_s} {name}{comma}").unwrap();
    }
    writeln!(out, ");").unwrap();

    writeln!(out, "  logic _core_start;").unwrap();
    writeln!(out, "  logic _core_busy;").unwrap();
    for (name, ty) in &data_inputs {
        let ty_s = sv_logic_ty(*ty);
        writeln!(out, "  {ty_s} _in_hold_{name};").unwrap();
        writeln!(out, "  {ty_s} _core_in_{name};").unwrap();
        writeln!(
            out,
            "  assign _core_in_{name} = _core_start ? {name} : _in_hold_{name};"
        )
        .unwrap();
    }
    if !data_inputs.is_empty() {
        writeln!(out, "  always_ff @(posedge clk) begin").unwrap();
        writeln!(out, "    if (rst) begin").unwrap();
        for (name, ty) in &data_inputs {
            let w = ty.total_bits().max(1);
            writeln!(out, "      _in_hold_{name} <= {w}'d0;").unwrap();
        }
        writeln!(out, "    end else if (_core_start) begin").unwrap();
        for (name, _) in &data_inputs {
            writeln!(out, "      _in_hold_{name} <= {name};").unwrap();
        }
        writeln!(out, "    end").unwrap();
        writeln!(out, "  end").unwrap();
    }

    if !backpressure {
        writeln!(out, "  assign _core_start = in_valid && !_core_busy;").unwrap();
        writeln!(out, "  {core_name} u_core (").unwrap();
        let mut conns: Vec<(String, String)> = vec![
            ("clk".to_owned(), "clk".to_owned()),
            ("rst".to_owned(), "rst".to_owned()),
            ("start".to_owned(), "_core_start".to_owned()),
            ("done".to_owned(), "out_valid".to_owned()),
            ("busy".to_owned(), "_core_busy".to_owned()),
        ];
        for (p, _) in &data_inputs {
            conns.push((p.clone(), format!("_core_in_{p}")));
        }
        for p in &mem_pass_ports {
            conns.push((p.clone(), p.clone()));
        }
        for (p, _) in &data_outputs {
            conns.push((p.clone(), p.clone()));
        }
        for (idx, (port, wire)) in conns.iter().enumerate() {
            let comma = if idx + 1 < conns.len() { "," } else { "" };
            writeln!(out, "    .{port}({wire}){comma}").unwrap();
        }
        writeln!(out, "  );").unwrap();
    } else {
        // Registered 2-entry skid buffer on core outputs.
        writeln!(out, "  logic _core_done;").unwrap();
        writeln!(out, "  logic _main_valid;").unwrap();
        writeln!(out, "  logic _skid_valid;").unwrap();
        for (name, w) in &data_outputs {
            let ty_s = sv_logic_ty(ScalarTy::uint(*w));
            writeln!(out, "  {ty_s} _core_{name};").unwrap();
            writeln!(out, "  {ty_s} _main_{name};").unwrap();
            writeln!(out, "  {ty_s} _skid_{name};").unwrap();
        }
        writeln!(out, "  assign in_ready = !_core_busy && !_skid_valid;").unwrap();
        writeln!(out, "  assign _core_start = in_valid && in_ready;").unwrap();
        writeln!(out, "  assign out_valid = _main_valid;").unwrap();
        for (name, _) in &data_outputs {
            writeln!(out, "  assign {name} = _main_{name};").unwrap();
        }
        writeln!(out, "  always_ff @(posedge clk) begin").unwrap();
        writeln!(out, "    if (rst) begin").unwrap();
        writeln!(out, "      _main_valid <= 1'b0;").unwrap();
        writeln!(out, "      _skid_valid <= 1'b0;").unwrap();
        for (name, w) in &data_outputs {
            writeln!(out, "      _main_{name} <= {w}'d0;").unwrap();
            writeln!(out, "      _skid_{name} <= {w}'d0;").unwrap();
        }
        writeln!(out, "    end else if (_skid_valid) begin").unwrap();
        writeln!(out, "      if (out_ready) begin").unwrap();
        writeln!(out, "        _main_valid <= 1'b1;").unwrap();
        writeln!(out, "        _skid_valid <= 1'b0;").unwrap();
        for (name, _) in &data_outputs {
            writeln!(out, "        _main_{name} <= _skid_{name};").unwrap();
        }
        writeln!(out, "      end").unwrap();
        writeln!(out, "    end else if (_main_valid && !out_ready) begin").unwrap();
        writeln!(out, "      if (_core_done) begin").unwrap();
        writeln!(out, "        _skid_valid <= 1'b1;").unwrap();
        for (name, _) in &data_outputs {
            writeln!(out, "        _skid_{name} <= _core_{name};").unwrap();
        }
        writeln!(out, "      end").unwrap();
        writeln!(out, "    end else begin").unwrap();
        writeln!(out, "      _main_valid <= _core_done;").unwrap();
        for (name, _) in &data_outputs {
            writeln!(out, "      _main_{name} <= _core_{name};").unwrap();
        }
        writeln!(out, "    end").unwrap();
        writeln!(out, "  end").unwrap();

        writeln!(out, "  {core_name} u_core (").unwrap();
        let mut conns: Vec<(String, String)> = vec![
            ("clk".to_owned(), "clk".to_owned()),
            ("rst".to_owned(), "rst".to_owned()),
            ("start".to_owned(), "_core_start".to_owned()),
            ("done".to_owned(), "_core_done".to_owned()),
            ("busy".to_owned(), "_core_busy".to_owned()),
        ];
        for (p, _) in &data_inputs {
            conns.push((p.clone(), format!("_core_in_{p}")));
        }
        for p in &mem_pass_ports {
            conns.push((p.clone(), p.clone()));
        }
        for (p, _) in &data_outputs {
            conns.push((p.clone(), format!("_core_{p}")));
        }
        for (idx, (port, wire)) in conns.iter().enumerate() {
            let comma = if idx + 1 < conns.len() { "," } else { "" };
            writeln!(out, "    .{port}({wire}){comma}").unwrap();
        }
        writeln!(out, "  );").unwrap();
    }

    writeln!(out, "endmodule").unwrap();
    out
}

/// Callback interface allowing [`lower_pipelined_for`] to access component
/// storage, local memories, and expression lowering inside `ModuleLowerer`.
pub(crate) struct PipeLowerCtx<'a, 'b> {
    pub builder: &'a mut Builder<'b>,
    pub id_counter: &'a mut usize,
    /// Map from Lucid var/port name -> `(is_input_port, cell_or_port, ScalarTy)`.
    pub vars: &'a HashMap<String, PipeVarBinding>,
    /// Local `seq_mem_d1` cells keyed by memory name.
    pub local_mems: &'a HashMap<String, RRC<Cell>>,
}

#[derive(Clone)]
pub(crate) enum PipeVarBinding {
    InputPort { name: String },
    Reg { cell: RRC<Cell>, ty: ScalarTy },
}

/// Lowers a modulo-scheduled `pipeline for` loop into an overlapped Calyx
/// control sequence (`init_grp` followed by a single multi-cycle `pipe_grp`
/// executing all `S` pipeline stages concurrently at initiation interval `II`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn lower_pipelined_for(
    ctx: &mut PipeLowerCtx<'_, '_>,
    dfg: &LoopDfg,
    sched: &ScheduledDfg,
    var_width: u32,
    trip_count: u64,
    start_const: u128,
    step_const: u128,
) -> Result<Control, CompileError> {
    if trip_count == 0 {
        return Ok(Control::empty());
    }
    let ii = sched.ii.max(1);
    let stages = sched.stage_count.max(1);
    let cnt_w = bits_needed(trip_count).max(1);
    let var_w = var_width.max(1);

    let one_1 = const_port(ctx.builder, ctx.id_counter, 1, 1);
    let zero_1 = const_port(ctx.builder, ctx.id_counter, 0, 1);

    // 1. Allocate pipeline control registers.
    let issue_reg = add_reg(ctx.builder, ctx.id_counter, "pf_issue", cnt_w);
    let cur_i_reg = add_reg(ctx.builder, ctx.id_counter, "pf_i", var_w);
    let ii_reg = if ii > 1 {
        Some(add_reg(
            ctx.builder,
            ctx.id_counter,
            "pf_ii",
            bits_needed(u64::from(ii)).max(1),
        ))
    } else {
        None
    };

    // Valid registers for stages `1..stages` (`stage 0` valid is combinational `launch`).
    let mut vregs: Vec<RRC<Cell>> = Vec::with_capacity(stages as usize);
    for s in 1..stages {
        vregs.push(add_reg(ctx.builder, ctx.id_counter, &format!("pf_v{s}"), 1));
    }

    // 2. Build 1-cycle init group resetting all pipeline state in parallel.
    let init_grp = ctx
        .builder
        .add_group(format!("pf_init_{}", next_id(ctx.id_counter)));
    {
        let mut init_asgns = Vec::new();
        let zero_cnt = const_port(ctx.builder, ctx.id_counter, 0, cnt_w);
        let start_p = const_port(ctx.builder, ctx.id_counter, start_const, var_w);
        init_asgns.push(ctx.builder.build_assignment(
            issue_reg.borrow().get("in"),
            zero_cnt,
            Guard::True,
        ));
        init_asgns.push(ctx.builder.build_assignment(
            issue_reg.borrow().get("write_en"),
            one_1.clone(),
            Guard::True,
        ));
        init_asgns.push(ctx.builder.build_assignment(
            cur_i_reg.borrow().get("in"),
            start_p,
            Guard::True,
        ));
        init_asgns.push(ctx.builder.build_assignment(
            cur_i_reg.borrow().get("write_en"),
            one_1.clone(),
            Guard::True,
        ));
        if let Some(ref iir) = ii_reg {
            let iw = bits_needed(u64::from(ii)).max(1);
            let zero_ii = const_port(ctx.builder, ctx.id_counter, 0, iw);
            init_asgns.push(ctx.builder.build_assignment(
                iir.borrow().get("in"),
                zero_ii,
                Guard::True,
            ));
            init_asgns.push(ctx.builder.build_assignment(
                iir.borrow().get("write_en"),
                one_1.clone(),
                Guard::True,
            ));
        }
        for vr in &vregs {
            init_asgns.push(ctx.builder.build_assignment(
                vr.borrow().get("in"),
                zero_1.clone(),
                Guard::True,
            ));
            init_asgns.push(ctx.builder.build_assignment(
                vr.borrow().get("write_en"),
                one_1.clone(),
                Guard::True,
            ));
        }
        init_asgns.push(ctx.builder.build_assignment(
            init_grp.borrow().get("done"),
            issue_reg.borrow().get("done"),
            Guard::True,
        ));
        init_grp.borrow_mut().assignments.extend(init_asgns);
    }

    // 3. Build overlapped multi-cycle pipeline group `pipe_grp`.
    let pipe_grp = ctx
        .builder
        .add_group(format!("pf_pipe_{}", next_id(ctx.id_counter)));
    let mut assigns: Vec<Assignment<Nothing>> = Vec::new();

    // `has_more = issue_reg.out < trip_count`
    // Placed in `continuous_assignments` so `pipe_grp[done]` NEVER forms a
    // combinational feedback loop through `pipe_grp[go]`.
    let lt_cnt = ctx.builder.add_primitive(
        format!("pf_lt_{}", next_id(ctx.id_counter)),
        "std_lt",
        &[u64::from(cnt_w)],
    );
    let trip_p = const_port(ctx.builder, ctx.id_counter, u128::from(trip_count), cnt_w);
    let a_lt_l = ctx.builder.build_assignment(
        lt_cnt.borrow().get("left"),
        issue_reg.borrow().get("out"),
        Guard::True,
    );
    let a_lt_r = ctx
        .builder
        .build_assignment(lt_cnt.borrow().get("right"), trip_p, Guard::True);
    ctx.builder
        .component
        .continuous_assignments
        .extend([a_lt_l, a_lt_r]);
    let has_more = lt_cnt.borrow().get("out");

    // `launch = has_more && (ii_reg == 0)` (or just `has_more` when II == 1).
    let launch = if let Some(ref iir) = ii_reg {
        let iw = bits_needed(u64::from(ii)).max(1);
        let eq0 = ctx.builder.add_primitive(
            format!("pf_ii0_{}", next_id(ctx.id_counter)),
            "std_eq",
            &[u64::from(iw)],
        );
        let z_ii = const_port(ctx.builder, ctx.id_counter, 0, iw);
        assigns.push(ctx.builder.build_assignment(
            eq0.borrow().get("left"),
            iir.borrow().get("out"),
            Guard::True,
        ));
        assigns.push(ctx.builder.build_assignment(
            eq0.borrow().get("right"),
            z_ii.clone(),
            Guard::True,
        ));
        let and_l = ctx.builder.add_primitive(
            format!("pf_lch_{}", next_id(ctx.id_counter)),
            "std_and",
            &[1],
        );
        assigns.push(ctx.builder.build_assignment(
            and_l.borrow().get("left"),
            has_more.clone(),
            Guard::True,
        ));
        assigns.push(ctx.builder.build_assignment(
            and_l.borrow().get("right"),
            eq0.borrow().get("out"),
            Guard::True,
        ));

        // Update ii_cnt: `(ii_cnt == II - 1) ? 0 : ii_cnt + 1`.
        let eq_max = ctx.builder.add_primitive(
            format!("pf_iim_{}", next_id(ctx.id_counter)),
            "std_eq",
            &[u64::from(iw)],
        );
        let max_ii = const_port(ctx.builder, ctx.id_counter, u128::from(ii - 1), iw);
        assigns.push(ctx.builder.build_assignment(
            eq_max.borrow().get("left"),
            iir.borrow().get("out"),
            Guard::True,
        ));
        assigns.push(ctx.builder.build_assignment(
            eq_max.borrow().get("right"),
            max_ii,
            Guard::True,
        ));
        let add_ii = ctx.builder.add_primitive(
            format!("pf_iia_{}", next_id(ctx.id_counter)),
            "std_add",
            &[u64::from(iw)],
        );
        let one_ii = const_port(ctx.builder, ctx.id_counter, 1, iw);
        assigns.push(ctx.builder.build_assignment(
            add_ii.borrow().get("left"),
            iir.borrow().get("out"),
            Guard::True,
        ));
        assigns.push(ctx.builder.build_assignment(
            add_ii.borrow().get("right"),
            one_ii,
            Guard::True,
        ));
        let mux_ii = ctx.builder.add_primitive(
            format!("pf_iix_{}", next_id(ctx.id_counter)),
            "std_mux",
            &[u64::from(iw)],
        );
        assigns.push(ctx.builder.build_assignment(
            mux_ii.borrow().get("cond"),
            eq_max.borrow().get("out"),
            Guard::True,
        ));
        assigns.push(
            ctx.builder
                .build_assignment(mux_ii.borrow().get("tru"), z_ii, Guard::True),
        );
        assigns.push(ctx.builder.build_assignment(
            mux_ii.borrow().get("fal"),
            add_ii.borrow().get("out"),
            Guard::True,
        ));
        assigns.push(ctx.builder.build_assignment(
            iir.borrow().get("in"),
            mux_ii.borrow().get("out"),
            Guard::True,
        ));
        assigns.push(ctx.builder.build_assignment(
            iir.borrow().get("write_en"),
            one_1.clone(),
            Guard::True,
        ));

        and_l.borrow().get("out")
    } else {
        has_more.clone()
    };

    // Increment `issue_reg` and `cur_i_reg` on every `launch`.
    let add_cnt = ctx.builder.add_primitive(
        format!("pf_cinc_{}", next_id(ctx.id_counter)),
        "std_add",
        &[u64::from(cnt_w)],
    );
    let one_cnt = const_port(ctx.builder, ctx.id_counter, 1, cnt_w);
    assigns.push(ctx.builder.build_assignment(
        add_cnt.borrow().get("left"),
        issue_reg.borrow().get("out"),
        Guard::True,
    ));
    assigns.push(
        ctx.builder
            .build_assignment(add_cnt.borrow().get("right"), one_cnt, Guard::True),
    );
    assigns.push(ctx.builder.build_assignment(
        issue_reg.borrow().get("in"),
        add_cnt.borrow().get("out"),
        Guard::port(launch.clone()),
    ));
    assigns.push(ctx.builder.build_assignment(
        issue_reg.borrow().get("write_en"),
        one_1.clone(),
        Guard::port(launch.clone()),
    ));

    let add_i = ctx.builder.add_primitive(
        format!("pf_iinc_{}", next_id(ctx.id_counter)),
        "std_add",
        &[u64::from(var_w)],
    );
    let step_p = const_port(ctx.builder, ctx.id_counter, step_const, var_w);
    assigns.push(ctx.builder.build_assignment(
        add_i.borrow().get("left"),
        cur_i_reg.borrow().get("out"),
        Guard::True,
    ));
    assigns.push(
        ctx.builder
            .build_assignment(add_i.borrow().get("right"), step_p, Guard::True),
    );
    assigns.push(ctx.builder.build_assignment(
        cur_i_reg.borrow().get("in"),
        add_i.borrow().get("out"),
        Guard::port(launch.clone()),
    ));
    assigns.push(ctx.builder.build_assignment(
        cur_i_reg.borrow().get("write_en"),
        one_1.clone(),
        Guard::port(launch.clone()),
    ));

    // Stage valid ports `stage_valid[0..stages]`.
    let mut stage_valid: Vec<RRC<Port>> = Vec::with_capacity(stages as usize);
    stage_valid.push(launch.clone());
    for (idx, vr) in vregs.iter().enumerate() {
        let prev_v = stage_valid[idx].clone();
        assigns.push(
            ctx.builder
                .build_assignment(vr.borrow().get("in"), prev_v, Guard::True),
        );
        assigns.push(ctx.builder.build_assignment(
            vr.borrow().get("write_en"),
            one_1.clone(),
            Guard::True,
        ));
        stage_valid.push(vr.borrow().get("out"));
    }

    // Termination condition: `pipe_done = !has_more && !v[1] && ... && !v[stages-1]`.
    // Built in `continuous_assignments` so `pipe_grp[done]` is purely a function
    // of registered state (`issue_reg` + `vregs`) with zero feedback loop!
    let mut busy_port = has_more;
    for v_port in stage_valid.iter().skip(1) {
        let or_c = ctx.builder.add_primitive(
            format!("pf_bor_{}", next_id(ctx.id_counter)),
            "std_or",
            &[1],
        );
        let a_l = ctx
            .builder
            .build_assignment(or_c.borrow().get("left"), busy_port, Guard::True);
        let a_r =
            ctx.builder
                .build_assignment(or_c.borrow().get("right"), v_port.clone(), Guard::True);
        ctx.builder
            .component
            .continuous_assignments
            .extend([a_l, a_r]);
        busy_port = or_c.borrow().get("out");
    }
    let not_busy = ctx.builder.add_primitive(
        format!("pf_done_{}", next_id(ctx.id_counter)),
        "std_not",
        &[1],
    );
    let a_nb = ctx
        .builder
        .build_assignment(not_busy.borrow().get("in"), busy_port, Guard::True);
    ctx.builder.component.continuous_assignments.push(a_nb);
    assigns.push(ctx.builder.build_assignment(
        pipe_grp.borrow().get("done"),
        not_busy.borrow().get("out"),
        Guard::True,
    ));

    // 4. Lower every DFG node into Calyx cells inside `pipe_grp`.
    let mut prod_port: Vec<Option<RRC<Port>>> = vec![None; dfg.nodes.len()];
    let mut prod_stage: Vec<u32> = vec![0; dfg.nodes.len()];
    let mut stage_regs: HashMap<(NodeId, u32), RRC<Port>> = HashMap::new();

    for node in &dfg.nodes {
        let id = node.id;
        let st = sched.node_stage[id];
        let w = node.ty.total_bits().max(1);
        prod_stage[id] = st + node.latency;

        match &node.op {
            NodeOp::Const(val) => {
                prod_port[id] = Some(const_port(ctx.builder, ctx.id_counter, *val, w));
            }
            NodeOp::LoopVar { .. } => {
                prod_port[id] = Some(cur_i_reg.borrow().get("out"));
                prod_stage[id] = 0;
            }
            NodeOp::InvariantRead { name } | NodeOp::RecRead { var: name } => {
                let Some(binding) = ctx.vars.get(name) else {
                    return Err(CompileError::Emit(format!(
                        "unresolved pipeline variable `{name}`"
                    )));
                };
                let port = match binding {
                    PipeVarBinding::InputPort { name, .. } => {
                        ctx.builder.component.signature.borrow().get(name.as_str())
                    }
                    PipeVarBinding::Reg { cell, .. } => cell.borrow().get("out"),
                };
                prod_port[id] = Some(port);
                // `RecRead` reads `V_<var>.out` directly in its scheduled stage `st`.
                prod_stage[id] = st;
            }
            NodeOp::MemRead {
                name,
                is_port,
                addr_width,
                index,
                ..
            } => {
                let idx_p = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *index,
                    st,
                    &one_1,
                )?;
                let addr_p = emit_calyx_cast(
                    ctx.builder,
                    ctx.id_counter,
                    idx_p,
                    dfg.nodes[*index].ty,
                    ScalarTy::uint(*addr_width),
                    &mut assigns,
                );
                let g_v = Guard::port(stage_valid[st as usize].clone());
                if *is_port {
                    let this = ctx.builder.component.signature.clone();
                    assigns.push(ctx.builder.build_assignment(
                        this.borrow().get(format!("{name}_addr").as_str()),
                        addr_p,
                        g_v.clone(),
                    ));
                    assigns.push(ctx.builder.build_assignment(
                        this.borrow().get(format!("{name}_we").as_str()),
                        zero_1.clone(),
                        g_v.clone(),
                    ));
                    assigns.push(ctx.builder.build_assignment(
                        this.borrow().get(format!("{name}_ce").as_str()),
                        one_1.clone(),
                        g_v,
                    ));
                    prod_port[id] = Some(this.borrow().get(format!("{name}_rdata").as_str()));
                } else {
                    let mem_cell = ctx.local_mems.get(name).cloned().ok_or_else(|| {
                        CompileError::Emit(format!("unknown local mem `{name}` in pipeline"))
                    })?;
                    assigns.push(ctx.builder.build_assignment(
                        mem_cell.borrow().get("addr0"),
                        addr_p,
                        g_v.clone(),
                    ));
                    assigns.push(ctx.builder.build_assignment(
                        mem_cell.borrow().get("write_en"),
                        zero_1.clone(),
                        g_v.clone(),
                    ));
                    assigns.push(ctx.builder.build_assignment(
                        mem_cell.borrow().get("content_en"),
                        one_1.clone(),
                        g_v,
                    ));
                    prod_port[id] = Some(mem_cell.borrow().get("read_data"));
                }
            }
            NodeOp::MemWrite {
                name,
                is_port,
                addr_width,
                index,
                value,
                ..
            } => {
                let idx_p = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *index,
                    st,
                    &one_1,
                )?;
                let val_p = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *value,
                    st,
                    &one_1,
                )?;
                let addr_p = emit_calyx_cast(
                    ctx.builder,
                    ctx.id_counter,
                    idx_p,
                    dfg.nodes[*index].ty,
                    ScalarTy::uint(*addr_width),
                    &mut assigns,
                );
                let data_p = emit_calyx_cast(
                    ctx.builder,
                    ctx.id_counter,
                    val_p,
                    dfg.nodes[*value].ty,
                    node.ty,
                    &mut assigns,
                );
                let g_v = Guard::port(stage_valid[st as usize].clone());
                if *is_port {
                    let this = ctx.builder.component.signature.clone();
                    assigns.push(ctx.builder.build_assignment(
                        this.borrow().get(format!("{name}_addr").as_str()),
                        addr_p,
                        g_v.clone(),
                    ));
                    assigns.push(ctx.builder.build_assignment(
                        this.borrow().get(format!("{name}_wdata").as_str()),
                        data_p,
                        g_v.clone(),
                    ));
                    assigns.push(ctx.builder.build_assignment(
                        this.borrow().get(format!("{name}_we").as_str()),
                        one_1.clone(),
                        g_v.clone(),
                    ));
                    assigns.push(ctx.builder.build_assignment(
                        this.borrow().get(format!("{name}_ce").as_str()),
                        one_1.clone(),
                        g_v,
                    ));
                } else {
                    let mem_cell = ctx.local_mems.get(name).cloned().ok_or_else(|| {
                        CompileError::Emit(format!("unknown local mem `{name}` in pipeline"))
                    })?;
                    assigns.push(ctx.builder.build_assignment(
                        mem_cell.borrow().get("addr0"),
                        addr_p,
                        g_v.clone(),
                    ));
                    assigns.push(ctx.builder.build_assignment(
                        mem_cell.borrow().get("write_data"),
                        data_p,
                        g_v.clone(),
                    ));
                    assigns.push(ctx.builder.build_assignment(
                        mem_cell.borrow().get("write_en"),
                        one_1.clone(),
                        g_v.clone(),
                    ));
                    assigns.push(ctx.builder.build_assignment(
                        mem_cell.borrow().get("content_en"),
                        one_1.clone(),
                        g_v,
                    ));
                }
            }
            NodeOp::Slice { expr, low, high } => {
                let src_p = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *expr,
                    st,
                    &one_1,
                )?;
                let in_w = dfg.nodes[*expr].ty.total_bits().max(1);
                let clamped_hi = (*high).min(in_w.saturating_sub(1));
                let clamped_lo = (*low).min(clamped_hi);
                let out_w = (clamped_hi - clamped_lo + 1).max(1);
                let sl = ctx.builder.add_primitive(
                    format!("pf_sl_{}", next_id(ctx.id_counter)),
                    "std_bit_slice",
                    &[
                        u64::from(in_w),
                        u64::from(clamped_lo),
                        u64::from(clamped_hi),
                        u64::from(out_w),
                    ],
                );
                assigns.push(ctx.builder.build_assignment(
                    sl.borrow().get("in"),
                    src_p,
                    Guard::True,
                ));
                prod_port[id] = Some(sl.borrow().get("out"));
            }
            NodeOp::DynSlice {
                expr,
                offset,
                width,
            } => {
                let src_p = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *expr,
                    st,
                    &one_1,
                )?;
                let off_p = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *offset,
                    st,
                    &one_1,
                )?;
                let in_w = dfg.nodes[*expr].ty.total_bits().max(1);
                let off_cast = emit_calyx_cast(
                    ctx.builder,
                    ctx.id_counter,
                    off_p,
                    dfg.nodes[*offset].ty,
                    ScalarTy::uint(in_w),
                    &mut assigns,
                );
                let rsh = ctx.builder.add_primitive(
                    format!("pf_ds_{}", next_id(ctx.id_counter)),
                    "std_rsh",
                    &[u64::from(in_w)],
                );
                assigns.push(ctx.builder.build_assignment(
                    rsh.borrow().get("left"),
                    src_p,
                    Guard::True,
                ));
                assigns.push(ctx.builder.build_assignment(
                    rsh.borrow().get("right"),
                    off_cast,
                    Guard::True,
                ));
                let out_p = resize_bits(
                    ctx.builder,
                    ctx.id_counter,
                    rsh.borrow().get("out"),
                    in_w,
                    (*width).max(1),
                    false,
                    &mut assigns,
                );
                prod_port[id] = Some(out_p);
            }
            NodeOp::Concat { parts } => {
                let mut acc_p = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    parts[0],
                    st,
                    &one_1,
                )?;
                let mut acc_w = dfg.nodes[parts[0]].ty.total_bits().max(1);
                for &part_id in &parts[1..] {
                    let rp = pipe_val_at(
                        ctx.builder,
                        ctx.id_counter,
                        dfg,
                        &prod_port,
                        &prod_stage,
                        &mut stage_regs,
                        &mut assigns,
                        part_id,
                        st,
                        &one_1,
                    )?;
                    let rw = dfg.nodes[part_id].ty.total_bits().max(1);
                    let cat = ctx.builder.add_primitive(
                        format!("pf_cat_{}", next_id(ctx.id_counter)),
                        "std_cat",
                        &[u64::from(acc_w), u64::from(rw), u64::from(acc_w + rw)],
                    );
                    assigns.push(ctx.builder.build_assignment(
                        cat.borrow().get("left"),
                        acc_p,
                        Guard::True,
                    ));
                    assigns.push(ctx.builder.build_assignment(
                        cat.borrow().get("right"),
                        rp,
                        Guard::True,
                    ));
                    acc_p = cat.borrow().get("out");
                    acc_w += rw;
                }
                prod_port[id] = Some(acc_p);
            }
            NodeOp::Bitcast { expr } => {
                let src_p = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *expr,
                    st,
                    &one_1,
                )?;
                let resized = resize_bits(
                    ctx.builder,
                    ctx.id_counter,
                    src_p,
                    dfg.nodes[*expr].ty.total_bits().max(1),
                    node.ty.total_bits().max(1),
                    false,
                    &mut assigns,
                );
                prod_port[id] = Some(resized);
            }
            NodeOp::Cast { expr } => {
                let src_p = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *expr,
                    st,
                    &one_1,
                )?;
                let casted = emit_calyx_cast(
                    ctx.builder,
                    ctx.id_counter,
                    src_p,
                    dfg.nodes[*expr].ty,
                    node.ty,
                    &mut assigns,
                );
                prod_port[id] = Some(casted);
            }
            NodeOp::Unary { op, expr } => {
                let src_p = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *expr,
                    st,
                    &one_1,
                )?;
                let in_ty = dfg.nodes[*expr].ty;
                let out_p = emit_calyx_unary(
                    ctx.builder,
                    ctx.id_counter,
                    *op,
                    src_p,
                    in_ty,
                    node.ty,
                    &mut assigns,
                );
                prod_port[id] = Some(out_p);
            }
            NodeOp::Binary { op, lhs, rhs } => {
                let lp = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *lhs,
                    st,
                    &one_1,
                )?;
                let rp = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *rhs,
                    st,
                    &one_1,
                )?;
                let out_p = emit_calyx_binary(
                    ctx.builder,
                    ctx.id_counter,
                    *op,
                    lp,
                    dfg.nodes[*lhs].ty,
                    rp,
                    dfg.nodes[*rhs].ty,
                    node.ty,
                    &mut assigns,
                )?;
                prod_port[id] = Some(out_p);
            }
            NodeOp::FpNeg { fmt, expr } => {
                let src_p = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *expr,
                    st,
                    &one_1,
                )?;
                let prim = format!("std_{}_neg", fmt.prim_prefix());
                let cell = ctx.builder.add_primitive(
                    format!("pf_fneg_{}", next_id(ctx.id_counter)),
                    prim.as_str(),
                    &[],
                );
                assigns.push(ctx.builder.build_assignment(
                    cell.borrow().get("in"),
                    src_p,
                    Guard::True,
                ));
                prod_port[id] = Some(cell.borrow().get("out"));
            }
            NodeOp::FpCmp { op, fmt, lhs, rhs } => {
                let lp = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *lhs,
                    st,
                    &one_1,
                )?;
                let rp = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *rhs,
                    st,
                    &one_1,
                )?;
                let prim = fp_cmp_prim(*fmt, *op);
                let cell = ctx.builder.add_primitive(
                    format!("pf_fcmp_{}", next_id(ctx.id_counter)),
                    prim.as_str(),
                    &[],
                );
                assigns.push(ctx.builder.build_assignment(
                    cell.borrow().get("left"),
                    lp,
                    Guard::True,
                ));
                assigns.push(ctx.builder.build_assignment(
                    cell.borrow().get("right"),
                    rp,
                    Guard::True,
                ));
                prod_port[id] = Some(cell.borrow().get("out"));
            }
            NodeOp::PipeFp {
                op, fmt, lhs, rhs, ..
            } => {
                let lp = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *lhs,
                    st,
                    &one_1,
                )?;
                let rp = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *rhs,
                    st,
                    &one_1,
                )?;
                let prim = fp_pipe_prim(*fmt, *op);
                let cell = ctx.builder.add_primitive(
                    format!("pf_fp_{}", next_id(ctx.id_counter)),
                    prim.as_str(),
                    &[],
                );
                assigns.push(ctx.builder.build_assignment(
                    cell.borrow().get("en"),
                    one_1.clone(),
                    Guard::True,
                ));
                assigns.push(ctx.builder.build_assignment(
                    cell.borrow().get("left"),
                    lp,
                    Guard::True,
                ));
                assigns.push(ctx.builder.build_assignment(
                    cell.borrow().get("right"),
                    rp,
                    Guard::True,
                ));
                prod_port[id] = Some(cell.borrow().get("out"));
            }
            NodeOp::PipeMul {
                lhs,
                rhs,
                stages: m_stages,
            } => {
                let lp = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *lhs,
                    st,
                    &one_1,
                )?;
                let rp = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *rhs,
                    st,
                    &one_1,
                )?;
                let lt = dfg.nodes[*lhs].ty;
                let rt = dfg.nodes[*rhs].ty;
                let is_signed = lt.is_signed() || rt.is_signed() || node.ty.is_signed();
                let shift = (lt.frac_bits() + rt.frac_bits()).saturating_sub(node.ty.frac_bits());
                let full_w = lt
                    .total_bits()
                    .saturating_add(rt.total_bits())
                    .max(w.saturating_add(shift))
                    .max(1);
                let l_wide = resize_bits(
                    ctx.builder,
                    ctx.id_counter,
                    lp,
                    lt.total_bits().max(1),
                    full_w,
                    lt.is_signed(),
                    &mut assigns,
                );
                let r_wide = resize_bits(
                    ctx.builder,
                    ctx.id_counter,
                    rp,
                    rt.total_bits().max(1),
                    full_w,
                    rt.is_signed(),
                    &mut assigns,
                );
                let prim = if is_signed {
                    "alchitry_pipe_smult"
                } else {
                    "alchitry_pipe_mult"
                };
                let mult = ctx.builder.add_primitive(
                    format!("pf_mul_{}", next_id(ctx.id_counter)),
                    prim,
                    &[u64::from(full_w), u64::from(*m_stages)],
                );
                assigns.push(ctx.builder.build_assignment(
                    mult.borrow().get("en"),
                    one_1.clone(),
                    Guard::True,
                ));
                assigns.push(ctx.builder.build_assignment(
                    mult.borrow().get("left"),
                    l_wide,
                    Guard::True,
                ));
                assigns.push(ctx.builder.build_assignment(
                    mult.borrow().get("right"),
                    r_wide,
                    Guard::True,
                ));
                let raw_out = mult.borrow().get("out");
                let out_p = if shift == 0 {
                    resize_bits(
                        ctx.builder,
                        ctx.id_counter,
                        raw_out,
                        full_w,
                        w,
                        is_signed,
                        &mut assigns,
                    )
                } else {
                    let hi = (shift + w - 1).min(full_w - 1);
                    let lo = shift.min(hi);
                    let sl = ctx.builder.add_primitive(
                        format!("pf_msl_{}", next_id(ctx.id_counter)),
                        "std_bit_slice",
                        &[
                            u64::from(full_w),
                            u64::from(lo),
                            u64::from(hi),
                            u64::from(hi - lo + 1),
                        ],
                    );
                    assigns.push(ctx.builder.build_assignment(
                        sl.borrow().get("in"),
                        raw_out,
                        Guard::True,
                    ));
                    resize_bits(
                        ctx.builder,
                        ctx.id_counter,
                        sl.borrow().get("out"),
                        hi - lo + 1,
                        w,
                        is_signed,
                        &mut assigns,
                    )
                };
                prod_port[id] = Some(out_p);
            }
            NodeOp::Mux { cond, tru, fal } => {
                let cp = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *cond,
                    st,
                    &one_1,
                )?;
                let tp = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *tru,
                    st,
                    &one_1,
                )?;
                let fp = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *fal,
                    st,
                    &one_1,
                )?;
                let bcond = emit_calyx_bool(
                    ctx.builder,
                    ctx.id_counter,
                    cp,
                    dfg.nodes[*cond].ty,
                    &mut assigns,
                );
                let t_c = emit_calyx_cast(
                    ctx.builder,
                    ctx.id_counter,
                    tp,
                    dfg.nodes[*tru].ty,
                    node.ty,
                    &mut assigns,
                );
                let f_c = emit_calyx_cast(
                    ctx.builder,
                    ctx.id_counter,
                    fp,
                    dfg.nodes[*fal].ty,
                    node.ty,
                    &mut assigns,
                );
                let mux = ctx.builder.add_primitive(
                    format!("pf_mux_{}", next_id(ctx.id_counter)),
                    "std_mux",
                    &[u64::from(w)],
                );
                assigns.push(ctx.builder.build_assignment(
                    mux.borrow().get("cond"),
                    bcond,
                    Guard::True,
                ));
                assigns.push(ctx.builder.build_assignment(
                    mux.borrow().get("tru"),
                    t_c,
                    Guard::True,
                ));
                assigns.push(ctx.builder.build_assignment(
                    mux.borrow().get("fal"),
                    f_c,
                    Guard::True,
                ));
                prod_port[id] = Some(mux.borrow().get("out"));
            }
            NodeOp::RecWrite { var, value } | NodeOp::OutputWrite { name: var, value } => {
                let Some(PipeVarBinding::Reg { cell, ty: reg_ty }) = ctx.vars.get(var) else {
                    return Err(CompileError::Emit(format!(
                        "pipeline write target `{var}` is not a mutable register"
                    )));
                };
                let val_p = pipe_val_at(
                    ctx.builder,
                    ctx.id_counter,
                    dfg,
                    &prod_port,
                    &prod_stage,
                    &mut stage_regs,
                    &mut assigns,
                    *value,
                    st,
                    &one_1,
                )?;
                let casted = emit_calyx_cast(
                    ctx.builder,
                    ctx.id_counter,
                    val_p,
                    dfg.nodes[*value].ty,
                    *reg_ty,
                    &mut assigns,
                );
                let g_v = Guard::port(stage_valid[st as usize].clone());
                assigns.push(ctx.builder.build_assignment(
                    cell.borrow().get("in"),
                    casted,
                    g_v.clone(),
                ));
                assigns.push(ctx.builder.build_assignment(
                    cell.borrow().get("write_en"),
                    one_1.clone(),
                    g_v,
                ));
            }
        }
    }

    pipe_grp.borrow_mut().assignments.extend(assigns);

    Ok(Control::seq(vec![
        Control::enable(init_grp),
        Control::enable(pipe_grp),
    ]))
}

/// Checks if an expression is a compile-time constant integer (`HlsExpr::Const`).
pub(crate) fn const_u128(expr: &HlsExpr) -> Option<u128> {
    match expr {
        HlsExpr::Const { value, .. } => Some(*value),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Internal helpers for Calyx IR pipeline generation
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn pipe_val_at(
    builder: &mut Builder<'_>,
    id_counter: &mut usize,
    dfg: &LoopDfg,
    prod_port: &[Option<RRC<Port>>],
    prod_stage: &[u32],
    stage_regs: &mut HashMap<(NodeId, u32), RRC<Port>>,
    assigns: &mut Vec<Assignment<Nothing>>,
    node_id: NodeId,
    target_stage: u32,
    one_1: &RRC<Port>,
) -> Result<RRC<Port>, CompileError> {
    let base = prod_port[node_id]
        .clone()
        .ok_or_else(|| CompileError::Emit(format!("pipeline node {node_id} has no output port")))?;
    let node = &dfg.nodes[node_id];
    if matches!(node.op, NodeOp::Const(_) | NodeOp::InvariantRead { .. }) {
        return Ok(base);
    }
    let p_stage = prod_stage[node_id];
    if target_stage <= p_stage {
        return Ok(base);
    }
    let w = node.ty.total_bits().max(1);
    let mut cur = base;
    for st in (p_stage + 1)..=target_stage {
        if let Some(existing) = stage_regs.get(&(node_id, st)) {
            cur = existing.clone();
        } else {
            let reg = add_reg(builder, id_counter, &format!("pf_r{node_id}_s{st}"), w);
            assigns.push(builder.build_assignment(reg.borrow().get("in"), cur, Guard::True));
            assigns.push(builder.build_assignment(
                reg.borrow().get("write_en"),
                one_1.clone(),
                Guard::True,
            ));
            let out_p = reg.borrow().get("out");
            stage_regs.insert((node_id, st), out_p.clone());
            cur = out_p;
        }
    }
    Ok(cur)
}

fn next_id(counter: &mut usize) -> usize {
    let id = *counter;
    *counter += 1;
    id
}

fn bits_needed(n: u64) -> u32 {
    if n == 0 { 1 } else { 64 - n.leading_zeros() }
}

fn const_port(
    builder: &mut Builder<'_>,
    id_counter: &mut usize,
    value: u128,
    width: u32,
) -> RRC<Port> {
    let w = width.clamp(1, 64);
    let mask = if w == 64 { u64::MAX } else { (1u64 << w) - 1 };
    let cell = builder.add_constant((value as u64) & mask, u64::from(w));
    let _ = id_counter;
    cell.borrow().get("out")
}

fn add_reg(
    builder: &mut Builder<'_>,
    id_counter: &mut usize,
    prefix: &str,
    width: u32,
) -> RRC<Cell> {
    builder.add_primitive(
        format!("{prefix}_{}", next_id(id_counter)),
        "std_reg",
        &[u64::from(width.max(1))],
    )
}

fn resize_bits(
    builder: &mut Builder<'_>,
    id_counter: &mut usize,
    port: RRC<Port>,
    src_w: u32,
    dst_w: u32,
    signed: bool,
    assigns: &mut Vec<Assignment<Nothing>>,
) -> RRC<Port> {
    let sw = src_w.max(1);
    let dw = dst_w.max(1);
    if sw == dw {
        return port;
    }
    let prim = if dw < sw {
        "std_slice"
    } else if signed {
        "std_signext"
    } else {
        "std_pad"
    };
    let cell = builder.add_primitive(
        format!("pf_rsz_{}", next_id(id_counter)),
        prim,
        &[u64::from(sw), u64::from(dw)],
    );
    assigns.push(builder.build_assignment(cell.borrow().get("in"), port, Guard::True));
    cell.borrow().get("out")
}

fn emit_calyx_cast(
    builder: &mut Builder<'_>,
    id_counter: &mut usize,
    port: RRC<Port>,
    src_ty: ScalarTy,
    dst_ty: ScalarTy,
    assigns: &mut Vec<Assignment<Nothing>>,
) -> RRC<Port> {
    if src_ty == dst_ty {
        return port;
    }
    match (src_ty, dst_ty) {
        (ScalarTy::Float(s), ScalarTy::Float(d)) => {
            let prim = format!("std_{}_to_{}", s.prim_prefix(), d.prim_prefix());
            let cell = builder.add_primitive(
                format!("pf_fcast_{}", next_id(id_counter)),
                prim.as_str(),
                &[],
            );
            assigns.push(builder.build_assignment(cell.borrow().get("in"), port, Guard::True));
            return cell.borrow().get("out");
        }
        (ScalarTy::Int { .. } | ScalarTy::Fixed { .. }, ScalarTy::Float(d)) => {
            let prim = format!("std_int_to_{}", d.prim_prefix());
            let cell = builder.add_primitive(
                format!("pf_i2f_{}", next_id(id_counter)),
                prim.as_str(),
                &[
                    u64::from(src_ty.total_bits().max(1)),
                    u64::from(src_ty.is_signed()),
                    u64::from(src_ty.frac_bits()),
                ],
            );
            assigns.push(builder.build_assignment(cell.borrow().get("in"), port, Guard::True));
            return cell.borrow().get("out");
        }
        (ScalarTy::Float(s), ScalarTy::Int { .. } | ScalarTy::Fixed { .. }) => {
            let prim = format!("std_{}_to_int", s.prim_prefix());
            let cell = builder.add_primitive(
                format!("pf_f2i_{}", next_id(id_counter)),
                prim.as_str(),
                &[
                    u64::from(dst_ty.total_bits().max(1)),
                    u64::from(dst_ty.is_signed()),
                    u64::from(dst_ty.frac_bits()),
                ],
            );
            assigns.push(builder.build_assignment(cell.borrow().get("in"), port, Guard::True));
            return cell.borrow().get("out");
        }
        _ => {}
    }

    let mut cur_p = port;
    let mut cur_w = src_ty.total_bits().max(1);
    let dst_w = dst_ty.total_bits().max(1);
    let sf = src_ty.frac_bits();
    let df = dst_ty.frac_bits();

    if sf != df {
        let work_w = cur_w.max(dst_w);
        cur_p = resize_bits(
            builder,
            id_counter,
            cur_p,
            cur_w,
            work_w,
            src_ty.is_signed(),
            assigns,
        );
        cur_w = work_w;
        if df > sf {
            let sh = builder.add_primitive(
                format!("pf_fshl_{}", next_id(id_counter)),
                "std_lsh",
                &[u64::from(work_w)],
            );
            let amt = const_port(builder, id_counter, u128::from(df - sf), work_w);
            assigns.push(builder.build_assignment(sh.borrow().get("left"), cur_p, Guard::True));
            assigns.push(builder.build_assignment(sh.borrow().get("right"), amt, Guard::True));
            cur_p = sh.borrow().get("out");
        } else {
            let prim = if src_ty.is_signed() {
                "std_srsh"
            } else {
                "std_rsh"
            };
            let sh = builder.add_primitive(
                format!("pf_fshr_{}", next_id(id_counter)),
                prim,
                &[u64::from(work_w)],
            );
            let amt = const_port(builder, id_counter, u128::from(sf - df), work_w);
            assigns.push(builder.build_assignment(sh.borrow().get("left"), cur_p, Guard::True));
            assigns.push(builder.build_assignment(sh.borrow().get("right"), amt, Guard::True));
            cur_p = sh.borrow().get("out");
        }
    }

    resize_bits(
        builder,
        id_counter,
        cur_p,
        cur_w,
        dst_w,
        src_ty.is_signed(),
        assigns,
    )
}

fn emit_calyx_bool(
    builder: &mut Builder<'_>,
    id_counter: &mut usize,
    port: RRC<Port>,
    ty: ScalarTy,
    assigns: &mut Vec<Assignment<Nothing>>,
) -> RRC<Port> {
    let w = ty.total_bits().max(1);
    if w == 1 {
        return port;
    }
    let neq = builder.add_primitive(
        format!("pf_bool_{}", next_id(id_counter)),
        "std_neq",
        &[u64::from(w)],
    );
    let z = const_port(builder, id_counter, 0, w);
    assigns.push(builder.build_assignment(neq.borrow().get("left"), port, Guard::True));
    assigns.push(builder.build_assignment(neq.borrow().get("right"), z, Guard::True));
    neq.borrow().get("out")
}

fn emit_calyx_unary(
    builder: &mut Builder<'_>,
    id_counter: &mut usize,
    op: HlsUnaryOp,
    port: RRC<Port>,
    in_ty: ScalarTy,
    out_ty: ScalarTy,
    assigns: &mut Vec<Assignment<Nothing>>,
) -> RRC<Port> {
    let in_w = in_ty.total_bits().max(1);
    let out_w = out_ty.total_bits().max(1);
    let raw = match op {
        HlsUnaryOp::Not => {
            let eq = builder.add_primitive(
                format!("pf_unot_{}", next_id(id_counter)),
                "std_eq",
                &[u64::from(in_w)],
            );
            let z = const_port(builder, id_counter, 0, in_w);
            assigns.push(builder.build_assignment(eq.borrow().get("left"), port, Guard::True));
            assigns.push(builder.build_assignment(eq.borrow().get("right"), z, Guard::True));
            eq.borrow().get("out")
        }
        HlsUnaryOp::BitNot => {
            let n = builder.add_primitive(
                format!("pf_bnot_{}", next_id(id_counter)),
                "std_not",
                &[u64::from(in_w)],
            );
            assigns.push(builder.build_assignment(n.borrow().get("in"), port, Guard::True));
            n.borrow().get("out")
        }
        HlsUnaryOp::Neg => {
            let w = in_w.max(out_w);
            let p_w = resize_bits(
                builder,
                id_counter,
                port,
                in_w,
                w,
                in_ty.is_signed(),
                assigns,
            );
            let z = const_port(builder, id_counter, 0, w);
            let sub = builder.add_primitive(
                format!("pf_neg_{}", next_id(id_counter)),
                "std_sub",
                &[u64::from(w)],
            );
            assigns.push(builder.build_assignment(sub.borrow().get("left"), z, Guard::True));
            assigns.push(builder.build_assignment(sub.borrow().get("right"), p_w, Guard::True));
            return resize_bits(
                builder,
                id_counter,
                sub.borrow().get("out"),
                w,
                out_w,
                true,
                assigns,
            );
        }
        HlsUnaryOp::ReduceOr => emit_calyx_bool(builder, id_counter, port, in_ty, assigns),
        HlsUnaryOp::ReduceAnd => {
            let ones = if in_w >= 64 {
                u128::from(u64::MAX)
            } else {
                (1u128 << in_w) - 1
            };
            let eq = builder.add_primitive(
                format!("pf_rand_{}", next_id(id_counter)),
                "std_eq",
                &[u64::from(in_w)],
            );
            let c = const_port(builder, id_counter, ones, in_w);
            assigns.push(builder.build_assignment(eq.borrow().get("left"), port, Guard::True));
            assigns.push(builder.build_assignment(eq.borrow().get("right"), c, Guard::True));
            eq.borrow().get("out")
        }
        HlsUnaryOp::ReduceXor => {
            let xr = builder.add_primitive(
                format!("pf_rxor_{}", next_id(id_counter)),
                "std_xor_reduce",
                &[u64::from(in_w)],
            );
            assigns.push(builder.build_assignment(xr.borrow().get("in"), port, Guard::True));
            xr.borrow().get("out")
        }
        HlsUnaryOp::Sqrt => unreachable!("sqrt rejected in DFG"),
    };
    let raw_w = match op {
        HlsUnaryOp::BitNot => in_w,
        _ => 1,
    };
    resize_bits(
        builder,
        id_counter,
        raw,
        raw_w,
        out_w,
        out_ty.is_signed(),
        assigns,
    )
}

#[allow(clippy::too_many_arguments)]
fn emit_calyx_binary(
    builder: &mut Builder<'_>,
    id_counter: &mut usize,
    op: HlsBinOp,
    lp: RRC<Port>,
    lt: ScalarTy,
    rp: RRC<Port>,
    rt: ScalarTy,
    dst_ty: ScalarTy,
    assigns: &mut Vec<Assignment<Nothing>>,
) -> Result<RRC<Port>, CompileError> {
    if matches!(op, HlsBinOp::LogAnd | HlsBinOp::LogOr) {
        let lb = emit_calyx_bool(builder, id_counter, lp, lt, assigns);
        let rb = emit_calyx_bool(builder, id_counter, rp, rt, assigns);
        let prim = if op == HlsBinOp::LogAnd {
            "std_and"
        } else {
            "std_or"
        };
        let cell = builder.add_primitive(format!("pf_log_{}", next_id(id_counter)), prim, &[1]);
        assigns.push(builder.build_assignment(cell.borrow().get("left"), lb, Guard::True));
        assigns.push(builder.build_assignment(cell.borrow().get("right"), rb, Guard::True));
        return Ok(cell.borrow().get("out"));
    }

    let is_signed = lt.is_signed() || rt.is_signed() || dst_ty.is_signed();
    let max_frac = lt.frac_bits().max(rt.frac_bits()).max(dst_ty.frac_bits());
    let is_cmp = matches!(
        op,
        HlsBinOp::Eq | HlsBinOp::Neq | HlsBinOp::Lt | HlsBinOp::Le | HlsBinOp::Gt | HlsBinOp::Ge
    );
    let lw_aligned = lt.total_bits().saturating_add(max_frac - lt.frac_bits());
    let rw_aligned = rt.total_bits().saturating_add(max_frac - rt.frac_bits());
    let work_w = if is_cmp {
        lw_aligned.max(rw_aligned).max(1)
    } else {
        dst_ty.total_bits().max(lw_aligned).max(rw_aligned).max(1)
    };
    let aligned_ty = if max_frac > 0 {
        ScalarTy::fixed(work_w.saturating_sub(max_frac), max_frac, is_signed)
    } else {
        ScalarTy::Int {
            width: work_w,
            signed: is_signed,
        }
    };

    let (lc, rc) = if matches!(op, HlsBinOp::Shl | HlsBinOp::Shr | HlsBinOp::Sar) {
        (
            resize_bits(
                builder,
                id_counter,
                lp,
                lt.total_bits().max(1),
                work_w,
                lt.is_signed(),
                assigns,
            ),
            resize_bits(
                builder,
                id_counter,
                rp,
                rt.total_bits().max(1),
                work_w,
                false,
                assigns,
            ),
        )
    } else {
        (
            emit_calyx_cast(builder, id_counter, lp, lt, aligned_ty, assigns),
            emit_calyx_cast(builder, id_counter, rp, rt, aligned_ty, assigns),
        )
    };

    let prim = match op {
        HlsBinOp::Add => "std_add",
        HlsBinOp::Sub => "std_sub",
        HlsBinOp::Shl => "std_lsh",
        HlsBinOp::Shr => "std_rsh",
        HlsBinOp::Sar => {
            if lt.is_signed() {
                "std_srsh"
            } else {
                "std_rsh"
            }
        }
        HlsBinOp::BitAnd => "std_and",
        HlsBinOp::BitOr => "std_or",
        HlsBinOp::BitXor => "std_xor",
        HlsBinOp::Eq => "std_eq",
        HlsBinOp::Neq => "std_neq",
        HlsBinOp::Lt => {
            if is_signed {
                "std_slt"
            } else {
                "std_lt"
            }
        }
        HlsBinOp::Le => {
            if is_signed {
                "std_sle"
            } else {
                "std_le"
            }
        }
        HlsBinOp::Gt => {
            if is_signed {
                "std_sgt"
            } else {
                "std_gt"
            }
        }
        HlsBinOp::Ge => {
            if is_signed {
                "std_sge"
            } else {
                "std_ge"
            }
        }
        HlsBinOp::Mul | HlsBinOp::Div | HlsBinOp::Mod | HlsBinOp::LogAnd | HlsBinOp::LogOr => {
            return Err(CompileError::Emit(format!(
                "unexpected binary op {op:?} in pipeline combinational builder"
            )));
        }
    };

    let cell = builder.add_primitive(
        format!("pf_bin_{}", next_id(id_counter)),
        prim,
        &[u64::from(work_w)],
    );
    assigns.push(builder.build_assignment(cell.borrow().get("left"), lc, Guard::True));
    assigns.push(builder.build_assignment(cell.borrow().get("right"), rc, Guard::True));
    let out = cell.borrow().get("out");
    if is_cmp {
        Ok(out)
    } else {
        Ok(emit_calyx_cast(
            builder, id_counter, out, aligned_ty, dst_ty, assigns,
        ))
    }
}

// ---------------------------------------------------------------------------
// Internal SV formatting helpers for feed-forward streaming pipelines
// ---------------------------------------------------------------------------

fn sv_logic_ty(ty: ScalarTy) -> String {
    let w = ty.total_bits().max(1);
    if w == 1 {
        "logic".to_owned()
    } else {
        format!("logic [{}:0]", w - 1)
    }
}

fn sv_const(val: u128, width: u32) -> String {
    let w = width.max(1);
    let mask = if w >= 128 {
        u128::MAX
    } else {
        (1u128 << w) - 1
    };
    let masked = val & mask;
    format!("{w}'h{masked:x}")
}

fn sv_resize_expr(src: &str, src_w: u32, dst_w: u32, signed: bool) -> String {
    let sw = src_w.max(1);
    let dw = dst_w.max(1);
    if sw == dw {
        src.to_owned()
    } else if dw < sw {
        if dw == 1 {
            format!("{src}[0]")
        } else {
            format!("{src}[{}:0]", dw - 1)
        }
    } else {
        let diff = dw - sw;
        if signed {
            if sw == 1 {
                format!("{{{dw}{{{src}}}}}")
            } else {
                format!("{{{{{diff}{{{src}[{}]}}}} , {src}}}", sw - 1)
            }
        } else {
            format!("{{{diff}'d0, {src}}}")
        }
    }
}

fn sv_bind_wire(
    tag: &str,
    expr: &str,
    width: u32,
    decls: &mut String,
    assigns: &mut String,
) -> String {
    let is_ident = !expr.is_empty() && expr.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if is_ident {
        return expr.to_owned();
    }
    let ty_s = sv_logic_ty(ScalarTy::uint(width));
    writeln!(decls, "  {ty_s} {tag};").unwrap();
    writeln!(assigns, "  assign {tag} = {expr};").unwrap();
    tag.to_owned()
}

fn sv_resize_wire(
    tag: &str,
    src: &str,
    src_w: u32,
    dst_w: u32,
    signed: bool,
    decls: &mut String,
    assigns: &mut String,
) -> String {
    let sw = src_w.max(1);
    let dw = dst_w.max(1);
    if sw == dw {
        return src.to_owned();
    }
    let w_src = sv_bind_wire(tag, src, sw, decls, assigns);
    sv_resize_expr(&w_src, sw, dw, signed)
}

fn sv_cast_expr_safe(
    tag: &str,
    src: &str,
    src_ty: ScalarTy,
    dst_ty: ScalarTy,
    decls: &mut String,
    assigns: &mut String,
) -> String {
    let sw = src_ty.total_bits().max(1);
    let dw = dst_ty.total_bits().max(1);
    let sf = src_ty.frac_bits();
    let df = dst_ty.frac_bits();
    if sf == df {
        return sv_resize_wire(
            &format!("{tag}_r"),
            src,
            sw,
            dw,
            src_ty.is_signed(),
            decls,
            assigns,
        );
    }
    let work_w = sw.max(dw);
    let widened = sv_resize_wire(
        &format!("{tag}_w"),
        src,
        sw,
        work_w,
        src_ty.is_signed(),
        decls,
        assigns,
    );
    let widened_w = sv_bind_wire(&format!("{tag}_wb"), &widened, work_w, decls, assigns);
    let shifted = if df > sf {
        format!("({widened_w} << {})", df - sf)
    } else if src_ty.is_signed() {
        format!("($signed({widened_w}) >>> {})", sf - df)
    } else {
        format!("({widened_w} >> {})", sf - df)
    };
    if work_w == dw {
        shifted
    } else {
        let sh_w = sv_bind_wire(&format!("{tag}_sh"), &shifted, work_w, decls, assigns);
        sv_resize_expr(&sh_w, work_w, dw, src_ty.is_signed())
    }
}

#[allow(clippy::too_many_arguments)]
fn sv_binop_expr_safe(
    id: NodeId,
    op: HlsBinOp,
    lhs: &str,
    lt: ScalarTy,
    rhs: &str,
    rt: ScalarTy,
    dst_ty: ScalarTy,
    decls: &mut String,
    assigns: &mut String,
) -> String {
    match op {
        HlsBinOp::LogAnd => format!("((|({lhs})) && (|({rhs})))"),
        HlsBinOp::LogOr => format!("((|({lhs})) || (|({rhs})))"),
        _ => {
            let is_signed = lt.is_signed() || rt.is_signed() || dst_ty.is_signed();
            let max_frac = lt.frac_bits().max(rt.frac_bits()).max(dst_ty.frac_bits());
            let is_cmp = matches!(
                op,
                HlsBinOp::Eq
                    | HlsBinOp::Neq
                    | HlsBinOp::Lt
                    | HlsBinOp::Le
                    | HlsBinOp::Gt
                    | HlsBinOp::Ge
            );
            let lw_aligned = lt.total_bits().saturating_add(max_frac - lt.frac_bits());
            let rw_aligned = rt.total_bits().saturating_add(max_frac - rt.frac_bits());
            let work_w = if is_cmp {
                lw_aligned.max(rw_aligned).max(1)
            } else {
                dst_ty.total_bits().max(lw_aligned).max(rw_aligned).max(1)
            };
            let aligned_ty = if max_frac > 0 {
                ScalarTy::fixed(work_w.saturating_sub(max_frac), max_frac, is_signed)
            } else {
                ScalarTy::Int {
                    width: work_w,
                    signed: is_signed,
                }
            };
            let (l_a, r_a) = if matches!(op, HlsBinOp::Shl | HlsBinOp::Shr | HlsBinOp::Sar) {
                (
                    sv_resize_wire(
                        &format!("_bl{id}"),
                        lhs,
                        lt.total_bits().max(1),
                        work_w,
                        lt.is_signed(),
                        decls,
                        assigns,
                    ),
                    rhs.to_owned(),
                )
            } else {
                (
                    sv_cast_expr_safe(&format!("_bl{id}"), lhs, lt, aligned_ty, decls, assigns),
                    sv_cast_expr_safe(&format!("_br{id}"), rhs, rt, aligned_ty, decls, assigns),
                )
            };
            let raw = match op {
                HlsBinOp::Add => format!("(({l_a}) + ({r_a}))"),
                HlsBinOp::Sub => format!("(({l_a}) - ({r_a}))"),
                HlsBinOp::BitAnd => format!("(({l_a}) & ({r_a}))"),
                HlsBinOp::BitOr => format!("(({l_a}) | ({r_a}))"),
                HlsBinOp::BitXor => format!("(({l_a}) ^ ({r_a}))"),
                HlsBinOp::Shl => format!("(({l_a}) << ({r_a}))"),
                HlsBinOp::Shr => format!("(({l_a}) >> ({r_a}))"),
                HlsBinOp::Sar => {
                    let lw = sv_bind_wire(&format!("_bs{id}"), &l_a, work_w, decls, assigns);
                    if lt.is_signed() {
                        format!("($signed({lw}) >>> ({r_a}))")
                    } else {
                        format!("({lw} >> ({r_a}))")
                    }
                }
                HlsBinOp::Eq => format!("(({l_a}) == ({r_a}))"),
                HlsBinOp::Neq => format!("(({l_a}) != ({r_a}))"),
                HlsBinOp::Lt => {
                    let lw = sv_bind_wire(&format!("_cl{id}"), &l_a, work_w, decls, assigns);
                    let rw = sv_bind_wire(&format!("_cr{id}"), &r_a, work_w, decls, assigns);
                    if is_signed {
                        format!("($signed({lw}) < $signed({rw}))")
                    } else {
                        format!("({lw} < {rw})")
                    }
                }
                HlsBinOp::Le => {
                    let lw = sv_bind_wire(&format!("_cl{id}"), &l_a, work_w, decls, assigns);
                    let rw = sv_bind_wire(&format!("_cr{id}"), &r_a, work_w, decls, assigns);
                    if is_signed {
                        format!("($signed({lw}) <= $signed({rw}))")
                    } else {
                        format!("({lw} <= {rw})")
                    }
                }
                HlsBinOp::Gt => {
                    let lw = sv_bind_wire(&format!("_cl{id}"), &l_a, work_w, decls, assigns);
                    let rw = sv_bind_wire(&format!("_cr{id}"), &r_a, work_w, decls, assigns);
                    if is_signed {
                        format!("($signed({lw}) > $signed({rw}))")
                    } else {
                        format!("({lw} > {rw})")
                    }
                }
                HlsBinOp::Ge => {
                    let lw = sv_bind_wire(&format!("_cl{id}"), &l_a, work_w, decls, assigns);
                    let rw = sv_bind_wire(&format!("_cr{id}"), &r_a, work_w, decls, assigns);
                    if is_signed {
                        format!("($signed({lw}) >= $signed({rw}))")
                    } else {
                        format!("({lw} >= {rw})")
                    }
                }
                _ => "1'b0".to_owned(),
            };
            if is_cmp {
                raw
            } else {
                let raw_w = sv_bind_wire(&format!("_bo{id}"), &raw, work_w, decls, assigns);
                sv_cast_expr_safe(
                    &format!("_bc{id}"),
                    &raw_w,
                    aligned_ty,
                    dst_ty,
                    decls,
                    assigns,
                )
            }
        }
    }
}

fn fp_pipe_prim(fmt: FloatFormat, op: HlsBinOp) -> String {
    let suffix = match op {
        HlsBinOp::Add => "add",
        HlsBinOp::Sub => "sub",
        HlsBinOp::Mul => "mult",
        _ => unreachable!("non-pipelined fp op {op:?}"),
    };
    format!("alchitry_pipe_{}_{suffix}", fmt.prim_prefix())
}

fn fp_cmp_prim(fmt: FloatFormat, op: HlsBinOp) -> String {
    let suffix = match op {
        HlsBinOp::Eq => "eq",
        HlsBinOp::Neq => "neq",
        HlsBinOp::Lt => "lt",
        HlsBinOp::Le => "le",
        HlsBinOp::Gt => "gt",
        HlsBinOp::Ge => "ge",
        _ => unreachable!("non-compare fp op {op:?}"),
    };
    format!("std_{}_{suffix}", fmt.prim_prefix())
}

#[allow(clippy::too_many_arguments)]
fn emit_sv_fp_cast(
    id: usize,
    src: &str,
    src_ty: ScalarTy,
    dst_ty: ScalarTy,
    wire: &str,
    instances: &mut String,
    assigns: &mut String,
    used_primitives: &mut BTreeSet<String>,
) {
    match (src_ty, dst_ty) {
        (ScalarTy::Float(s), ScalarTy::Float(d)) if s == d => {
            writeln!(assigns, "  assign {wire} = {src};").unwrap();
        }
        (ScalarTy::Float(s), ScalarTy::Float(d)) => {
            let prim = format!("std_{}_to_{}", s.prim_prefix(), d.prim_prefix());
            used_primitives.insert(prim.clone());
            writeln!(
                instances,
                "  {prim} u_fcast_{id} (\n    .in({src}),\n    .out({wire})\n  );"
            )
            .unwrap();
        }
        (ScalarTy::Int { .. } | ScalarTy::Fixed { .. }, ScalarTy::Float(d)) => {
            let prim = format!("std_int_to_{}", d.prim_prefix());
            used_primitives.insert(prim.clone());
            let in_w = src_ty.total_bits().max(1);
            let is_signed = u32::from(src_ty.is_signed());
            let frac = src_ty.frac_bits();
            writeln!(
                instances,
                "  {prim} #(.IN_W({in_w}), .IS_SIGNED({is_signed}), .FRAC_BITS({frac})) u_i2f_{id} (\n    .in({src}),\n    .out({wire})\n  );"
            )
            .unwrap();
        }
        (ScalarTy::Float(s), ScalarTy::Int { .. } | ScalarTy::Fixed { .. }) => {
            let prim = format!("std_{}_to_int", s.prim_prefix());
            used_primitives.insert(prim.clone());
            let out_w = dst_ty.total_bits().max(1);
            let is_signed = u32::from(dst_ty.is_signed());
            let frac = dst_ty.frac_bits();
            writeln!(
                instances,
                "  {prim} #(.OUT_W({out_w}), .IS_SIGNED({is_signed}), .FRAC_BITS({frac})) u_f2i_{id} (\n    .in({src}),\n    .out({wire})\n  );"
            )
            .unwrap();
        }
        _ => {
            writeln!(assigns, "  assign {wire} = {src};").unwrap();
        }
    }
}
