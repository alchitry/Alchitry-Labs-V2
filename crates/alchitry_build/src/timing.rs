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
    let (wns, tns) = parse_vivado_table(text)
        .unwrap_or_else(|| (number_after(text, "WNS(ns)"), number_after(text, "TNS(ns)")));
    let met_banner = text.contains("All user specified timing constraints are met.");
    TimingSummary {
        constraints_met: (wns.is_some_and(|value| value >= 0.0)
            && tns.is_some_and(|value| value >= 0.0))
            || (met_banner && wns.is_none()),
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

fn parse_vivado_table(text: &str) -> Option<(Option<f64>, Option<f64>)> {
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line.contains("WNS(ns)") && line.contains("TNS(ns)") {
            let separator = lines.next()?;
            if !separator.contains("---") {
                continue;
            }
            let values = lines.next()?;
            let mut cols = values.split_whitespace();
            let wns = cols.next().and_then(|token| token.parse::<f64>().ok());
            let tns = cols.next().and_then(|token| token.parse::<f64>().ok());
            return Some((wns, tns));
        }
    }
    None
}

fn number_after(text: &str, label: &str) -> Option<f64> {
    let position = text.find(label)? + label.len();
    for token in text[position..]
        .split(|character: char| {
            !(character.is_ascii_digit() || matches!(character, '.' | '-' | '+'))
        })
        .filter(|token| !token.is_empty())
    {
        if token
            .chars()
            .all(|character| matches!(character, '.' | '-' | '+'))
        {
            continue;
        }
        return token.parse().ok();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{parse_icecube_timing, parse_nextpnr_report, parse_vivado_timing};

    #[test]
    fn parses_nextpnr_clock_slack_and_ice40_utilization() {
        let report = r#"{
            "fmax": {
                "clk_main": {"constraint": 100.0, "achieved": 125.0},
                "clk_slow": {"constraint": 50.0, "achieved": 40.0}
            },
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
        let (timing, utilization) = parse_nextpnr_report(report);

        assert!(!timing.constraints_met);
        assert!((timing.wns_ns.unwrap() + 5.0).abs() < 0.0001);
        assert!((timing.tns_ns.unwrap() + 5.0).abs() < 0.0001);
        assert_eq!(timing.clocks.len(), 2);
        assert_eq!(timing.clocks[0].name, "clk_main");
        assert_eq!(timing.clocks[0].period_ns, Some(10.0));
        assert_eq!(timing.clocks[0].wns_ns, Some(2.0));
        assert!(timing.clocks[0].constraints_met);
        assert!(!timing.clocks[1].constraints_met);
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
        assert_eq!(utilization.resources.len(), 5);

        let array_report = r#"{"fmax":[{"clk":"array_clock","constraint":50,"achieved":50}]}"#;
        let (array_timing, _) = parse_nextpnr_report(array_report);
        assert_eq!(array_timing.clocks[0].name, "array_clock");
        assert!(array_timing.constraints_met);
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
    fn parses_vendor_slack_and_constraint_status() {
        let vivado = parse_vivado_timing("WNS(ns): 0.125 TNS(ns): 0.000");
        assert!(vivado.constraints_met);
        assert_eq!(vivado.wns_ns, Some(0.125));
        assert_eq!(vivado.tns_ns, Some(0.0));

        let icecube = parse_icecube_timing("Worst Slack : -0.75\nTotal Negative Slack : -2.0");
        assert!(!icecube.constraints_met);
        assert_eq!(icecube.wns_ns, Some(-0.75));
        assert_eq!(icecube.tns_ns, Some(-2.0));

        let real_vivado = parse_vivado_timing(
            "    WNS(ns)      TNS(ns)  TNS Failing Endpoints\n    -------      -------  ---------------------\n      7.389        0.000                      0\n\nAll user specified timing constraints are met.\n",
        );
        assert!(real_vivado.constraints_met);
        assert_eq!(real_vivado.wns_ns, Some(7.389));
        assert_eq!(real_vivado.tns_ns, Some(0.0));

        let real_icecube = parse_icecube_timing(
            "Worst slack in design: 2.830\n\nStarting Clock     Frequency     Slack\n--------------------------------------\nclk_clk            100.0 MHz     2.830\n",
        );
        assert!(real_icecube.constraints_met);
        assert_eq!(real_icecube.wns_ns, Some(2.830));
    }
}
