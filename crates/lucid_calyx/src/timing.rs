//! Per-family FPGA combinational and sequential timing models used by the
//! Phase 2 SDC scheduler, automatic combinational stage cutter, and pipeline
//! generator.
//!
//! Delays are calibrated in nanoseconds against representative Lattice iCE40
//! HX8K (`nextpnr-ice40` / `icetime`, Alchitry Cu) and Xilinx Artix-7 -1 speed
//! grade (`DSP48E1` / `CARRY4` / `LUT6`, Alchitry Au / Pt) timing reports.

use crate::compile::TargetFamily;
use crate::hir::{HlsBinOp, HlsUnaryOp};

/// Default clock period (100 MHz = 10.0 ns) when neither `.acf` constraints nor
/// `#[target_freq(...)]` specify a frequency.
pub const DEFAULT_CLOCK_PERIOD_NS: f64 = 10.0;

/// Default routing/STA safety margin (20% = 2000 bps).
pub const DEFAULT_CLOCK_MARGIN: f64 = 0.20;

/// Operation class used to query combinational path delay in nanoseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimingOp {
    /// Zero-cost wiring / constant / static slice / concat.
    Wire,
    /// Single-level bitwise logic (`&`, `|`, `^`, `~`).
    Bitwise,
    /// Reduction (`&x`, `|x`, `^x`, `!x`).
    Reduce,
    /// Ripple-carry / fast-carry add or subtract (`+`, `-`, unary `-`).
    AddSub,
    /// Relational / equality comparison (`<`, `<=`, `>`, `>=`, `==`, `!=`).
    Compare,
    /// 2:1 multiplexer (`cond ? a : b`).
    Mux,
    /// Dynamic shift (`<<`, `>>`, `>>>` by non-constant amount).
    DynShift,
    /// Synchronous register clock-to-Q + setup overhead at stage boundaries.
    RegOverhead,
    /// BRAM synchronous read output delay (clock-to-Q of `seq_mem_d1` / external RAM).
    MemReadOut,
    /// BRAM address setup before clock edge.
    MemAddrSetup,
    /// Pipelined multiplier output stage delay (after final pipeline register).
    PipeMultOut,
    /// Combinational IEEE-754 / bfloat16 comparison.
    FpCmp,
    /// Combinational float <-> float / int / fixed-point conversion.
    FpCast,
    /// Pipelined floating-point unit output stage delay (after final stage register).
    PipeFpOut,
}

/// Family-specific timing parameters for Alchitry Cu (iCE40), Au (Artix-7), and
/// Generic targets.
#[derive(Clone, Copy, Debug)]
pub struct TimingModel {
    pub target: TargetFamily,
    /// Register clk-to-Q + setup time overhead per clock cycle (ns).
    pub reg_overhead_ns: f64,
    /// 1-level LUT + local routing delay (ns).
    pub lut_ns: f64,
    /// Carry-chain base setup + first bit delay (ns).
    pub carry_base_ns: f64,
    /// Carry-chain incremental delay per bit (ns/bit).
    pub carry_per_bit_ns: f64,
    /// BRAM clock-to-Q read output delay (ns).
    pub bram_clk_to_q_ns: f64,
    /// BRAM address setup time (ns).
    pub bram_addr_setup_ns: f64,
    /// Additional delay per 2:1 mux level for shared functional unit inputs (ns).
    pub share_mux_level_ns: f64,
    /// Combinational multiplier base delay for small widths (ns).
    pub mult_base_ns: f64,
    /// Combinational multiplier incremental delay per bit (ns/bit).
    pub mult_per_bit_ns: f64,
}

impl TimingModel {
    pub const fn for_target(target: TargetFamily) -> Self {
        match target {
            // Lattice iCE40 HX8K (Alchitry Cu / Cu V2):
            // 4-LUT + routing ~1.35 ns, SB_CARRY ~0.16 ns/bit, EBR clk-to-Q ~3.6 ns.
            TargetFamily::Ice40 => Self {
                target,
                reg_overhead_ns: 1.20,
                lut_ns: 1.35,
                carry_base_ns: 2.10,
                carry_per_bit_ns: 0.16,
                bram_clk_to_q_ns: 3.60,
                bram_addr_setup_ns: 1.40,
                share_mux_level_ns: 1.25,
                mult_base_ns: 4.50,
                mult_per_bit_ns: 0.45,
            },
            // Xilinx Artix-7 -1 (Alchitry Au / Au+ / Au V2 / Pt V2):
            // LUT6 + local net ~0.65 ns, CARRY4 ~0.045 ns/bit, RAMB36 clk-to-Q ~1.85 ns.
            TargetFamily::Artix7 => Self {
                target,
                reg_overhead_ns: 0.55,
                lut_ns: 0.65,
                carry_base_ns: 1.05,
                carry_per_bit_ns: 0.045,
                bram_clk_to_q_ns: 1.85,
                bram_addr_setup_ns: 0.70,
                share_mux_level_ns: 0.55,
                mult_base_ns: 2.20,
                mult_per_bit_ns: 0.12,
            },
            // Conservative middle-ground model when no board is selected.
            TargetFamily::Generic => Self {
                target,
                reg_overhead_ns: 0.85,
                lut_ns: 0.95,
                carry_base_ns: 1.50,
                carry_per_bit_ns: 0.09,
                bram_clk_to_q_ns: 2.60,
                bram_addr_setup_ns: 1.00,
                share_mux_level_ns: 0.85,
                mult_base_ns: 3.20,
                mult_per_bit_ns: 0.25,
            },
        }
    }

    /// Computes effective clock period in nanoseconds from module attribute
    /// `#[target_freq(...)]`, project `.acf` clock period, or default 100 MHz.
    pub fn effective_clock_ns(
        &self,
        module_target_freq_hz: Option<u64>,
        project_clock_period_ns: Option<f64>,
    ) -> f64 {
        if let Some(hz) = module_target_freq_hz
            && hz > 0
        {
            return 1_000_000_000.0 / (hz as f64);
        }
        if let Some(ns) = project_clock_period_ns
            && ns.is_finite()
            && ns > 0.0
        {
            return ns;
        }
        DEFAULT_CLOCK_PERIOD_NS
    }

    /// Computes effective timing safety margin fraction in `(0.0, 1.0)`.
    pub fn effective_margin(&self, module_margin_bps: Option<u32>) -> f64 {
        match module_margin_bps {
            Some(bps) if bps > 0 && bps < 10_000 => (bps as f64) / 10_000.0,
            _ => DEFAULT_CLOCK_MARGIN,
        }
    }

    /// Combinational delay budget per clock cycle (in ns) after applying the
    /// safety margin and subtracting register clk-to-Q + setup overhead.
    pub fn combinational_budget_ns(
        &self,
        module_target_freq_hz: Option<u64>,
        project_clock_period_ns: Option<f64>,
        module_margin_bps: Option<u32>,
    ) -> f64 {
        let period = self.effective_clock_ns(module_target_freq_hz, project_clock_period_ns);
        let margin = self.effective_margin(module_margin_bps);
        let usable = period * (1.0 - margin) - self.reg_overhead_ns;
        usable.max(self.lut_ns)
    }

    /// Estimates combinational propagation delay (ns) for `op` at `width` bits.
    pub fn op_delay_ns(&self, op: TimingOp, width: u32) -> f64 {
        let w = width.max(1) as f64;
        match op {
            TimingOp::Wire => 0.0,
            TimingOp::Bitwise => self.lut_ns,
            TimingOp::Reduce => {
                // Tree of 4-LUTs (iCE40) or 6-LUTs (Artix-7).
                let lut_in = match self.target {
                    TargetFamily::Ice40 => 4.0f64,
                    TargetFamily::Artix7 => 6.0f64,
                    TargetFamily::Generic => 4.0f64,
                };
                let levels = (w.ln() / lut_in.ln()).ceil().max(1.0);
                levels * self.lut_ns
            }
            TimingOp::AddSub => self.carry_base_ns + self.carry_per_bit_ns * w,
            TimingOp::Compare => {
                // Equality or relational compare uses carry chain + final LUT.
                self.carry_base_ns + self.carry_per_bit_ns * w * 0.85
            }
            TimingOp::Mux => self.lut_ns,
            TimingOp::DynShift => {
                // Logarithmic barrel shifter levels.
                let levels = (w.log2().ceil()).max(1.0);
                levels * self.lut_ns * 0.75
            }
            TimingOp::RegOverhead => self.reg_overhead_ns,
            TimingOp::MemReadOut => self.bram_clk_to_q_ns,
            TimingOp::MemAddrSetup => self.bram_addr_setup_ns,
            TimingOp::PipeMultOut | TimingOp::PipeFpOut => self.reg_overhead_ns + self.lut_ns * 0.5,
            TimingOp::FpCmp => self.carry_base_ns + self.carry_per_bit_ns * w + self.lut_ns,
            TimingOp::FpCast => {
                self.carry_base_ns + self.lut_ns * 3.0 + self.carry_per_bit_ns * w * 0.5
            }
        }
    }

    /// Estimates extra muxing delay introduced when a functional unit is shared
    /// across `fan_in` call sites (`fan_in <= 1` or `share == Some(false)` -> 0).
    pub fn shared_mux_overhead_ns(&self, fan_in: u32, share: Option<bool>) -> f64 {
        if share == Some(false) || fan_in <= 1 {
            return 0.0;
        }
        let levels = ((fan_in as f64).log2().ceil()).max(1.0);
        levels * self.share_mux_level_ns
    }

    /// Selects the pipeline register depth (`STAGES >= 1`) for an `II = 1`
    /// pipelined multiplier (`alchitry_pipe_mult` / `alchitry_pipe_smult`)
    /// given operand width and per-cycle combinational budget.
    pub fn mult_pipeline_stages(&self, width: u32, budget_ns: f64) -> u32 {
        match self.target {
            TargetFamily::Artix7 => {
                // Xilinx DSP48E1 optimal pipeline: AREG/BREG + MREG + PREG = 3 stages
                // (2 stages for small widths or relaxed clocks).
                if width <= 8 && budget_ns >= 6.0 { 2 } else { 3 }
            }
            TargetFamily::Ice40 => {
                let raw_delay = self.mult_base_ns + self.mult_per_bit_ns * (width.max(1) as f64);
                let needed = (raw_delay / budget_ns.max(1.0)).ceil() as u32;
                needed.clamp(2, 5)
            }
            TargetFamily::Generic => {
                let raw_delay = self.mult_base_ns + self.mult_per_bit_ns * (width.max(1) as f64);
                let needed = (raw_delay / budget_ns.max(1.0)).ceil() as u32;
                needed.clamp(2, 4)
            }
        }
    }

    /// Maps an [`HlsBinOp`] to its combinational [`TimingOp`] (returns `None`
    /// for multi-cycle pipelined/iterative ops `*`, `/`, `%`).
    pub fn bin_op_timing(op: HlsBinOp, rhs_is_const: bool) -> Option<TimingOp> {
        match op {
            HlsBinOp::Mul | HlsBinOp::Div | HlsBinOp::Mod => None,
            HlsBinOp::Add | HlsBinOp::Sub => Some(TimingOp::AddSub),
            HlsBinOp::Eq
            | HlsBinOp::Neq
            | HlsBinOp::Lt
            | HlsBinOp::Le
            | HlsBinOp::Gt
            | HlsBinOp::Ge => Some(TimingOp::Compare),
            HlsBinOp::BitAnd
            | HlsBinOp::BitOr
            | HlsBinOp::BitXor
            | HlsBinOp::LogAnd
            | HlsBinOp::LogOr => Some(TimingOp::Bitwise),
            HlsBinOp::Shl | HlsBinOp::Shr | HlsBinOp::Sar => {
                if rhs_is_const {
                    Some(TimingOp::Wire)
                } else {
                    Some(TimingOp::DynShift)
                }
            }
        }
    }

    /// Maps an [`HlsUnaryOp`] to its combinational [`TimingOp`].
    pub fn unary_op_timing(op: HlsUnaryOp) -> TimingOp {
        match op {
            HlsUnaryOp::BitNot => TimingOp::Bitwise,
            HlsUnaryOp::Not
            | HlsUnaryOp::ReduceAnd
            | HlsUnaryOp::ReduceOr
            | HlsUnaryOp::ReduceXor => TimingOp::Reduce,
            HlsUnaryOp::Neg => TimingOp::AddSub,
            HlsUnaryOp::Sqrt => TimingOp::PipeFpOut,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ice40_is_slower_than_artix7_across_ops() {
        let ice = TimingModel::for_target(TargetFamily::Ice40);
        let a7 = TimingModel::for_target(TargetFamily::Artix7);

        assert!(ice.op_delay_ns(TimingOp::AddSub, 32) > a7.op_delay_ns(TimingOp::AddSub, 32));
        assert!(ice.op_delay_ns(TimingOp::Compare, 32) > a7.op_delay_ns(TimingOp::Compare, 32));
        assert!(
            ice.op_delay_ns(TimingOp::MemReadOut, 16) > a7.op_delay_ns(TimingOp::MemReadOut, 16)
        );
        assert!(ice.op_delay_ns(TimingOp::DynShift, 32) > a7.op_delay_ns(TimingOp::DynShift, 32));
    }

    #[test]
    fn attributes_override_clock_period_margin_and_sharing() {
        let model = TimingModel::for_target(TargetFamily::Ice40);
        // #[target_freq(50MHz)] overrides a 10ns (100MHz) .acf constraint.
        let period = model.effective_clock_ns(Some(50_000_000), Some(10.0));
        assert!((period - 20.0).abs() < 1e-6);

        // #[clock_margin(0.25)] -> 2500 bps.
        let budget = model.combinational_budget_ns(Some(50_000_000), Some(10.0), Some(2500));
        // 20 * 0.75 - 1.20 = 13.80 ns
        assert!((budget - 13.8).abs() < 1e-6);

        // #[share(false)] eliminates shared mux overhead.
        assert_eq!(model.shared_mux_overhead_ns(4, Some(false)), 0.0);
        assert!(model.shared_mux_overhead_ns(4, None) > 0.0);
    }
}
