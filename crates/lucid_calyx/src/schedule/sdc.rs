//! SDC (System of Difference Constraints) modulo & timing-driven scheduler.
//!
//! Solves integer stage assignments `t[v] >= 0` using Bellman-Ford,
//! automatically inserts register cuts whenever intra-cycle combinational
//! chaining exceeds the target FPGA family's per-cycle delay budget, and
//! enforces modulo resource reservation tables (`t[u] mod II` unique per
//! single-port memory).

use std::collections::{BTreeMap, HashSet};

use crate::schedule::dfg::{DepEdge, LoopDfg, NodeId, NodeOp, ResourceKind};
use crate::schedule::{Bottleneck, BottleneckKind, ScheduleKind, ScheduleReport};

/// Result of scheduling a [`LoopDfg`].
#[derive(Clone, Debug)]
pub struct ScheduledDfg {
    pub ii: u32,
    /// Number of pipeline stages (`0..stage_count`).
    pub stage_count: u32,
    /// Scheduled start stage `t[v]` for every node `v` in `dfg.nodes`.
    pub node_stage: Vec<u32>,
    /// Number of timing-driven combinational cuts inserted to meet clock budget.
    pub timing_cuts: u32,
    pub report: ScheduleReport,
}

/// Computes `RecMII` (minimum II required by loop-carried recurrence cycles)
/// using exact Bellman-Ford feasibility search on `dfg.edges`.
pub fn compute_rec_mii(dfg: &LoopDfg) -> u32 {
    let has_back_edge = dfg.edges.iter().any(|e| e.distance > 0);
    if !has_back_edge || dfg.nodes.is_empty() {
        return 1;
    }
    for ii in 1..=64u32 {
        if bellman_ford(dfg.nodes.len(), &dfg.edges, &[], ii).is_some() {
            return ii;
        }
    }
    64
}

/// Schedules a `pipeline for` loop DFG with modulo resource reservation and
/// timing-driven combinational stage cuts.
#[allow(clippy::too_many_arguments)]
pub fn schedule_modulo(
    module_name: &str,
    loop_var: &str,
    dfg: &LoopDfg,
    trip_count: Option<u64>,
    requested_ii: Option<u32>,
    effective_clock_ns: f64,
    budget_ns: f64,
) -> Option<ScheduledDfg> {
    let rec_mii = compute_rec_mii(dfg);
    let min_ii = dfg
        .res_mii
        .max(rec_mii)
        .max(requested_ii.unwrap_or(1))
        .max(1);
    let max_ii = (min_ii + 32).max(64);

    for ii in min_ii..=max_ii {
        if let Some((node_stage, timing_cuts)) = try_schedule_at_ii(dfg, ii, budget_ns, true) {
            let stage_count = compute_stage_count(dfg, &node_stage);
            let total_latency = trip_count.map(|n| {
                if n == 0 {
                    0
                } else {
                    (n - 1) * u64::from(ii) + u64::from(stage_count)
                }
            });
            let mut bottlenecks = dfg.bottlenecks.clone();
            if rec_mii > 1 && ii == rec_mii {
                let sig = dfg
                    .recurrent_vars
                    .iter()
                    .next()
                    .cloned()
                    .unwrap_or_else(|| "loop_state".to_owned());
                bottlenecks.push(Bottleneck {
                    kind: BottleneckKind::Recurrence {
                        signal: sig.clone(),
                        latency: rec_mii,
                        distance: 1,
                    },
                    message: format!("loop-carried recurrence on '{sig}' limits II >= {rec_mii}"),
                });
            }
            if let Some(req) = requested_ii
                && req >= dfg.res_mii.max(rec_mii)
                && req > 1
                && ii == req
            {
                bottlenecks.push(Bottleneck {
                    kind: BottleneckKind::RequestedIi { ii: req },
                    message: format!("constrained by #[ii({req})]"),
                });
            }
            if timing_cuts > 0 {
                bottlenecks.push(Bottleneck {
                    kind: BottleneckKind::TimingCut { cuts: timing_cuts },
                    message: format!(
                        "{timing_cuts} timing-driven pipeline cut(s) inserted for {:.1} ns budget",
                        budget_ns
                    ),
                });
            }
            let report = ScheduleReport {
                module_name: module_name.to_owned(),
                kind: ScheduleKind::PipelineFor {
                    loop_var: loop_var.to_owned(),
                },
                achieved_ii: ii,
                stage_count,
                total_latency,
                latency_range: total_latency.map(|lat| (lat, Some(lat))),
                effective_clock_ns,
                combinational_budget_ns: budget_ns,
                timing_cuts,
                res_mii: dfg.res_mii,
                rec_mii,
                bottlenecks,
            };
            return Some(ScheduledDfg {
                ii,
                stage_count,
                node_stage,
                timing_cuts,
                report,
            });
        }
    }
    None
}

/// Schedules a feed-forward `hls pipeline` DFG at `II = 1` with automatic
/// timing-driven combinational stage cuts.
pub fn schedule_feedforward(
    module_name: &str,
    backpressure: bool,
    dfg: &LoopDfg,
    effective_clock_ns: f64,
    budget_ns: f64,
) -> ScheduledDfg {
    let (node_stage, timing_cuts) = try_schedule_at_ii(dfg, 1, budget_ns, false)
        .unwrap_or_else(|| (vec![0; dfg.nodes.len()], 0));
    // Every feed-forward streaming pipeline has at least 1 output register stage
    // (so outputs are cleanly registered and aligned with `out_valid`).
    let mut stage_count = compute_stage_count(dfg, &node_stage).max(1);
    // If the final output-writing combinational ops sit at stage `S - 1`, their
    // registered capture lands at stage `S` (1 stage after `node_stage[out]`).
    for &(_, out_id) in &dfg.output_writes {
        let end = node_stage[out_id] + dfg.nodes[out_id].latency + 1;
        if end > stage_count {
            stage_count = end;
        }
    }

    let mut bottlenecks = Vec::new();
    if timing_cuts > 0 {
        bottlenecks.push(Bottleneck {
            kind: BottleneckKind::TimingCut { cuts: timing_cuts },
            message: format!(
                "{timing_cuts} timing-driven stage cut(s) inserted for {:.1} ns budget",
                budget_ns
            ),
        });
    }

    let report = ScheduleReport {
        module_name: module_name.to_owned(),
        kind: ScheduleKind::Pipeline { backpressure },
        achieved_ii: 1,
        stage_count,
        total_latency: Some(u64::from(stage_count)),
        latency_range: Some((u64::from(stage_count), Some(u64::from(stage_count)))),
        effective_clock_ns,
        combinational_budget_ns: budget_ns,
        timing_cuts,
        res_mii: 1,
        rec_mii: 1,
        bottlenecks,
    };

    ScheduledDfg {
        ii: 1,
        stage_count,
        node_stage,
        timing_cuts,
        report,
    }
}

/// Lower-bound pin `t[node] >= min_stage` used during resource conflict repair.
#[derive(Clone, Copy, Debug)]
struct LowerBound {
    node: NodeId,
    min_stage: u32,
}

fn try_schedule_at_ii(
    dfg: &LoopDfg,
    ii: u32,
    budget_ns: f64,
    pull_invariants: bool,
) -> Option<(Vec<u32>, u32)> {
    let n = dfg.nodes.len();
    if n == 0 {
        return Some((Vec::new(), 0));
    }

    let mut edges = dfg.edges.clone();
    let mut pins: Vec<LowerBound> = Vec::new();
    let mut timing_cuts = 0u32;

    // Iteratively solve SDC, apply timing-driven combinational cuts, and resolve
    // modulo resource conflicts until a fixed point is reached.
    for _iter in 0..128 {
        let mut t = bellman_ford(n, &edges, &pins, ii)?;
        pull_reads_late(dfg, &mut t, pull_invariants);

        // 1. Check intra-cycle combinational chaining against `budget_ns`.
        if let Some((cut_from, cut_to, new_lat)) = find_timing_violation(dfg, &edges, &t, budget_ns)
        {
            edges.push(DepEdge {
                from: cut_from,
                to: cut_to,
                latency: new_lat,
                distance: 0,
                is_data: true,
            });
            timing_cuts += 1;
            continue;
        }

        // 2. Check modulo resource reservation (`t[u] mod II` unique per resource).
        if let Some((conflict_node, new_min_stage)) = find_resource_conflict(dfg, &t, ii) {
            pins.push(LowerBound {
                node: conflict_node,
                min_stage: new_min_stage,
            });
            continue;
        }

        return Some((t, timing_cuts));
    }

    None
}

/// Solves `t[to] - t[from] >= latency - ii * distance` and `t[v] >= pin` for
/// minimum non-negative integers `t[v] >= 0` via Bellman-Ford.
/// Returns `None` if a positive cycle makes the constraints infeasible at `ii`.
fn bellman_ford(n: usize, edges: &[DepEdge], pins: &[LowerBound], ii: u32) -> Option<Vec<u32>> {
    let mut t = vec![0i64; n];
    for pin in pins {
        if i64::from(pin.min_stage) > t[pin.node] {
            t[pin.node] = i64::from(pin.min_stage);
        }
    }
    let ii_i = i64::from(ii);

    for pass in 0..=n {
        let mut changed = false;
        for e in edges {
            let weight = i64::from(e.latency) - ii_i * i64::from(e.distance);
            let candidate = t[e.from] + weight;
            if candidate > t[e.to] {
                if pass == n {
                    return None; // Positive cycle -> infeasible at this II!
                }
                t[e.to] = candidate;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    t.into_iter().map(|v| u32::try_from(v).ok()).collect()
}

/// Pulls `RecRead` and `Const` (and loop-invariant `InvariantRead` when
/// `pull_invariants` is true) as late as their earliest consumer stage.
///
/// In streaming feed-forward pipelines (`pull_invariants == false`), input
/// ports (`InvariantRead`) arrive on stage 0 and change every cycle, so they
/// MUST remain anchored at stage 0 and be delay-registered to later stages!
fn pull_reads_late(dfg: &LoopDfg, t: &mut [u32], pull_invariants: bool) {
    let mut earliest_consumer: Vec<Option<u32>> = vec![None; dfg.nodes.len()];
    for e in &dfg.edges {
        if e.distance == 0 {
            let needed = t[e.to].saturating_sub(e.latency);
            earliest_consumer[e.from] = Some(match earliest_consumer[e.from] {
                Some(cur) => cur.min(needed),
                None => needed,
            });
        }
    }
    for (id, node) in dfg.nodes.iter().enumerate() {
        let can_pull = match node.op {
            NodeOp::RecRead { .. } | NodeOp::Const(_) => true,
            NodeOp::InvariantRead { .. } => pull_invariants,
            _ => false,
        };
        if can_pull
            && let Some(target) = earliest_consumer[id]
            && target > t[id]
        {
            t[id] = target;
        }
    }
}

/// Finds the first combinational path in the current schedule whose cumulative
/// intra-cycle delay exceeds `budget_ns`, returning `(pred, node, cut_latency)`
/// to insert a 1-cycle pipeline register cut between `pred` and `node`.
fn find_timing_violation(
    dfg: &LoopDfg,
    edges: &[DepEdge],
    t: &[u32],
    budget_ns: f64,
) -> Option<(NodeId, NodeId, u32)> {
    let n = dfg.nodes.len();
    // Order nodes by `(stage, id)` — valid topological order for `d == 0, L == 0`
    // because DFG nodes are emitted in SSA definition-before-use order.
    let mut order: Vec<NodeId> = (0..n).collect();
    order.sort_by_key(|&id| (t[id], id));

    let mut incoming: Vec<Vec<&DepEdge>> = vec![Vec::new(); n];
    for e in edges {
        if e.distance == 0 && e.is_data {
            incoming[e.to].push(e);
        }
    }

    // `arr_out[u]` = arrival time (ns) of `u`'s output in stage `t[u] + latency(u)`.
    let mut arr_out = vec![0.0f64; n];
    for &v in &order {
        let node = &dfg.nodes[v];
        // Compute arrival at `v`'s inputs within stage `t[v]`.
        let mut max_in = 0.0f64;
        let mut crit_pred: Option<(NodeId, u32)> = None;
        for e in &incoming[v] {
            let u = e.from;
            let prod_stage = t[u] + dfg.nodes[u].latency;
            if prod_stage == t[v] {
                // Same-cycle combinational feed from `u` into `v`!
                let cand = arr_out[u];
                if cand > max_in {
                    max_in = cand;
                    crit_pred = Some((u, dfg.nodes[u].latency));
                }
            }
        }
        let total_in_stage = max_in + node.delay_ns;
        if total_in_stage > budget_ns
            && max_in > 0.0
            && node.delay_ns > 0.0
            && let Some((u_crit, u_lat)) = crit_pred
        {
            // Insert a 1-cycle register cut between `u_crit` and `v`.
            return Some((u_crit, v, u_lat + 1));
        }

        if node.latency > 0 {
            // Sequential node's output emerges cleanly in stage `t[v] + latency`
            // with only its output clock-to-Q delay (e.g. BRAM or PipeMul out).
            arr_out[v] = node.delay_ns;
        } else {
            arr_out[v] = total_in_stage;
        }
    }

    None
}

/// Checks if two nodes sharing a single-port resource are scheduled in the same
/// congruence class modulo `ii`. Returns `(later_node, min_next_stage)` to bump.
fn find_resource_conflict(dfg: &LoopDfg, t: &[u32], ii: u32) -> Option<(NodeId, u32)> {
    let mut by_res: BTreeMap<&ResourceKind, Vec<NodeId>> = BTreeMap::new();
    for node in &dfg.nodes {
        if let Some(res) = &node.resource {
            by_res.entry(res).or_default().push(node.id);
        }
    }
    for nodes in by_res.values_mut() {
        nodes.sort_by_key(|&id| (t[id], id));
        let mut reserved: HashSet<u32> = HashSet::new();
        for &id in nodes.iter() {
            let slot = t[id] % ii;
            if !reserved.insert(slot) {
                // Find nearest future stage `> t[id]` whose modulo slot is free.
                for delta in 1..=ii {
                    let next_stage = t[id] + delta;
                    if !reserved.contains(&(next_stage % ii)) {
                        return Some((id, next_stage));
                    }
                }
                return Some((id, t[id] + 1));
            }
        }
    }
    None
}

fn compute_stage_count(dfg: &LoopDfg, t: &[u32]) -> u32 {
    let mut max_end = 1u32;
    for (id, node) in dfg.nodes.iter().enumerate() {
        let end = t[id] + node.latency.max(1);
        if end > max_end {
            max_end = end;
        }
    }
    max_end
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use crate::compile::TargetFamily;
    use crate::hir::{HlsBinOp, HlsExpr, HlsLValue, HlsStmt, ScalarTy};
    use crate::schedule::dfg::{extract_feedforward_dfg, extract_loop_dfg};
    use crate::timing::TimingModel;

    use super::*;

    #[test]
    fn dot_product_schedules_at_ii_1_on_both_families() {
        let body = vec![HlsStmt::Assign {
            target: HlsLValue::Var {
                name: "sum".to_owned(),
                ty: ScalarTy::uint(32),
            },
            value: HlsExpr::Binary {
                op: HlsBinOp::Add,
                lhs: Box::new(HlsExpr::Var {
                    name: "sum".to_owned(),
                    ty: ScalarTy::uint(32),
                }),
                rhs: Box::new(HlsExpr::Binary {
                    op: HlsBinOp::Mul,
                    lhs: Box::new(HlsExpr::MemRead {
                        name: "a".to_owned(),
                        is_port: true,
                        addr_width: 4,
                        elem_ty: ScalarTy::uint(16),
                        index: Box::new(HlsExpr::Var {
                            name: "i".to_owned(),
                            ty: ScalarTy::uint(4),
                        }),
                    }),
                    rhs: Box::new(HlsExpr::MemRead {
                        name: "b".to_owned(),
                        is_port: true,
                        addr_width: 4,
                        elem_ty: ScalarTy::uint(16),
                        index: Box::new(HlsExpr::Var {
                            name: "i".to_owned(),
                            ty: ScalarTy::uint(4),
                        }),
                    }),
                    ty: ScalarTy::uint(32),
                }),
                ty: ScalarTy::uint(32),
            },
        }];

        let mut vars = HashMap::new();
        vars.insert("sum".to_owned(), ScalarTy::uint(32));

        for target in [TargetFamily::Artix7, TargetFamily::Ice40] {
            let tm = TimingModel::for_target(target);
            let budget = tm.combinational_budget_ns(None, Some(10.0), None);
            let dfg = extract_loop_dfg("i", 4, &body, &vars, &tm, budget).unwrap();
            let sched = schedule_modulo("dot", "i", &dfg, Some(16), None, 10.0, budget).unwrap();
            assert_eq!(sched.ii, 1, "dot product should achieve II=1 on {target:?}");
            assert!(sched.stage_count >= 4);
        }
    }

    #[test]
    fn single_port_mem_double_read_forces_res_mii_2() {
        // sum = sum + a[i] + a[i + 1]  -> 2 reads of single-port mem `a` => ResMII = 2, II = 2!
        let i_var = HlsExpr::Var {
            name: "i".to_owned(),
            ty: ScalarTy::uint(4),
        };
        let i_plus_1 = HlsExpr::Binary {
            op: HlsBinOp::Add,
            lhs: Box::new(i_var.clone()),
            rhs: Box::new(HlsExpr::Const {
                value: 1,
                ty: ScalarTy::uint(4),
            }),
            ty: ScalarTy::uint(4),
        };
        let body = vec![HlsStmt::Assign {
            target: HlsLValue::Var {
                name: "sum".to_owned(),
                ty: ScalarTy::uint(32),
            },
            value: HlsExpr::Binary {
                op: HlsBinOp::Add,
                lhs: Box::new(HlsExpr::Var {
                    name: "sum".to_owned(),
                    ty: ScalarTy::uint(32),
                }),
                rhs: Box::new(HlsExpr::Binary {
                    op: HlsBinOp::Add,
                    lhs: Box::new(HlsExpr::MemRead {
                        name: "a".to_owned(),
                        is_port: false,
                        addr_width: 4,
                        elem_ty: ScalarTy::uint(16),
                        index: Box::new(i_var),
                    }),
                    rhs: Box::new(HlsExpr::MemRead {
                        name: "a".to_owned(),
                        is_port: false,
                        addr_width: 4,
                        elem_ty: ScalarTy::uint(16),
                        index: Box::new(i_plus_1),
                    }),
                    ty: ScalarTy::uint(32),
                }),
                ty: ScalarTy::uint(32),
            },
        }];

        let mut vars = HashMap::new();
        vars.insert("sum".to_owned(), ScalarTy::uint(32));
        let tm = TimingModel::for_target(TargetFamily::Artix7);
        let budget = tm.combinational_budget_ns(None, Some(10.0), None);
        let dfg = extract_loop_dfg("i", 4, &body, &vars, &tm, budget).unwrap();
        assert_eq!(dfg.res_mii, 2);

        let sched = schedule_modulo("win2", "i", &dfg, Some(8), None, 10.0, budget).unwrap();
        assert_eq!(sched.ii, 2);
        // The two MemReads on `a` must occupy distinct modulo-2 slots!
        let mem_stages: Vec<u32> = dfg
            .nodes
            .iter()
            .filter(|n| matches!(n.op, NodeOp::MemRead { .. }))
            .map(|n| sched.node_stage[n.id] % sched.ii)
            .collect();
        assert_eq!(mem_stages.len(), 2);
        assert_ne!(mem_stages[0], mem_stages[1]);
    }

    #[test]
    fn mult_recurrence_forces_rec_mii_greater_than_1() {
        // acc = acc * 3 + 1  -> mult is on the recurrence cycle => RecMII >= 3!
        let body = vec![HlsStmt::Assign {
            target: HlsLValue::Var {
                name: "acc".to_owned(),
                ty: ScalarTy::uint(32),
            },
            value: HlsExpr::Binary {
                op: HlsBinOp::Add,
                lhs: Box::new(HlsExpr::Binary {
                    op: HlsBinOp::Mul,
                    lhs: Box::new(HlsExpr::Var {
                        name: "acc".to_owned(),
                        ty: ScalarTy::uint(32),
                    }),
                    rhs: Box::new(HlsExpr::Const {
                        value: 3,
                        ty: ScalarTy::uint(32),
                    }),
                    ty: ScalarTy::uint(32),
                }),
                rhs: Box::new(HlsExpr::Const {
                    value: 1,
                    ty: ScalarTy::uint(32),
                }),
                ty: ScalarTy::uint(32),
            },
        }];

        let mut vars = HashMap::new();
        vars.insert("acc".to_owned(), ScalarTy::uint(32));
        let tm = TimingModel::for_target(TargetFamily::Artix7);
        let budget = tm.combinational_budget_ns(None, Some(10.0), None);
        let dfg = extract_loop_dfg("i", 4, &body, &vars, &tm, budget).unwrap();
        let rec = compute_rec_mii(&dfg);
        assert!(
            rec >= 4,
            "expected RecMII >= 4 for 3-stage mult recurrence, got {rec}"
        );
        let sched = schedule_modulo("lcg", "i", &dfg, Some(8), None, 10.0, budget).unwrap();
        assert_eq!(sched.ii, rec);
    }

    #[test]
    fn timing_driven_cuts_insert_more_stages_on_ice40_than_artix7() {
        // Deep 32-bit adder chain: (((a + b) + c) + d) + e
        let v = |name: &str| HlsExpr::Var {
            name: name.to_owned(),
            ty: ScalarTy::uint(32),
        };
        let add = |l, r| HlsExpr::Binary {
            op: HlsBinOp::Add,
            lhs: Box::new(l),
            rhs: Box::new(r),
            ty: ScalarTy::uint(32),
        };
        let chain = add(add(add(add(v("a"), v("b")), v("c")), v("d")), v("e"));
        let body = vec![HlsStmt::Assign {
            target: HlsLValue::Var {
                name: "y".to_owned(),
                ty: ScalarTy::uint(32),
            },
            value: chain,
        }];
        let mut vars = HashMap::new();
        for name in ["a", "b", "c", "d", "e", "y"] {
            vars.insert(name.to_owned(), ScalarTy::uint(32));
        }

        let ice_tm = TimingModel::for_target(TargetFamily::Ice40);
        let ice_budget = ice_tm.combinational_budget_ns(None, Some(10.0), None);
        let ice_dfg = extract_feedforward_dfg(&body, &vars, &ice_tm, ice_budget).unwrap();
        let ice_sched = schedule_feedforward("chain", false, &ice_dfg, 10.0, ice_budget);

        let a7_tm = TimingModel::for_target(TargetFamily::Artix7);
        let a7_budget = a7_tm.combinational_budget_ns(None, Some(10.0), None);
        let a7_dfg = extract_feedforward_dfg(&body, &vars, &a7_tm, a7_budget).unwrap();
        let a7_sched = schedule_feedforward("chain", false, &a7_dfg, 10.0, a7_budget);

        assert!(
            ice_sched.timing_cuts > a7_sched.timing_cuts,
            "iCE40 at 100MHz should insert more timing cuts ({}) than Artix-7 ({})",
            ice_sched.timing_cuts,
            a7_sched.timing_cuts
        );
        assert!(ice_sched.stage_count > a7_sched.stage_count);
    }
}
