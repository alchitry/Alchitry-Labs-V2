use crate::timing_model::{
    TimingCheckType, TimingDiagnosis, TimingDiagnosisKind, TimingPath, TimingSummary,
    TimingToolchain,
};

pub fn diagnose_timing_summary(summary: &mut TimingSummary) {
    let toolchain = summary.toolchain;
    let has_unconstrained = summary.check_warnings.iter().any(|w| {
        w.count > 0
            && (w.kind.eq_ignore_ascii_case("no_clock")
                || w.kind
                    .eq_ignore_ascii_case("unconstrained_internal_endpoints"))
    });
    for path in &mut summary.paths {
        path.diagnoses = diagnose_path(path, toolchain, has_unconstrained);
    }
}

pub fn diagnose_path(
    path: &TimingPath,
    toolchain: TimingToolchain,
    has_unconstrained_design: bool,
) -> Vec<TimingDiagnosis> {
    let mut diagnoses = Vec::new();
    let is_ice40 = matches!(
        toolchain,
        TimingToolchain::NextpnrIce40 | TimingToolchain::IceCube2
    );

    // 1. Check type-specific root causes
    match path.check_type {
        TimingCheckType::Hold | TimingCheckType::Removal if path.is_failing() => {
            diagnoses.push(TimingDiagnosis {
                kind: TimingDiagnosisKind::HoldViolation,
                badge: "Hold violation".to_owned(),
                message: format!(
                    "Hold check failed (slack {:.3} ns). Data arrived too quickly at the destination register.",
                    path.slack_ns.unwrap_or(0.0)
                ),
                suggestion: "Check for fabric-generated or gated clocks (driving a dff .clk from logic or another dff.q instead of an MMCM/PLL/BUFG) or excessive clock skew."
                    .to_owned(),
            });
        }
        TimingCheckType::PulseWidth if path.is_failing() => {
            diagnoses.push(TimingDiagnosis {
                kind: TimingDiagnosisKind::PulseWidthViolation,
                badge: "Pulse width limit".to_owned(),
                message: format!(
                    "Minimum pulse width or maximum primitive clock frequency exceeded (slack {:.3} ns).",
                    path.slack_ns.unwrap_or(0.0)
                ),
                suggestion: "Lower the clock frequency for this domain or check primitive (BRAM/DSP/MMCM) Fmax limits."
                    .to_owned(),
            });
        }
        _ => {}
    }

    // 2. Cross-clock domain (CDC) path
    if let (Some(launch), Some(capture)) = (&path.launch_clock, &path.capture_clock)
        && launch != capture
        && path.is_failing()
    {
        diagnoses.push(TimingDiagnosis {
            kind: TimingDiagnosisKind::CrossClockDomain,
            badge: "Cross-clock (CDC)".to_owned(),
            message: format!(
                "Path crosses clock domains from `{launch}` to `{capture}`{}.",
                path.requirement_ns
                    .map(|r| format!(" with a tight {r:.3} ns requirement"))
                    .unwrap_or_default()
            ),
            suggestion: "Use a synchronizer or asynchronous FIFO for cross-clock signals, and constrain asynchronous clock groups or false paths appropriately."
                .to_owned(),
        });
    }

    // 3. Logic-bound vs Routing-bound breakdown
    let logic_pct = path.logic_percent();
    let route_pct = path.route_percent();
    let deep_levels_threshold = if is_ice40 { 5 } else { 8 };

    if let Some(lp) = logic_pct
        && lp >= 60.0
        && path
            .logic_levels
            .is_some_and(|levels| levels >= deep_levels_threshold)
    {
        let levels = path.logic_levels.unwrap_or(0);
        diagnoses.push(TimingDiagnosis {
            kind: TimingDiagnosisKind::LogicBound,
            badge: "Logic-bound".to_owned(),
            message: format!(
                "{levels} logic levels account for {lp:.0}% of data path delay ({:.2} ns logic).",
                path.logic_delay_ns.unwrap_or(0.0)
            ),
            suggestion: format!(
                "Insert a pipeline `dff` stage between `{}` and `{}`, or simplify wide mux/conditional chains.",
                path.display_source(),
                path.display_destination()
            ),
        });
    } else if let Some(rp) = route_pct
        && rp >= 65.0
        && path.data_path_delay_ns.is_some_and(|d| d >= 2.0)
    {
        diagnoses.push(TimingDiagnosis {
            kind: TimingDiagnosisKind::RoutingBound,
            badge: "Routing-bound".to_owned(),
            message: format!(
                "{rp:.0}% of data path delay is routing ({:.2} ns route vs {:.2} ns logic).",
                path.route_delay_ns.unwrap_or(0.0),
                path.logic_delay_ns.unwrap_or(0.0)
            ),
            suggestion: "Reduce high-fanout nets, add a pipeline register between distant blocks (e.g., BRAM/MIG/IO to logic), or try High Effort strategy / a different nextpnr seed."
                .to_owned(),
        });
    }

    // 4. Wide arithmetic / long carry chain
    let carry_count = path
        .hops
        .iter()
        .filter(|hop| {
            hop.cell_type.as_deref().is_some_and(|ct| {
                let u = ct.to_ascii_uppercase();
                u.contains("CARRY") || u.contains("SB_CARRY")
            })
        })
        .count();
    if carry_count >= 5 {
        diagnoses.push(TimingDiagnosis {
            kind: TimingDiagnosisKind::WideArithmetic,
            badge: "Wide arithmetic / carry".to_owned(),
            message: format!(
                "Path traverses {carry_count} chained carry primitives (wide adder, comparator, or LUT-inferred multiply/divide)."
            ),
            suggestion: "Pipeline wide arithmetic across clock cycles, avoid combinational `/` or `%`, or register DSP inputs/outputs."
                .to_owned(),
        });
    }

    // 5. High-fanout net
    let fanout_threshold = if is_ice40 { 24 } else { 64 };
    if let Some((max_fo, net_name)) = path
        .hops
        .iter()
        .filter(|hop| hop.kind != crate::timing_model::TimingHopKind::Clock)
        .filter_map(|hop| hop.fanout.map(|fo| (fo, hop.resource.as_str())))
        .max_by_key(|(fo, _)| *fo)
        .filter(|(fo, _)| *fo >= fanout_threshold)
    {
        diagnoses.push(TimingDiagnosis {
            kind: TimingDiagnosisKind::HighFanout,
            badge: format!("High fanout ({max_fo})"),
            message: format!("Net `{net_name}` drives {max_fo} loads along this critical path."),
            suggestion: "Remove unnecessary synchronous resets on datapath `dff`s, duplicate control registers, or enable High Effort optimization."
                .to_owned(),
        });
    }

    // 6. Unregistered BRAM output feeding combinational logic
    let has_bram = path.hops.iter().any(|hop| {
        hop.cell_type.as_deref().is_some_and(|ct| {
            let u = ct.to_ascii_uppercase();
            u.starts_with("RAMB") || u.contains("SB_RAM40")
        })
    });
    if has_bram && path.logic_levels.is_some_and(|levels| levels >= 3) {
        diagnoses.push(TimingDiagnosis {
            kind: TimingDiagnosisKind::UnregisteredBram,
            badge: "Unregistered BRAM output".to_owned(),
            message: "Block RAM output feeds directly into multi-level combinational logic."
                .to_owned(),
            suggestion: "Register the RAM read output in a dedicated `dff` (or enable the BRAM output register) before processing the read data."
                .to_owned(),
        });
    }

    // 7. Unconstrained design warning
    if has_unconstrained_design && diagnoses.is_empty() {
        diagnoses.push(TimingDiagnosis {
            kind: TimingDiagnosisKind::UnconstrainedPaths,
            badge: "Unconstrained paths".to_owned(),
            message: "Design has unconstrained clocks or endpoints; timing results may be incomplete."
                .to_owned(),
            suggestion: "Verify `FREQUENCY(...)` constraints in your `.acf` file or clock constraints in `.xdc`/`.sdc`."
                .to_owned(),
        });
    }

    diagnoses
}

#[cfg(test)]
mod tests {
    use super::diagnose_path;
    use crate::timing_model::{
        TimingCheckType, TimingDiagnosisKind, TimingHop, TimingHopKind, TimingPath, TimingToolchain,
    };

    #[test]
    fn diagnoses_logic_bound_carry_chain_and_high_fanout() {
        let mut hops = (0..6)
            .map(|i| TimingHop {
                kind: TimingHopKind::Logic,
                cell_type: Some("CARRY4".to_owned()),
                resource: format!("alu/add_carry_{i}"),
                incr_delay_ns: Some(0.5),
                ..TimingHop::default()
            })
            .collect::<Vec<_>>();
        hops.push(TimingHop {
            kind: TimingHopKind::Route,
            resource: "rst_net".to_owned(),
            fanout: Some(128),
            incr_delay_ns: Some(1.4),
            ..TimingHop::default()
        });
        let path = TimingPath {
            check_type: TimingCheckType::Setup,
            slack_ns: Some(-1.5),
            data_path_delay_ns: Some(10.0),
            logic_delay_ns: Some(7.0),
            route_delay_ns: Some(3.0),
            logic_levels: Some(10),
            max_fanout: Some(128),
            source: "a_q".to_owned(),
            destination: "b_d".to_owned(),
            hops,
            ..TimingPath::default()
        };

        let diagnoses = diagnose_path(&path, TimingToolchain::Vivado, false);
        let kinds: Vec<_> = diagnoses.iter().map(|d| d.kind).collect();
        assert!(kinds.contains(&TimingDiagnosisKind::LogicBound));
        assert!(kinds.contains(&TimingDiagnosisKind::WideArithmetic));
        assert!(kinds.contains(&TimingDiagnosisKind::HighFanout));
    }

    #[test]
    fn diagnoses_hold_and_cdc_violations() {
        let path = TimingPath {
            check_type: TimingCheckType::Hold,
            slack_ns: Some(-0.2),
            launch_clock: Some("clk_100".to_owned()),
            capture_clock: Some("clk_mig".to_owned()),
            ..TimingPath::default()
        };
        let diagnoses = diagnose_path(&path, TimingToolchain::Vivado, false);
        let kinds: Vec<_> = diagnoses.iter().map(|d| d.kind).collect();
        assert!(kinds.contains(&TimingDiagnosisKind::HoldViolation));
        assert!(kinds.contains(&TimingDiagnosisKind::CrossClockDomain));
    }
}
