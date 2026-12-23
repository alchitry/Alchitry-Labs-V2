use crate::{ResourceUsage, UtilizationSummary};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClockTiming {
    pub name: String,
    pub period_ns: Option<f64>,
    pub wns_ns: Option<f64>,
    pub tns_ns: Option<f64>,
    pub constraints_met: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TimingSummary {
    pub constraints_met: bool,
    pub wns_ns: Option<f64>,
    pub tns_ns: Option<f64>,
    pub clocks: Vec<ClockTiming>,
}

pub fn parse_nextpnr_report(text: &str) -> (TimingSummary, UtilizationSummary) {
    let Ok(report) = serde_json::from_str::<serde_json::Value>(text) else {
        return (TimingSummary::default(), UtilizationSummary::default());
    };

    let mut clocks = Vec::new();
    let fmax = report.get("fmax").map(|fmax| {
        if let Some(fmax) = fmax.as_array() {
            fmax.iter()
                .filter_map(|clock| {
                    clock
                        .get("clk")
                        .and_then(serde_json::Value::as_str)
                        .map(|name| (name.to_owned(), clock))
                })
                .collect::<Vec<_>>()
        } else {
            fmax.as_object()
                .map(|fmax| {
                    fmax.iter()
                        .map(|(name, clock)| (name.clone(), clock))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        }
    });
    if let Some(fmax) = fmax {
        for (name, clock) in fmax {
            let (Some(constraint_mhz), Some(achieved_mhz)) = (
                clock.get("constraint").and_then(json_number),
                clock.get("achieved").and_then(json_number),
            ) else {
                continue;
            };
            if constraint_mhz <= 0.0 || achieved_mhz <= 0.0 {
                continue;
            }
            let period_ns = 1000.0 / constraint_mhz;
            let slack_ns = period_ns - 1000.0 / achieved_mhz;
            clocks.push(ClockTiming {
                name,
                period_ns: Some(period_ns),
                wns_ns: Some(slack_ns),
                tns_ns: Some(slack_ns.min(0.0)),
                constraints_met: slack_ns >= 0.0,
            });
        }
    }
    let worst_slack = clocks
        .iter()
        .filter_map(|clock| clock.wns_ns)
        .reduce(f64::min);
    let total_negative_slack = clocks.iter().filter_map(|clock| clock.tns_ns).sum::<f64>();
    let timing = TimingSummary {
        constraints_met: !clocks.is_empty() && clocks.iter().all(|clock| clock.constraints_met),
        wns_ns: worst_slack,
        tns_ns: (!clocks.is_empty()).then_some(total_negative_slack),
        clocks,
    };

    let mut utilization = UtilizationSummary::default();
    if let Some(resources) = report
        .get("utilization")
        .and_then(serde_json::Value::as_object)
    {
        for (name, candidates) in [
            ("LC", &["ICESTORM_LC"][..]),
            ("RAM", &["ICESTORM_RAM"][..]),
            ("IO", &["ICESTORM_IO", "SB_IO", "PAD"][..]),
            ("GB", &["ICESTORM_GB", "SB_GB"][..]),
            (
                "PLL",
                &["ICESTORM_PLL", "SB_PLL40_CORE", "SB_PLL40_PAD", "PLLE2_ADV"][..],
            ),
            ("LUT", &["SLICE_LUTX"][..]),
            ("FF", &["SLICE_FFX"][..]),
            ("CARRY4", &["CARRY4"][..]),
            ("BRAM36", &["RAMB36E1"][..]),
            ("BRAM18", &["RAMB18E1"][..]),
            ("DSP", &["DSP48E1"][..]),
            ("BUFG", &["BUFGCTRL"][..]),
            ("MMCM", &["MMCME2_ADV"][..]),
        ] {
            let Some(resource) = candidates.iter().find_map(|key| resources.get(*key)) else {
                continue;
            };
            let Some(used) = resource.get("used").and_then(json_number) else {
                continue;
            };
            utilization.resources.push(ResourceUsage {
                name: name.to_owned(),
                used,
                available: resource.get("available").and_then(json_number),
            });
        }
    }
    (timing, utilization)
}

fn json_number(value: &serde_json::Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
}

pub fn parse_vivado_timing(text: &str) -> TimingSummary {
    let (wns, tns, extra_failed) = parse_vivado_table(text).unwrap_or_else(|| {
        (
            number_after(text, "WNS(ns)"),
            number_after(text, "TNS(ns)"),
            false,
        )
    });
    let met_banner = text.contains("All user specified timing constraints are met.");
    let not_met_banner = text.contains("Timing constraints are not met.");
    TimingSummary {
        constraints_met: !not_met_banner
            && !extra_failed
            && ((wns.is_some_and(|value| value >= 0.0) && tns.is_some_and(|value| value >= 0.0))
                || (met_banner && wns.is_none())),
        wns_ns: wns,
        tns_ns: tns,
        clocks: Vec::new(),
    }
}

pub fn parse_icecube_timing(text: &str) -> TimingSummary {
    let wns = number_after(text, "Worst slack in design")
        .or_else(|| number_after(text, "Worst Slack"))
        .or_else(|| number_after(text, "Slack"));
    let tns = number_after(text, "Total Negative Slack");
    TimingSummary {
        constraints_met: wns.is_some_and(|value| value >= 0.0)
            && tns.is_none_or(|value| value >= 0.0),
        wns_ns: wns,
        tns_ns: tns,
        clocks: Vec::new(),
    }
}

fn parse_vivado_table(text: &str) -> Option<(Option<f64>, Option<f64>, bool)> {
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line.contains("WNS(ns)") && line.contains("TNS(ns)") {
            let separator = lines.next()?;
            if !separator.contains("---") {
                continue;
            }
            let values = lines.next()?;
            let cols: Vec<&str> = values.split_whitespace().collect();
            let parse_col = |idx: usize| cols.get(idx).and_then(|token| token.parse::<f64>().ok());
            let wns = parse_col(0);
            let tns = parse_col(1);
            let mut extra_failed = false;
            if line.contains("WHS(ns)") {
                extra_failed |= parse_col(4).is_some_and(|value| value < 0.0);
                extra_failed |= parse_col(5).is_some_and(|value| value < 0.0);
            }
            if line.contains("WPWS(ns)") {
                extra_failed |= parse_col(8).is_some_and(|value| value < 0.0);
                extra_failed |= parse_col(9).is_some_and(|value| value < 0.0);
            }
            return Some((wns, tns, extra_failed));
        }
    }
    None
}

fn number_after(text: &str, label: &str) -> Option<f64> {
    let position = text.find(label)? + label.len();
    let line = text[position..].lines().next().unwrap_or_default();
    let rest = line.trim_start_matches(|ch: char| ch.is_whitespace() || matches!(ch, ':' | '='));
    let first = rest.split_whitespace().next()?;
    let trimmed = first.trim_end_matches([',', ';']);
    if trimmed.eq_ignore_ascii_case("na") || trimmed.eq_ignore_ascii_case("n/a") {
        return None;
    }
    trimmed.parse::<f64>().ok()
}

#[cfg(test)]
mod tests {
    use super::{parse_icecube_timing, parse_nextpnr_report, parse_vivado_timing};

    #[test]
    fn parse_nextpnr_report_parses_object_and_array_fmax_clocks() {
        let report = r#"{
            "fmax": {
                "clk_main": {"constraint": 100.0, "achieved": 125.0},
                "clk_slow": {"constraint": 50.0, "achieved": 40.0}
            }
        }"#;
        let (timing, _) = parse_nextpnr_report(report);
        assert!(!timing.constraints_met);
        assert!((timing.wns_ns.unwrap() + 5.0).abs() < 0.0001);
        assert!((timing.tns_ns.unwrap() + 5.0).abs() < 0.0001);
        assert_eq!(timing.clocks.len(), 2);
        assert_eq!(timing.clocks[0].name, "clk_main");
        assert_eq!(timing.clocks[0].period_ns, Some(10.0));
        assert_eq!(timing.clocks[0].wns_ns, Some(2.0));
        assert!(timing.clocks[0].constraints_met);
        assert!(!timing.clocks[1].constraints_met);

        let array_report = r#"{"fmax":[{"clk":"array_clock","constraint":50,"achieved":50}]}"#;
        let (array_timing, _) = parse_nextpnr_report(array_report);
        assert_eq!(array_timing.clocks[0].name, "array_clock");
        assert!(array_timing.constraints_met);
    }

    #[test]
    fn parse_nextpnr_report_parses_ice40_utilization_with_candidate_precedence() {
        let report = r#"{
            "utilization": {
                "ICESTORM_LC": {"used": 1200, "available": 7680},
                "ICESTORM_RAM": {"used": 4, "available": 32},
                "ICESTORM_IO": {"used": 24, "available": 256},
                "SB_IO": {"used": 25, "available": 256},
                "ICESTORM_GB": {"used": 3, "available": 8},
                "SB_GB": {"used": 4, "available": 8},
                "ICESTORM_PLL": {"used": 0, "available": 2},
                "SB_PLL40_CORE": {"used": 1, "available": 2}
            }
        }"#;
        let (_, utilization) = parse_nextpnr_report(report);
        assert_eq!(
            utilization
                .resources
                .iter()
                .map(|resource| resource.name.as_str())
                .collect::<Vec<_>>(),
            ["LC", "RAM", "IO", "GB", "PLL"]
        );
        assert_eq!(utilization.resources[0].used, 1200.0);
        assert_eq!(utilization.resources[0].available, Some(7680.0));
        assert_eq!(utilization.resources[2].used, 24.0);
        assert_eq!(utilization.resources[3].used, 3.0);
        assert_eq!(utilization.resources[4].used, 0.0);
    }

    #[test]
    fn parse_nextpnr_report_handles_invalid_json_string_numbers_nonpositive_freqs_and_empty_fmax() {
        let (bad_timing, bad_util) = parse_nextpnr_report("{invalid json");
        assert!(!bad_timing.constraints_met);
        assert!(bad_timing.clocks.is_empty());
        assert!(bad_util.resources.is_empty());

        let (empty_timing, _) = parse_nextpnr_report(r#"{"fmax":{}}"#);
        assert!(!empty_timing.constraints_met);
        assert_eq!(empty_timing.wns_ns, None);
        assert_eq!(empty_timing.tns_ns, None);

        let report = r#"{
            "fmax": {
                "str_clk": {"constraint": "100", "achieved": "125"},
                "zero_clk": {"constraint": 0, "achieved": 100},
                "neg_clk": {"constraint": 100, "achieved": -50}
            },
            "utilization": {
                "ICESTORM_LC": {"used": "42", "available": "1000"}
            }
        }"#;
        let (timing, util) = parse_nextpnr_report(report);
        assert!(timing.constraints_met);
        assert_eq!(timing.clocks.len(), 1);
        assert_eq!(timing.clocks[0].name, "str_clk");
        assert_eq!(timing.wns_ns, Some(2.0));
        assert_eq!(util.resources[0].used, 42.0);
        assert_eq!(util.resources[0].available, Some(1000.0));
    }

    #[test]
    fn parses_xilinx_nextpnr_utilization_resources() {
        let report = r#"{
            "fmax": {"clk": {"constraint": 100, "achieved": 125}},
            "utilization": {
                "SLICE_LUTX": {"used": 100, "available": 5200},
                "SLICE_FFX": {"used": 50, "available": 10400},
                "CARRY4": {"used": 12, "available": 1300},
                "RAMB36E1": {"used": 1, "available": 20},
                "RAMB18E1": {"used": 2, "available": 40},
                "DSP48E1": {"used": 3, "available": 90},
                "PAD": {"used": 8, "available": 210},
                "BUFGCTRL": {"used": 1, "available": 32},
                "MMCME2_ADV": {"used": 1, "available": 5},
                "PLLE2_ADV": {"used": 0, "available": 5}
            }
        }"#;
        let (timing, utilization) = parse_nextpnr_report(report);
        assert!(timing.constraints_met);
        assert_eq!(timing.wns_ns, Some(2.0));
        assert_eq!(
            utilization
                .resources
                .iter()
                .map(|resource| resource.name.as_str())
                .collect::<Vec<_>>(),
            [
                "IO", "PLL", "LUT", "FF", "CARRY4", "BRAM36", "BRAM18", "DSP", "BUFG", "MMCM"
            ]
        );
        assert_eq!(utilization.resources[2].used, 100.0);
        assert_eq!(utilization.resources[2].available, Some(5200.0));
    }

    #[test]
    fn parse_vivado_timing_handles_inline_and_tabular_reports() {
        let inline = parse_vivado_timing("WNS(ns): 0.125 TNS(ns): 0.000");
        assert!(inline.constraints_met);
        assert_eq!(inline.wns_ns, Some(0.125));
        assert_eq!(inline.tns_ns, Some(0.0));

        let tabular = parse_vivado_timing(
            "    WNS(ns)      TNS(ns)  TNS Failing Endpoints\n    -------      -------  ---------------------\n      7.389        0.000                      0\n\nAll user specified timing constraints are met.\n",
        );
        assert!(tabular.constraints_met);
        assert_eq!(tabular.wns_ns, Some(7.389));
        assert_eq!(tabular.tns_ns, Some(0.0));
    }

    #[test]
    fn parse_vivado_timing_handles_failing_slack_banner_only_and_empty_reports() {
        let failing = parse_vivado_timing("WNS(ns): -0.5 TNS(ns): -3.2");
        assert!(!failing.constraints_met);
        assert_eq!(failing.wns_ns, Some(-0.5));
        assert_eq!(failing.tns_ns, Some(-3.2));

        let banner_only = parse_vivado_timing("All user specified timing constraints are met.\n");
        assert!(banner_only.constraints_met);
        assert_eq!(banner_only.wns_ns, None);

        // Negative WNS overrides the met banner.
        let negative_with_banner = parse_vivado_timing(
            "WNS(ns): -0.2 TNS(ns): -0.2\nAll user specified timing constraints are met.\n",
        );
        assert!(!negative_with_banner.constraints_met);

        let empty = parse_vivado_timing("");
        assert!(!empty.constraints_met);
        assert_eq!(empty.wns_ns, None);
        assert_eq!(empty.tns_ns, None);
    }

    #[test]
    fn parse_icecube_timing_handles_generic_and_srr_reports() {
        let icecube = parse_icecube_timing("Worst Slack : -0.75\nTotal Negative Slack : -2.0");
        assert!(!icecube.constraints_met);
        assert_eq!(icecube.wns_ns, Some(-0.75));
        assert_eq!(icecube.tns_ns, Some(-2.0));

        let srr = parse_icecube_timing(
            "Worst slack in design: 2.830\n\nStarting Clock     Frequency     Slack\n--------------------------------------\nclk_clk            100.0 MHz     2.830\n",
        );
        assert!(srr.constraints_met);
        assert_eq!(srr.wns_ns, Some(2.830));
    }

    #[test]
    fn parse_icecube_timing_handles_negative_tns_slack_label_and_empty() {
        let neg_tns = parse_icecube_timing("Worst Slack : 0.5\nTotal Negative Slack : -0.1");
        assert!(!neg_tns.constraints_met);
        assert_eq!(neg_tns.wns_ns, Some(0.5));
        assert_eq!(neg_tns.tns_ns, Some(-0.1));

        let slack_only = parse_icecube_timing("Slack: 1.250 ns");
        assert!(slack_only.constraints_met);
        assert_eq!(slack_only.wns_ns, Some(1.25));

        let empty = parse_icecube_timing("");
        assert!(!empty.constraints_met);
        assert_eq!(empty.wns_ns, None);
        assert_eq!(empty.tns_ns, None);
    }
}
