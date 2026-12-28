//! Data-Flow and Dependence Graph (`LoopDfg`) extraction for `pipeline for`
//! loops and feed-forward `hls pipeline` bodies.
//!
//! Performs SSA value numbering, branch if-conversion (`if` -> `Mux`), scalar
//! recurrence extraction, affine memory index dependence analysis (`a*i + b`),
//! and exact `ResMII` computation.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::hir::{FloatFormat, HlsBinOp, HlsExpr, HlsLValue, HlsStmt, HlsUnaryOp, ScalarTy};
use crate::schedule::{Bottleneck, BottleneckKind};
use crate::timing::{TimingModel, TimingOp};

pub type NodeId = usize;

/// Exclusive hardware resource that can only execute once per `II` window
/// (i.e., `t mod II` must be unique across all nodes claiming the same resource).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ResourceKind {
    /// Single-port internal or external block RAM.
    Mem(String),
}

/// Affine index expression `stride * loop_var + offset` used for exact
/// loop-carried memory dependence distance computation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AffineIndex {
    pub stride: i64,
    pub offset: i64,
}

/// Operation performed by a [`DfgNode`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeOp {
    /// Compile-time constant.
    Const(u128),
    /// Loop induction variable `i` (only present in `pipeline for` DFGs).
    LoopVar { name: String },
    /// Module input port or loop-invariant `var` read.
    InvariantRead { name: String },
    /// Loop-carried scalar `var` read (reads the previous iteration's register).
    RecRead { var: String },
    /// Loop-carried scalar `var` write (latches into `V_<var>` at stage edge).
    RecWrite { var: String, value: NodeId },
    /// Module output port or non-recurrent post-loop scalar write.
    OutputWrite { name: String, value: NodeId },
    /// Synchronous 1-cycle memory read (`seq_mem_d1` or external `mem` port).
    MemRead {
        name: String,
        is_port: bool,
        addr_width: u32,
        index: NodeId,
        affine: Option<AffineIndex>,
    },
    /// Synchronous 1-cycle memory write (`seq_mem_d1` or external `mem` port).
    MemWrite {
        name: String,
        is_port: bool,
        addr_width: u32,
        index: NodeId,
        value: NodeId,
        affine: Option<AffineIndex>,
    },
    /// Static bit-slice `expr[high:low]`.
    Slice { expr: NodeId, low: u32, high: u32 },
    /// Dynamic bit-slice `(expr >> offset)[width-1:0]`.
    DynSlice {
        expr: NodeId,
        offset: NodeId,
        width: u32,
    },
    /// Concatenation `{parts[0], ..., parts[n-1]}` (MSB-first).
    Concat { parts: Vec<NodeId> },
    /// Type / width / signedness / fixed-point / floating-point conversion cast.
    Cast { expr: NodeId },
    /// Zero-cost raw bit reinterpretation (no numeric int<->float conversion).
    Bitcast { expr: NodeId },
    /// Combinational unary op.
    Unary { op: HlsUnaryOp, expr: NodeId },
    /// Combinational binary op (excludes `*`, `/`, `%`, and FP add/sub/mul).
    Binary {
        op: HlsBinOp,
        lhs: NodeId,
        rhs: NodeId,
    },
    /// Fully pipelined `II = 1` integer/fixed-point multiplier (`alchitry_pipe_mult` / `smult`).
    PipeMul {
        lhs: NodeId,
        rhs: NodeId,
        stages: u32,
    },
    /// Fully pipelined `II = 1` floating-point add/sub/mult (`alchitry_pipe_{f32,f16,bf16}_{add,sub,mult}`).
    PipeFp {
        op: HlsBinOp,
        fmt: FloatFormat,
        lhs: NodeId,
        rhs: NodeId,
        stages: u32,
    },
    /// Combinational floating-point comparison (`std_{f32,f16,bf16}_{eq,neq,lt,le,gt,ge}`).
    FpCmp {
        op: HlsBinOp,
        fmt: FloatFormat,
        lhs: NodeId,
        rhs: NodeId,
    },
    /// Combinational floating-point negation (`std_{f32,f16,bf16}_neg`).
    FpNeg { fmt: FloatFormat, expr: NodeId },
    /// 2:1 multiplexer (`cond ? tru : fal`).
    Mux {
        cond: NodeId,
        tru: NodeId,
        fal: NodeId,
    },
}

/// A single operation node in [`LoopDfg`].
#[derive(Clone, Debug)]
pub struct DfgNode {
    pub id: NodeId,
    pub op: NodeOp,
    pub ty: ScalarTy,
    /// Sequential pipeline latency in clock cycles (`0` for combinational ops,
    /// `1` for BRAM read/write and `RecWrite`, `STAGES` for `PipeMul`).
    pub latency: u32,
    /// Combinational propagation delay (ns) added in the node's stage.
    pub delay_ns: f64,
    /// Exclusive single-port resource claimed at the node's scheduled stage.
    pub resource: Option<ResourceKind>,
}

/// Directed dependence constraint `t[to] - t[from] >= latency - II * distance`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DepEdge {
    pub from: NodeId,
    pub to: NodeId,
    /// Minimum cycle separation (`latency` of `from` for data edges, or `1` for
    /// ordering/RAW/WAR memory edges).
    pub latency: u32,
    /// Loop-carried iteration distance (`0` = intra-iteration, `>= 1` = cross-iteration).
    pub distance: u32,
    /// True if `to` consumes `from`'s combinational output within the same cycle
    /// (contributes to intra-cycle combinational chaining delay when `latency == 0`).
    pub is_data: bool,
}

/// Extracted Data-Flow and Dependence Graph for a pipelinable region.
#[derive(Clone, Debug)]
pub struct LoopDfg {
    pub nodes: Vec<DfgNode>,
    pub edges: Vec<DepEdge>,
    /// Variables that are both read and written across iterations (live recurrences).
    pub recurrent_vars: BTreeSet<String>,
    /// Output / live-out variable write nodes (for feed-forward pipelines).
    pub output_writes: Vec<(String, NodeId)>,
    /// Lower bound on II from single-port resources (`max_r count(r)`).
    pub res_mii: u32,
    /// Resource & aliasing bottlenecks observed during DFG extraction.
    pub bottlenecks: Vec<Bottleneck>,
}

impl LoopDfg {
    pub fn node(&self, id: NodeId) -> &DfgNode {
        &self.nodes[id]
    }
}

/// Reason a body cannot be lowered as a DFG pipeline (triggers clean fallback).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExtractReject {
    UnsupportedStmt(&'static str),
    UnsupportedExpr(&'static str),
    UnsupportedOp(&'static str),
}

/// Extracts a [`LoopDfg`] from a `pipeline for` loop body.
///
/// `var_types` maps every known variable/port name in scope to its [`ScalarTy`].
pub fn extract_loop_dfg(
    loop_var: &str,
    loop_var_width: u32,
    body: &[HlsStmt],
    var_types: &HashMap<String, ScalarTy>,
    timing: &TimingModel,
    budget_ns: f64,
) -> Result<LoopDfg, ExtractReject> {
    extract_dfg_inner(
        Some((loop_var, loop_var_width)),
        body,
        var_types,
        None,
        timing,
        budget_ns,
        true,
    )
}

/// Extracts a feed-forward [`LoopDfg`] from an `hls pipeline` body.
///
/// Rejects bodies containing loops, memory accesses, or sub-HLS calls so those
/// fall back cleanly to the Calyx-backed pipeline core with skid buffer.
pub fn extract_feedforward_dfg(
    body: &[HlsStmt],
    var_types: &HashMap<String, ScalarTy>,
    timing: &TimingModel,
    budget_ns: f64,
) -> Result<LoopDfg, ExtractReject> {
    extract_dfg_inner(None, body, var_types, None, timing, budget_ns, false)
}

/// Like [`extract_feedforward_dfg`], additionally validating that only declared
/// `live_inputs` ports are read as external stage-0 inputs while local `var` /
/// `output` registers must be fully written within the sample (falling back to
/// the stateful Calyx core if cross-sample state is observed).
pub fn extract_feedforward_dfg_with_inputs(
    body: &[HlsStmt],
    var_types: &HashMap<String, ScalarTy>,
    live_inputs: &std::collections::HashSet<String>,
    timing: &TimingModel,
    budget_ns: f64,
) -> Result<LoopDfg, ExtractReject> {
    extract_dfg_inner(
        None,
        body,
        var_types,
        Some(live_inputs),
        timing,
        budget_ns,
        false,
    )
}

fn full_bit_mask(width: u32) -> u128 {
    let w = width.clamp(1, 128);
    if w == 128 {
        u128::MAX
    } else {
        (1u128 << w) - 1
    }
}

fn slice_bit_mask(low: u32, high: u32) -> u128 {
    if high < low || low >= 128 {
        return 0;
    }
    let hi = high.min(127);
    let len = hi - low + 1;
    let base = if len >= 128 {
        u128::MAX
    } else {
        (1u128 << len) - 1
    };
    base << low
}

struct DfgBuilder<'a> {
    loop_var: Option<String>,
    loop_var_node: Option<NodeId>,
    allow_mem: bool,
    var_types: &'a HashMap<String, ScalarTy>,
    live_inputs: Option<&'a std::collections::HashSet<String>>,
    timing: &'a TimingModel,
    budget_ns: f64,
    nodes: Vec<DfgNode>,
    edges: Vec<DepEdge>,
    /// Current SSA value of each variable in this iteration.
    env: HashMap<String, NodeId>,
    /// Bitmask of bits written so far in this sample for non-input vars (`<= 128` bits).
    written_mask: HashMap<String, u128>,
    /// Initial `RecRead` node created when a live-in recurrent var is first read.
    rec_reads: HashMap<String, NodeId>,
    /// Variables written somewhere in the body.
    written_vars: BTreeSet<String>,
    /// Variables read before being written in the body (candidates for recurrence).
    read_before_write: BTreeSet<String>,
    /// Affine index tracking for each node (`None` if not affine in `loop_var`).
    affine_map: HashMap<NodeId, AffineIndex>,
    /// Program-order log of memory accesses per memory name: `(node_id, is_write, affine)`.
    mem_accesses: BTreeMap<String, Vec<(NodeId, bool, Option<AffineIndex>)>>,
    bottlenecks: Vec<Bottleneck>,
}

fn extract_dfg_inner(
    loop_var: Option<(&str, u32)>,
    body: &[HlsStmt],
    var_types: &HashMap<String, ScalarTy>,
    live_inputs: Option<&std::collections::HashSet<String>>,
    timing: &TimingModel,
    budget_ns: f64,
    allow_mem: bool,
) -> Result<LoopDfg, ExtractReject> {
    // Pre-scan which variables are written anywhere in the body so we know
    // which reads are loop-carried recurrences (`RecRead`) vs invariants.
    let mut written_vars = BTreeSet::new();
    collect_written_vars(body, &mut written_vars)?;

    let mut builder = DfgBuilder {
        loop_var: loop_var.map(|(n, _)| n.to_owned()),
        loop_var_node: None,
        allow_mem,
        var_types,
        live_inputs,
        timing,
        budget_ns,
        nodes: Vec::new(),
        edges: Vec::new(),
        env: HashMap::new(),
        written_mask: HashMap::new(),
        rec_reads: HashMap::new(),
        written_vars,
        read_before_write: BTreeSet::new(),
        affine_map: HashMap::new(),
        mem_accesses: BTreeMap::new(),
        bottlenecks: Vec::new(),
    };

    if let Some((lv, lv_w)) = loop_var {
        let id = builder.add_node(
            NodeOp::LoopVar {
                name: lv.to_owned(),
            },
            ScalarTy::uint(lv_w.max(1)),
            0,
            0.0,
            None,
        );
        builder.loop_var_node = Some(id);
        builder.env.insert(lv.to_owned(), id);
        builder.affine_map.insert(
            id,
            AffineIndex {
                stride: 1,
                offset: 0,
            },
        );
    }

    builder.lower_stmts(body)?;

    // Emit final `RecWrite` (for loop-carried variables) or `OutputWrite` (for
    // feed-forward outputs / live-out scalars).
    let mut recurrent_vars = BTreeSet::new();
    let mut output_writes = Vec::new();
    let written_list: Vec<String> = builder.written_vars.iter().cloned().collect();
    for var in written_list {
        let Some(&val_node) = builder.env.get(&var) else {
            continue;
        };
        let ty = builder
            .var_types
            .get(&var)
            .copied()
            .unwrap_or_else(|| builder.nodes[val_node].ty);
        if builder.loop_var.is_none()
            && let Some(inputs) = builder.live_inputs
            && !inputs.contains(&var)
        {
            let expected_mask = full_bit_mask(ty.total_bits());
            if builder.written_mask.get(&var).copied().unwrap_or(0) != expected_mask {
                return Err(ExtractReject::UnsupportedStmt(
                    "partial/conditional stateful write in feedforward",
                ));
            }
        }
        if builder.loop_var.is_some() && builder.read_before_write.contains(&var) {
            // Loop-carried recurrence: write back to `V_<var>` and add `d = 1`
            // edge from `RecWrite` back to `RecRead`.
            let w_id = builder.add_node(
                NodeOp::RecWrite {
                    var: var.clone(),
                    value: val_node,
                },
                ty,
                1,
                0.0,
                None,
            );
            builder.add_edge(val_node, w_id, builder.nodes[val_node].latency, 0, true);
            if let Some(&r_id) = builder.rec_reads.get(&var) {
                builder.add_edge(w_id, r_id, 1, 1, false);
            }
            recurrent_vars.insert(var);
        } else {
            let out_id = builder.add_node(
                NodeOp::OutputWrite {
                    name: var.clone(),
                    value: val_node,
                },
                ty,
                0,
                0.0,
                None,
            );
            builder.add_edge(val_node, out_id, builder.nodes[val_node].latency, 0, true);
            output_writes.push((var, out_id));
        }
    }

    // Add intra- and cross-iteration memory dependence edges via affine analysis.
    builder.add_memory_dependences();

    // Compute ResMII across single-port resources.
    let mut resource_counts: BTreeMap<ResourceKind, u32> = BTreeMap::new();
    for node in &builder.nodes {
        if let Some(res) = &node.resource {
            *resource_counts.entry(res.clone()).or_insert(0) += 1;
        }
    }
    let mut res_mii = 1u32;
    for (res, count) in &resource_counts {
        if *count > res_mii {
            res_mii = *count;
        }
        if *count > 1 {
            let ResourceKind::Mem(mem) = res;
            builder.bottlenecks.push(Bottleneck {
                kind: BottleneckKind::MemoryPort {
                    mem: mem.clone(),
                    accesses: *count,
                },
                message: format!("mem '{mem}' accessed {count}x per iteration on 1-port RAM"),
            });
        }
    }

    Ok(LoopDfg {
        nodes: builder.nodes,
        edges: builder.edges,
        recurrent_vars,
        output_writes,
        res_mii,
        bottlenecks: builder.bottlenecks,
    })
}

fn collect_written_vars(
    stmts: &[HlsStmt],
    out: &mut BTreeSet<String>,
) -> Result<(), ExtractReject> {
    for stmt in stmts {
        match stmt {
            HlsStmt::Assign { target, .. } => match target {
                HlsLValue::Var { name, .. } | HlsLValue::VarSlice { name, .. } => {
                    out.insert(name.clone());
                }
                HlsLValue::Mem { .. } => {}
            },
            HlsStmt::Seq(s) | HlsStmt::Par(s) => collect_written_vars(s, out)?,
            HlsStmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_written_vars(then_body, out)?;
                collect_written_vars(else_body, out)?;
            }
            HlsStmt::While { .. } => return Err(ExtractReject::UnsupportedStmt("while")),
            HlsStmt::For { .. } => return Err(ExtractReject::UnsupportedStmt("nested for")),
            HlsStmt::Call { .. } => return Err(ExtractReject::UnsupportedStmt("sub-HLS call")),
        }
    }
    Ok(())
}

impl DfgBuilder<'_> {
    fn add_node(
        &mut self,
        op: NodeOp,
        ty: ScalarTy,
        latency: u32,
        delay_ns: f64,
        resource: Option<ResourceKind>,
    ) -> NodeId {
        let id = self.nodes.len();
        self.nodes.push(DfgNode {
            id,
            op,
            ty,
            latency,
            delay_ns,
            resource,
        });
        id
    }

    fn add_edge(&mut self, from: NodeId, to: NodeId, latency: u32, distance: u32, is_data: bool) {
        self.edges.push(DepEdge {
            from,
            to,
            latency,
            distance,
            is_data,
        });
    }

    fn lower_stmts(&mut self, stmts: &[HlsStmt]) -> Result<(), ExtractReject> {
        for stmt in stmts {
            self.lower_stmt(stmt)?;
        }
        Ok(())
    }

    fn lower_stmt(&mut self, stmt: &HlsStmt) -> Result<(), ExtractReject> {
        match stmt {
            HlsStmt::Seq(s) | HlsStmt::Par(s) => self.lower_stmts(s),
            HlsStmt::Assign { target, value } => {
                let val_id = self.lower_expr(value)?;
                match target {
                    HlsLValue::Var { name, ty } => {
                        let casted = self.maybe_cast(val_id, *ty);
                        self.env.insert(name.clone(), casted);
                        self.written_mask
                            .insert(name.clone(), full_bit_mask(ty.total_bits()));
                        Ok(())
                    }
                    HlsLValue::VarSlice {
                        name,
                        var_width,
                        low,
                        high,
                        ty,
                    } => {
                        // Read-modify-write via static slices + concat in SSA.
                        let cur_id = if let Some(&existing) = self.env.get(name) {
                            existing
                        } else if self.loop_var.is_none()
                            && self.live_inputs.is_some_and(|inp| !inp.contains(name))
                        {
                            self.add_node(
                                NodeOp::Const(0),
                                ScalarTy::uint(*var_width),
                                0,
                                0.0,
                                None,
                            )
                        } else {
                            self.read_var(name, ScalarTy::uint(*var_width))?
                        };
                        let casted = self.maybe_cast(val_id, *ty);
                        let mut parts = Vec::new();
                        if *high + 1 < *var_width {
                            let hi_w = *var_width - (*high + 1);
                            let hi_id = self.add_node(
                                NodeOp::Slice {
                                    expr: cur_id,
                                    low: *high + 1,
                                    high: *var_width - 1,
                                },
                                ScalarTy::uint(hi_w),
                                0,
                                0.0,
                                None,
                            );
                            self.add_edge(cur_id, hi_id, self.nodes[cur_id].latency, 0, true);
                            parts.push(hi_id);
                        }
                        parts.push(casted);
                        if *low > 0 {
                            let lo_id = self.add_node(
                                NodeOp::Slice {
                                    expr: cur_id,
                                    low: 0,
                                    high: *low - 1,
                                },
                                ScalarTy::uint(*low),
                                0,
                                0.0,
                                None,
                            );
                            self.add_edge(cur_id, lo_id, self.nodes[cur_id].latency, 0, true);
                            parts.push(lo_id);
                        }
                        let mut new_id = if parts.len() == 1 {
                            parts[0]
                        } else {
                            let cat_id = self.add_node(
                                NodeOp::Concat {
                                    parts: parts.clone(),
                                },
                                ScalarTy::uint(*var_width),
                                0,
                                0.0,
                                None,
                            );
                            for p in parts {
                                self.add_edge(p, cat_id, self.nodes[p].latency, 0, true);
                            }
                            cat_id
                        };
                        if let Some(&decl_ty) = self.var_types.get(name)
                            && self.nodes[new_id].ty != decl_ty
                        {
                            new_id = self.maybe_bitcast(new_id, decl_ty);
                        }
                        self.env.insert(name.clone(), new_id);
                        *self.written_mask.entry(name.clone()).or_insert(0) |=
                            slice_bit_mask(*low, *high);
                        Ok(())
                    }
                    HlsLValue::Mem {
                        name,
                        is_port,
                        addr_width,
                        elem_ty,
                        index,
                    } => {
                        if !self.allow_mem {
                            return Err(ExtractReject::UnsupportedStmt("mem write in feedforward"));
                        }
                        let idx_id = self.lower_expr(index)?;
                        let affine = self.affine_map.get(&idx_id).copied();
                        let casted_val = self.maybe_cast(val_id, *elem_ty);
                        let wr_id = self.add_node(
                            NodeOp::MemWrite {
                                name: name.clone(),
                                is_port: *is_port,
                                addr_width: *addr_width,
                                index: idx_id,
                                value: casted_val,
                                affine,
                            },
                            *elem_ty,
                            1,
                            self.timing.op_delay_ns(TimingOp::MemAddrSetup, *addr_width),
                            Some(ResourceKind::Mem(name.clone())),
                        );
                        self.add_edge(idx_id, wr_id, self.nodes[idx_id].latency, 0, true);
                        self.add_edge(casted_val, wr_id, self.nodes[casted_val].latency, 0, true);
                        self.mem_accesses
                            .entry(name.clone())
                            .or_default()
                            .push((wr_id, true, affine));
                        Ok(())
                    }
                }
            }
            HlsStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                // If-conversion: only supported when neither branch performs memory writes.
                if contains_mem_write(then_body) || contains_mem_write(else_body) {
                    return Err(ExtractReject::UnsupportedStmt("conditional mem write"));
                }
                let cond_id = self.lower_expr(cond)?;
                let base_env = self.env.clone();
                let base_mask = self.written_mask.clone();

                self.lower_stmts(then_body)?;
                let then_env = self.env.clone();
                let then_mask = self.written_mask.clone();

                self.env = base_env.clone();
                self.written_mask = base_mask.clone();
                self.lower_stmts(else_body)?;
                let else_env = self.env.clone();
                let else_mask = self.written_mask.clone();

                // Merge every variable modified in either branch via `Mux`.
                let mut merged = base_env.clone();
                let mut merged_mask = base_mask;
                let mut all_keys: BTreeSet<String> = then_env.keys().cloned().collect();
                all_keys.extend(else_env.keys().cloned());
                for k in all_keys {
                    let t_val = then_env.get(&k).copied();
                    let e_val = else_env.get(&k).copied();
                    let t_m = then_mask.get(&k).copied().unwrap_or(0);
                    let e_m = else_mask.get(&k).copied().unwrap_or(0);
                    merged_mask.insert(k.clone(), t_m & e_m);
                    match (t_val, e_val) {
                        (Some(t), Some(e)) if t == e => {
                            merged.insert(k, t);
                        }
                        (Some(t), Some(e)) => {
                            let ty = self
                                .var_types
                                .get(&k)
                                .copied()
                                .unwrap_or_else(|| self.nodes[t].ty);
                            let t_c = self.maybe_cast(t, ty);
                            let e_c = self.maybe_cast(e, ty);
                            let mux_id = self.add_node(
                                NodeOp::Mux {
                                    cond: cond_id,
                                    tru: t_c,
                                    fal: e_c,
                                },
                                ty,
                                0,
                                self.timing.op_delay_ns(TimingOp::Mux, ty.total_bits()),
                                None,
                            );
                            self.add_edge(cond_id, mux_id, self.nodes[cond_id].latency, 0, true);
                            self.add_edge(t_c, mux_id, self.nodes[t_c].latency, 0, true);
                            self.add_edge(e_c, mux_id, self.nodes[e_c].latency, 0, true);
                            merged.insert(k, mux_id);
                        }
                        (Some(t), None) => {
                            let ty = self
                                .var_types
                                .get(&k)
                                .copied()
                                .unwrap_or_else(|| self.nodes[t].ty);
                            self.env = base_env.clone();
                            let prev = self.read_var(&k, ty)?;
                            let t_c = self.maybe_cast(t, ty);
                            let mux_id = self.add_node(
                                NodeOp::Mux {
                                    cond: cond_id,
                                    tru: t_c,
                                    fal: prev,
                                },
                                ty,
                                0,
                                self.timing.op_delay_ns(TimingOp::Mux, ty.total_bits()),
                                None,
                            );
                            self.add_edge(cond_id, mux_id, self.nodes[cond_id].latency, 0, true);
                            self.add_edge(t_c, mux_id, self.nodes[t_c].latency, 0, true);
                            self.add_edge(prev, mux_id, self.nodes[prev].latency, 0, true);
                            merged.insert(k, mux_id);
                        }
                        (None, Some(e)) => {
                            let ty = self
                                .var_types
                                .get(&k)
                                .copied()
                                .unwrap_or_else(|| self.nodes[e].ty);
                            self.env = base_env.clone();
                            let prev = self.read_var(&k, ty)?;
                            let e_c = self.maybe_cast(e, ty);
                            let mux_id = self.add_node(
                                NodeOp::Mux {
                                    cond: cond_id,
                                    tru: prev,
                                    fal: e_c,
                                },
                                ty,
                                0,
                                self.timing.op_delay_ns(TimingOp::Mux, ty.total_bits()),
                                None,
                            );
                            self.add_edge(cond_id, mux_id, self.nodes[cond_id].latency, 0, true);
                            self.add_edge(prev, mux_id, self.nodes[prev].latency, 0, true);
                            self.add_edge(e_c, mux_id, self.nodes[e_c].latency, 0, true);
                            merged.insert(k, mux_id);
                        }
                        (None, None) => {}
                    }
                }
                self.env = merged;
                self.written_mask = merged_mask;
                Ok(())
            }
            HlsStmt::While { .. } => Err(ExtractReject::UnsupportedStmt("while")),
            HlsStmt::For { .. } => Err(ExtractReject::UnsupportedStmt("nested for")),
            HlsStmt::Call { .. } => Err(ExtractReject::UnsupportedStmt("sub-HLS call")),
        }
    }

    fn read_var(&mut self, name: &str, fallback_ty: ScalarTy) -> Result<NodeId, ExtractReject> {
        let ty = self.var_types.get(name).copied().unwrap_or(fallback_ty);
        if self.loop_var.is_none()
            && let Some(inputs) = self.live_inputs
            && !inputs.contains(name)
        {
            if let Some(&id) = self.env.get(name) {
                if self.written_mask.get(name).copied().unwrap_or(0)
                    != full_bit_mask(ty.total_bits())
                {
                    return Err(ExtractReject::UnsupportedExpr(
                        "partial stateful read-before-write in feedforward",
                    ));
                }
                return Ok(id);
            }
            return Err(ExtractReject::UnsupportedExpr(
                "stateful read-before-write in feedforward",
            ));
        }
        if let Some(&id) = self.env.get(name) {
            return Ok(id);
        }
        if self.loop_var.is_some() && self.written_vars.contains(name) {
            self.read_before_write.insert(name.to_owned());
            let id = self.add_node(
                NodeOp::RecRead {
                    var: name.to_owned(),
                },
                ty,
                0,
                0.0,
                None,
            );
            self.rec_reads.insert(name.to_owned(), id);
            self.env.insert(name.to_owned(), id);
            Ok(id)
        } else {
            let id = self.add_node(
                NodeOp::InvariantRead {
                    name: name.to_owned(),
                },
                ty,
                0,
                0.0,
                None,
            );
            self.env.insert(name.to_owned(), id);
            Ok(id)
        }
    }

    fn maybe_bitcast(&mut self, id: NodeId, dst_ty: ScalarTy) -> NodeId {
        if self.nodes[id].ty == dst_ty {
            return id;
        }
        let bc_id = self.add_node(NodeOp::Bitcast { expr: id }, dst_ty, 0, 0.0, None);
        self.add_edge(id, bc_id, self.nodes[id].latency, 0, true);
        bc_id
    }

    fn maybe_cast(&mut self, id: NodeId, dst_ty: ScalarTy) -> NodeId {
        let src_ty = self.nodes[id].ty;
        if src_ty == dst_ty {
            return id;
        }
        let delay = if src_ty.is_float() || dst_ty.is_float() {
            self.timing.op_delay_ns(
                TimingOp::FpCast,
                src_ty.total_bits().max(dst_ty.total_bits()),
            )
        } else {
            0.0
        };
        let cast_id = self.add_node(NodeOp::Cast { expr: id }, dst_ty, 0, delay, None);
        self.add_edge(id, cast_id, self.nodes[id].latency, 0, true);
        if let Some(&aff) = self.affine_map.get(&id) {
            self.affine_map.insert(cast_id, aff);
        }
        cast_id
    }

    fn lower_expr(&mut self, expr: &HlsExpr) -> Result<NodeId, ExtractReject> {
        match expr {
            HlsExpr::Const { value, ty } => {
                let id = self.add_node(NodeOp::Const(*value), *ty, 0, 0.0, None);
                if !ty.is_float()
                    && let Ok(off) = i64::try_from(*value)
                {
                    self.affine_map.insert(
                        id,
                        AffineIndex {
                            stride: 0,
                            offset: off,
                        },
                    );
                }
                Ok(id)
            }
            HlsExpr::Var { name, ty } => self.read_var(name, *ty),
            HlsExpr::MemRead {
                name,
                is_port,
                addr_width,
                elem_ty,
                index,
            } => {
                if !self.allow_mem {
                    return Err(ExtractReject::UnsupportedExpr("mem read in feedforward"));
                }
                let idx_id = self.lower_expr(index)?;
                let affine = self.affine_map.get(&idx_id).copied();
                let rd_id = self.add_node(
                    NodeOp::MemRead {
                        name: name.clone(),
                        is_port: *is_port,
                        addr_width: *addr_width,
                        index: idx_id,
                        affine,
                    },
                    *elem_ty,
                    1,
                    self.timing
                        .op_delay_ns(TimingOp::MemReadOut, elem_ty.total_bits()),
                    Some(ResourceKind::Mem(name.clone())),
                );
                self.add_edge(idx_id, rd_id, self.nodes[idx_id].latency, 0, true);
                self.mem_accesses
                    .entry(name.clone())
                    .or_default()
                    .push((rd_id, false, affine));
                Ok(rd_id)
            }
            HlsExpr::Slice {
                expr: inner,
                low,
                high,
                ty,
            } => {
                let inner_id = self.lower_expr(inner)?;
                let id = self.add_node(
                    NodeOp::Slice {
                        expr: inner_id,
                        low: *low,
                        high: *high,
                    },
                    *ty,
                    0,
                    0.0,
                    None,
                );
                self.add_edge(inner_id, id, self.nodes[inner_id].latency, 0, true);
                Ok(id)
            }
            HlsExpr::DynSlice {
                expr: inner,
                offset,
                width,
                ty,
            } => {
                let inner_id = self.lower_expr(inner)?;
                let off_id = self.lower_expr(offset)?;
                let id = self.add_node(
                    NodeOp::DynSlice {
                        expr: inner_id,
                        offset: off_id,
                        width: *width,
                    },
                    *ty,
                    0,
                    self.timing
                        .op_delay_ns(TimingOp::DynShift, self.nodes[inner_id].ty.total_bits()),
                    None,
                );
                self.add_edge(inner_id, id, self.nodes[inner_id].latency, 0, true);
                self.add_edge(off_id, id, self.nodes[off_id].latency, 0, true);
                Ok(id)
            }
            HlsExpr::Concat { parts, ty } => {
                let mut part_ids = Vec::with_capacity(parts.len());
                for p in parts {
                    part_ids.push(self.lower_expr(p)?);
                }
                let id = self.add_node(
                    NodeOp::Concat {
                        parts: part_ids.clone(),
                    },
                    *ty,
                    0,
                    0.0,
                    None,
                );
                for p in part_ids {
                    self.add_edge(p, id, self.nodes[p].latency, 0, true);
                }
                Ok(id)
            }
            HlsExpr::Cast { expr: inner, ty } => {
                let inner_id = self.lower_expr(inner)?;
                Ok(self.maybe_cast(inner_id, *ty))
            }
            HlsExpr::Bitcast { expr: inner, ty } => {
                let inner_id = self.lower_expr(inner)?;
                Ok(self.maybe_bitcast(inner_id, *ty))
            }
            HlsExpr::Unary {
                op,
                expr: inner,
                ty,
            } => {
                if *op == HlsUnaryOp::Sqrt {
                    return Err(ExtractReject::UnsupportedOp("iterative sqrt in pipeline"));
                }
                let inner_id = self.lower_expr(inner)?;
                if *op == HlsUnaryOp::Neg
                    && let Some(fmt) = ty.float_format()
                {
                    let casted_in = self.maybe_cast(inner_id, *ty);
                    let id = self.add_node(
                        NodeOp::FpNeg {
                            fmt,
                            expr: casted_in,
                        },
                        *ty,
                        0,
                        self.timing.op_delay_ns(TimingOp::Bitwise, 1),
                        None,
                    );
                    self.add_edge(casted_in, id, self.nodes[casted_in].latency, 0, true);
                    return Ok(id);
                }
                let top = TimingModel::unary_op_timing(*op);
                let delay = self.timing.op_delay_ns(top, ty.total_bits());
                let id = self.add_node(
                    NodeOp::Unary {
                        op: *op,
                        expr: inner_id,
                    },
                    *ty,
                    0,
                    delay,
                    None,
                );
                self.add_edge(inner_id, id, self.nodes[inner_id].latency, 0, true);
                if *op == HlsUnaryOp::Neg
                    && let Some(aff) = self.affine_map.get(&inner_id).copied()
                {
                    self.affine_map.insert(
                        id,
                        AffineIndex {
                            stride: -aff.stride,
                            offset: -aff.offset,
                        },
                    );
                }
                Ok(id)
            }
            HlsExpr::Binary { op, lhs, rhs, ty } => {
                if matches!(op, HlsBinOp::Div | HlsBinOp::Mod) {
                    return Err(ExtractReject::UnsupportedOp(
                        "iterative div/mod in pipeline",
                    ));
                }
                let l_id = self.lower_expr(lhs)?;
                let r_id = self.lower_expr(rhs)?;
                if let Some(fmt) = ty.float_format()
                    && matches!(op, HlsBinOp::Add | HlsBinOp::Sub | HlsBinOp::Mul)
                {
                    let l_id = self.maybe_cast(l_id, *ty);
                    let r_id = self.maybe_cast(r_id, *ty);
                    let stages = 3u32;
                    let id = self.add_node(
                        NodeOp::PipeFp {
                            op: *op,
                            fmt,
                            lhs: l_id,
                            rhs: r_id,
                            stages,
                        },
                        *ty,
                        stages,
                        self.timing
                            .op_delay_ns(TimingOp::PipeFpOut, ty.total_bits()),
                        None,
                    );
                    self.add_edge(l_id, id, self.nodes[l_id].latency, 0, true);
                    self.add_edge(r_id, id, self.nodes[r_id].latency, 0, true);
                    return Ok(id);
                }
                if matches!(
                    op,
                    HlsBinOp::Eq
                        | HlsBinOp::Neq
                        | HlsBinOp::Lt
                        | HlsBinOp::Le
                        | HlsBinOp::Gt
                        | HlsBinOp::Ge
                ) && let Some(fmt) = self.nodes[l_id]
                    .ty
                    .float_format()
                    .or_else(|| self.nodes[r_id].ty.float_format())
                {
                    let cmp_ty = ScalarTy::Float(fmt);
                    let l_id = self.maybe_cast(l_id, cmp_ty);
                    let r_id = self.maybe_cast(r_id, cmp_ty);
                    let id = self.add_node(
                        NodeOp::FpCmp {
                            op: *op,
                            fmt,
                            lhs: l_id,
                            rhs: r_id,
                        },
                        *ty,
                        0,
                        self.timing.op_delay_ns(TimingOp::FpCmp, fmt.total_bits()),
                        None,
                    );
                    self.add_edge(l_id, id, self.nodes[l_id].latency, 0, true);
                    self.add_edge(r_id, id, self.nodes[r_id].latency, 0, true);
                    return Ok(id);
                }
                if *op == HlsBinOp::Mul {
                    let stages = self
                        .timing
                        .mult_pipeline_stages(ty.total_bits(), self.budget_ns);
                    let id = self.add_node(
                        NodeOp::PipeMul {
                            lhs: l_id,
                            rhs: r_id,
                            stages,
                        },
                        *ty,
                        stages,
                        self.timing
                            .op_delay_ns(TimingOp::PipeMultOut, ty.total_bits()),
                        None,
                    );
                    self.add_edge(l_id, id, self.nodes[l_id].latency, 0, true);
                    self.add_edge(r_id, id, self.nodes[r_id].latency, 0, true);
                    // Propagate affine index if multiplying loop var by a constant.
                    if let (Some(la), Some(ra)) = (
                        self.affine_map.get(&l_id).copied(),
                        self.affine_map.get(&r_id).copied(),
                    ) {
                        if la.stride == 0 {
                            self.affine_map.insert(
                                id,
                                AffineIndex {
                                    stride: ra.stride.saturating_mul(la.offset),
                                    offset: ra.offset.saturating_mul(la.offset),
                                },
                            );
                        } else if ra.stride == 0 {
                            self.affine_map.insert(
                                id,
                                AffineIndex {
                                    stride: la.stride.saturating_mul(ra.offset),
                                    offset: la.offset.saturating_mul(ra.offset),
                                },
                            );
                        }
                    }
                    return Ok(id);
                }
                let rhs_is_const = matches!(self.nodes[r_id].op, NodeOp::Const(_));
                let delay = TimingModel::bin_op_timing(*op, rhs_is_const)
                    .map(|top| {
                        let w = self.nodes[l_id]
                            .ty
                            .total_bits()
                            .max(self.nodes[r_id].ty.total_bits())
                            .max(ty.total_bits());
                        self.timing.op_delay_ns(top, w)
                    })
                    .unwrap_or(0.0);
                let id = self.add_node(
                    NodeOp::Binary {
                        op: *op,
                        lhs: l_id,
                        rhs: r_id,
                    },
                    *ty,
                    0,
                    delay,
                    None,
                );
                self.add_edge(l_id, id, self.nodes[l_id].latency, 0, true);
                self.add_edge(r_id, id, self.nodes[r_id].latency, 0, true);
                if let (Some(la), Some(ra)) = (
                    self.affine_map.get(&l_id).copied(),
                    self.affine_map.get(&r_id).copied(),
                ) {
                    match op {
                        HlsBinOp::Add => {
                            self.affine_map.insert(
                                id,
                                AffineIndex {
                                    stride: la.stride.saturating_add(ra.stride),
                                    offset: la.offset.saturating_add(ra.offset),
                                },
                            );
                        }
                        HlsBinOp::Sub => {
                            self.affine_map.insert(
                                id,
                                AffineIndex {
                                    stride: la.stride.saturating_sub(ra.stride),
                                    offset: la.offset.saturating_sub(ra.offset),
                                },
                            );
                        }
                        _ => {}
                    }
                }
                Ok(id)
            }
            HlsExpr::Ternary { cond, tru, fal, ty } => {
                let c_id = self.lower_expr(cond)?;
                let t_id = self.lower_expr(tru)?;
                let f_id = self.lower_expr(fal)?;
                let t_c = self.maybe_cast(t_id, *ty);
                let f_c = self.maybe_cast(f_id, *ty);
                let id = self.add_node(
                    NodeOp::Mux {
                        cond: c_id,
                        tru: t_c,
                        fal: f_c,
                    },
                    *ty,
                    0,
                    self.timing.op_delay_ns(TimingOp::Mux, ty.total_bits()),
                    None,
                );
                self.add_edge(c_id, id, self.nodes[c_id].latency, 0, true);
                self.add_edge(t_c, id, self.nodes[t_c].latency, 0, true);
                self.add_edge(f_c, id, self.nodes[f_c].latency, 0, true);
                Ok(id)
            }
            HlsExpr::Call { .. } => Err(ExtractReject::UnsupportedExpr("sub-HLS call in pipeline")),
        }
    }

    fn add_memory_dependences(&mut self) {
        let accesses_by_mem = std::mem::take(&mut self.mem_accesses);
        for (mem_name, list) in accesses_by_mem {
            let mut aliasing_noted = false;
            for i in 0..list.len() {
                for j in (i + 1)..list.len() {
                    let (n1, w1, aff1) = list[i];
                    let (n2, w2, aff2) = list[j];
                    if !w1 && !w2 {
                        continue; // Read-after-read: no data dependence (only port ResMII).
                    }
                    match (aff1, aff2) {
                        (Some(a1), Some(a2)) if a1.stride == a2.stride && a1.stride != 0 => {
                            let diff = a1.offset - a2.offset;
                            if diff % a1.stride != 0 {
                                // Disjoint residue classes (e.g. `m[2*i]` vs `m[2*i+1]`).
                                continue;
                            }
                            let dist = diff / a1.stride;
                            if dist == 0 {
                                // Same-iteration dependence (RAW, WAR, or WAW in program order).
                                self.add_edge(n1, n2, 1, 0, false);
                            } else if dist > 0 {
                                // Iteration k's `n1` aliases iteration (k + dist)'s `n2`.
                                self.add_edge(n1, n2, 1, dist as u32, false);
                            } else {
                                // Iteration k's `n2` aliases iteration (k + |dist|)'s `n1`.
                                self.add_edge(n2, n1, 1, (-dist) as u32, false);
                            }
                        }
                        (Some(a1), Some(a2)) if a1.stride == 0 && a2.stride == 0 => {
                            if a1.offset == a2.offset {
                                self.add_edge(n1, n2, 1, 0, false);
                                self.add_edge(n2, n1, 1, 1, false);
                            }
                        }
                        _ => {
                            // Non-affine / dynamic index aliasing: conservative distance-1 hazard.
                            self.add_edge(n1, n2, 1, 0, false);
                            self.add_edge(n2, n1, 1, 1, false);
                            if !aliasing_noted {
                                aliasing_noted = true;
                                self.bottlenecks.push(Bottleneck {
                                    kind: BottleneckKind::MemoryAliasing {
                                        mem: mem_name.clone(),
                                    },
                                    message: format!(
                                        "non-affine index on mem '{mem_name}' forced conservative distance-1 dependence"
                                    ),
                                });
                            }
                        }
                    }
                }
            }
        }
    }
}

fn contains_mem_write(stmts: &[HlsStmt]) -> bool {
    for stmt in stmts {
        match stmt {
            HlsStmt::Assign {
                target: HlsLValue::Mem { .. },
                ..
            } => return true,
            HlsStmt::Seq(s) | HlsStmt::Par(s) => {
                if contains_mem_write(s) {
                    return true;
                }
            }
            HlsStmt::If {
                then_body,
                else_body,
                ..
            } if contains_mem_write(then_body) || contains_mem_write(else_body) => {
                return true;
            }
            _ => {}
        }
    }
    false
}
