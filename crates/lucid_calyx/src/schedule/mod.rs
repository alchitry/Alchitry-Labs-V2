//! Phase 2 automatic timing-driven & modulo loop pipelining scheduler.
//!
//! Pipeline architecture:
//! 1. [`dfg`] extracts a typed SSA data-flow and dependence graph (`LoopDfg`)
//!    with scalar recurrence detection and affine memory index analysis,
//!    computing exact `ResMII` and `RecMII`.
//! 2. [`sdc`] solves Systems of Difference Constraints (SDC) with
//!    timing-driven combinational chaining cuts (using [`crate::timing`]) and
//!    modulo resource reservation tables.
//! 3. [`pipeline`] lowers scheduled `pipeline for` loops directly into
//!    overlapped Calyx pipeline groups, generates true `II = 1` streaming SV
//!    modules with registered 2-entry `#[backpressure]` skid buffers for
//!    feed-forward `hls pipeline`s, and performs timing-driven combinational
//!    stage cutting for standalone expressions.

pub mod dfg;
pub mod pipeline;
pub mod sdc;

use std::fmt;

/// Kind of scheduled HLS region reported in [`ScheduleReport`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScheduleKind {
    /// Call-and-wait `hls module` (reporting timing cuts on combinational paths).
    Module,
    /// Streaming `hls pipeline` (feed-forward or core-backed).
    Pipeline { backpressure: bool },
    /// Modulo-pipelined `pipeline for` loop inside a module or pipeline.
    PipelineFor { loop_var: String },
}

/// Reason why a pipeline's achieved `II` or latency could not be reduced further.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BottleneckKind {
    /// Single-port memory accessed multiple times per iteration.
    MemoryPort { mem: String, accesses: u32 },
    /// Loop-carried scalar or memory recurrence cycle.
    Recurrence {
        signal: String,
        latency: u32,
        distance: u32,
    },
    /// Unproven dynamic memory index aliasing forced conservative serialization.
    MemoryAliasing { mem: String },
    /// Timing-driven combinational cut inserted to meet clock budget.
    TimingCut { cuts: u32 },
    /// User-specified `#[ii(N)]` constrained the initiation interval.
    RequestedIi { ii: u32 },
    /// Non-pipelined iterative/control core backing an `hls pipeline`.
    SequentialCore { min_cycles: u32 },
}

/// Human-readable scheduling bottleneck entry for IDE inlay hints and diagnostics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bottleneck {
    pub kind: BottleneckKind,
    pub message: String,
}

/// Structured scheduling summary produced for every compiled HLS module,
/// streaming `hls pipeline`, and `pipeline for` loop.
#[derive(Clone, Debug, PartialEq)]
pub struct ScheduleReport {
    pub module_name: String,
    pub kind: ScheduleKind,
    pub achieved_ii: u32,
    pub stage_count: u32,
    pub total_latency: Option<u64>,
    /// `(min_cycles, max_cycles)`:
    /// - `(n, Some(n))` for an exact static latency
    /// - `(lo, Some(hi))` for a bounded branch range
    /// - `(lo, None)` for a dynamic latency with lower bound `lo`
    pub latency_range: Option<(u64, Option<u64>)>,
    pub effective_clock_ns: f64,
    pub combinational_budget_ns: f64,
    pub timing_cuts: u32,
    pub res_mii: u32,
    pub rec_mii: u32,
    pub bottlenecks: Vec<Bottleneck>,
}

impl fmt::Display for ScheduleReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "II = {}, stages = {}",
            self.achieved_ii, self.stage_count
        )?;
        if let Some(lat) = self.total_latency {
            write!(f, ", latency = {lat} cycles")?;
        } else if let Some((min, Some(max))) = self.latency_range {
            write!(f, ", latency = {min}-{max} cycles")?;
        } else if let Some((min, None)) = self.latency_range {
            if min > 0 {
                write!(f, ", latency = dynamic (min {min} cycles)")?;
            } else {
                write!(f, ", latency = dynamic")?;
            }
        }
        if let Some(first) = self.bottlenecks.first() {
            write!(f, " ({})", first.message)?;
        }
        Ok(())
    }
}
