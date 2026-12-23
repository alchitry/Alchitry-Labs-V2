use crate::{ResourceUsage, UtilizationSummary};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TimingPathSummary {
    pub slack_ns: Option<f64>,
    pub source: Option<String>,
    pub destination: Option<String>,
    pub data_path_delay_ns: Option<f64>,
    pub logic_levels: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClockTiming {
    pub name: String,
    pub period_ns: Option<f64>,
    pub wns_ns: Option<f64>,
    pub tns_ns: Option<f64>,
    pub achieved_mhz: Option<f64>,
    pub constraints_met: bool,
}

impl ClockTiming {
    pub fn estimated_fmax_mhz(&self) -> Option<f64> {
        if let Some(achieved) = self.achieved_mhz.filter(|f| f.is_finite() && *f > 0.0) {
            return Some(achieved);
        }
        estimate_fmax_mhz(self.period_ns?, self.wns_ns?)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TimingSummary {
    pub constraints_met: bool,
    pub wns_ns: Option<f64>,
    pub tns_ns: Option<f64>,
    pub period_ns: Option<f64>,
    pub fmax_mhz: Option<f64>,
    pub failing_endpoints: Option<u32>,
    pub worst_path: Option<TimingPathSummary>,
    pub clocks: Vec<ClockTiming>,
}

impl TimingSummary {
    pub fn estimated_fmax_mhz(&self) -> Option<f64> {
        if let Some(fmax) = self.fmax_mhz.filter(|f| f.is_finite() && *f > 0.0) {
            return Some(fmax);
        }
        if let Some(clock) = self
            .clocks
            .iter()
            .filter(|clock| clock.estimated_fmax_mhz().is_some())
            .min_by(|a, b| match (a.wns_ns, b.wns_ns) {
                (Some(aw), Some(bw)) => aw.total_cmp(&bw),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => a
                    .estimated_fmax_mhz()
                    .unwrap_or(f64::INFINITY)
                    .total_cmp(&b.estimated_fmax_mhz().unwrap_or(f64::INFINITY)),
            })
            && let Some(fmax) = clock.estimated_fmax_mhz()
        {
            return Some(fmax);
        }
        estimate_fmax_mhz(self.period_ns?, self.wns_ns?)
    }
}

fn estimate_fmax_mhz(period_ns: f64, wns_ns: f64) -> Option<f64> {
    if !period_ns.is_finite() || !wns_ns.is_finite() || period_ns <= 0.0 {
        return None;
    }
    let achieved_period_ns = period_ns - wns_ns;
    (achieved_period_ns > 0.0).then_some(1000.0 / achieved_period_ns)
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
                achieved_mhz: Some(achieved_mhz),
                constraints_met: slack_ns >= 0.0,
            });
        }
    }
    let worst_clock = clocks.iter().min_by(|a, b| {
        a.wns_ns
            .unwrap_or(f64::INFINITY)
            .total_cmp(&b.wns_ns.unwrap_or(f64::INFINITY))
    });
    let worst_slack = worst_clock.and_then(|clock| clock.wns_ns);
    let period_ns = worst_clock.and_then(|clock| clock.period_ns);
    let fmax_mhz = worst_clock.and_then(ClockTiming::estimated_fmax_mhz);
    let total_negative_slack = clocks.iter().filter_map(|clock| clock.tns_ns).sum::<f64>();
    let failing_clocks = clocks.iter().filter(|clock| !clock.constraints_met).count();
    let worst_path = parse_nextpnr_critical_path(&report, worst_slack);
    let timing = TimingSummary {
        constraints_met: !clocks.is_empty() && clocks.iter().all(|clock| clock.constraints_met),
        wns_ns: worst_slack,
        tns_ns: (!clocks.is_empty()).then_some(total_negative_slack),
        period_ns,
        fmax_mhz,
        failing_endpoints: (!clocks.is_empty()).then_some(failing_clocks as u32),
        worst_path,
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

fn parse_nextpnr_critical_path(
    report: &serde_json::Value,
    worst_slack: Option<f64>,
) -> Option<TimingPathSummary> {
    let paths = report.get("critical_paths")?.as_array()?;
    let first = paths.first()?;
    let source = first
        .get("from")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let destination = first
        .get("to")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let mut delay_sum = 0.0_f64;
    let mut has_delay = false;
    let mut logic_levels = 0_u32;
    if let Some(hops) = first.get("path").and_then(serde_json::Value::as_array) {
        for hop in hops {
            if let Some(delay) = hop.get("delay").and_then(json_number) {
                delay_sum += delay;
                has_delay = true;
            }
            if hop
                .get("type")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|kind| kind.eq_ignore_ascii_case("logic"))
            {
                logic_levels = logic_levels.saturating_add(1);
            }
        }
    }
    if source.is_none() && destination.is_none() && !has_delay {
        return None;
    }
    Some(TimingPathSummary {
        slack_ns: worst_slack,
        source,
        destination,
        data_path_delay_ns: has_delay.then_some(delay_sum),
        logic_levels: (logic_levels > 0).then_some(logic_levels),
    })
}

fn json_number(value: &serde_json::Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
}

pub fn parse_vivado_timing(text: &str) -> TimingSummary {
    let VivadoTableSummary {
        wns,
        tns,
        failing_endpoints,
        extra_failed,
    } = parse_vivado_table(text).unwrap_or_else(|| VivadoTableSummary {
        wns: number_after(text, "WNS(ns)"),
        tns: number_after(text, "TNS(ns)"),
        failing_endpoints: None,
        extra_failed: false,
    });
    let met_banner = text.contains("All user specified timing constraints are met.");
    let not_met_banner = text.contains("Timing constraints are not met.");
    let mut clocks = parse_vivado_clocks(text);
    let intra_clocks = parse_vivado_intra_clock_table(text);
    for (name, cwns, ctns) in intra_clocks {
        if let Some(clock) = clocks.iter_mut().find(|clock| clock.name == name) {
            clock.wns_ns = cwns;
            clock.tns_ns = ctns;
            clock.constraints_met = cwns.is_some_and(|v| v >= 0.0) && ctns.is_none_or(|v| v >= 0.0);
            clock.achieved_mhz = clock
                .period_ns
                .zip(cwns)
                .and_then(|(p, s)| estimate_fmax_mhz(p, s));
        } else {
            clocks.push(ClockTiming {
                name,
                period_ns: None,
                wns_ns: cwns,
                tns_ns: ctns,
                achieved_mhz: None,
                constraints_met: cwns.is_some_and(|v| v >= 0.0) && ctns.is_none_or(|v| v >= 0.0),
            });
        }
    }
    // If there is a single clock from Clock Summary and no intra-clock WNS populated it yet,
    // bind the design WNS/TNS to it so Fmax can be estimated cleanly.
    if clocks.len() == 1 && clocks[0].wns_ns.is_none() {
        clocks[0].wns_ns = wns;
        clocks[0].tns_ns = tns;
        clocks[0].constraints_met = wns.is_some_and(|v| v >= 0.0) && tns.is_none_or(|v| v >= 0.0);
        clocks[0].achieved_mhz = clocks[0]
            .period_ns
            .zip(wns)
            .and_then(|(p, s)| estimate_fmax_mhz(p, s));
    }
    let period_ns = clocks
        .iter()
        .filter_map(|clock| {
            clock
                .period_ns
                .map(|p| (clock.wns_ns.unwrap_or(f64::INFINITY), p))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, p)| p);
    let worst_path = parse_vivado_worst_path(text);
    let mut summary = TimingSummary {
        constraints_met: !not_met_banner
            && !extra_failed
            && ((wns.is_some_and(|value| value >= 0.0) && tns.is_some_and(|value| value >= 0.0))
                || (met_banner && wns.is_none())),
        wns_ns: wns,
        tns_ns: tns,
        period_ns,
        fmax_mhz: None,
        failing_endpoints,
        worst_path,
        clocks,
    };
    summary.fmax_mhz = summary.estimated_fmax_mhz();
    summary
}

pub fn parse_icecube_timing(text: &str) -> TimingSummary {
    let wns = number_after(text, "Worst slack in design")
        .or_else(|| number_after(text, "Worst Slack"))
        .or_else(|| number_after(text, "Slack"));
    let tns = number_after(text, "Total Negative Slack");
    let clocks = parse_icecube_clocks(text);
    let period_ns = clocks
        .iter()
        .filter_map(|clock| {
            clock
                .period_ns
                .map(|p| (clock.wns_ns.unwrap_or(f64::INFINITY), p))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, p)| p)
        .or_else(|| {
            number_after(text, "Requested Frequency")
                .filter(|freq| *freq > 0.0)
                .map(|freq| 1000.0 / freq)
        });
    let fmax_mhz = number_after(text, "Estimated Frequency").filter(|freq| *freq > 0.0);
    let worst_path = parse_icecube_worst_path(text, wns);
    let mut summary = TimingSummary {
        constraints_met: wns.is_some_and(|value| value >= 0.0)
            && tns.is_none_or(|value| value >= 0.0),
        wns_ns: wns,
        tns_ns: tns,
        period_ns,
        fmax_mhz,
        failing_endpoints: None,
        worst_path,
        clocks,
    };
    summary.fmax_mhz = summary.estimated_fmax_mhz();
    summary
}

struct VivadoTableSummary {
    wns: Option<f64>,
    tns: Option<f64>,
    failing_endpoints: Option<u32>,
    extra_failed: bool,
}

fn parse_vivado_table(text: &str) -> Option<VivadoTableSummary> {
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
            let failing_endpoints = cols.get(2).and_then(|token| token.parse::<u32>().ok());
            let mut extra_failed = false;
            if line.contains("WHS(ns)") {
                extra_failed |= parse_col(4).is_some_and(|value| value < 0.0);
                extra_failed |= parse_col(5).is_some_and(|value| value < 0.0);
            }
            if line.contains("WPWS(ns)") {
                extra_failed |= parse_col(8).is_some_and(|value| value < 0.0);
                extra_failed |= parse_col(9).is_some_and(|value| value < 0.0);
            }
            return Some(VivadoTableSummary {
                wns,
                tns,
                failing_endpoints,
                extra_failed,
            });
        }
    }
    None
}

fn parse_vivado_clocks(text: &str) -> Vec<ClockTiming> {
    let mut clocks = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line.contains("Clock") && line.contains("Period(ns)") && line.contains("Frequency(MHz)")
        {
            let Some(separator) = lines.next() else {
                break;
            };
            if !separator.contains("---") {
                continue;
            }
            for row in lines.by_ref() {
                let trimmed = row.trim();
                if trimmed.is_empty() || trimmed.starts_with("---") {
                    break;
                }
                let mut tokens = trimmed.split_whitespace();
                let Some(name) = tokens.next() else {
                    continue;
                };
                // Skip waveform braces `{0.000 5.000}` and parse the trailing period and frequency.
                let tail_numbers: Vec<f64> = trimmed
                    .split_whitespace()
                    .skip(1)
                    .filter(|token| !token.starts_with('{') && !token.ends_with('}'))
                    .filter_map(|token| token.parse::<f64>().ok())
                    .collect();
                let period_ns = tail_numbers.first().copied().filter(|p| *p > 0.0);
                if period_ns.is_some() {
                    clocks.push(ClockTiming {
                        name: name.to_owned(),
                        period_ns,
                        wns_ns: None,
                        tns_ns: None,
                        achieved_mhz: None,
                        constraints_met: true,
                    });
                }
            }
            break;
        }
    }
    clocks
}

fn parse_vivado_intra_clock_table(text: &str) -> Vec<(String, Option<f64>, Option<f64>)> {
    let mut entries = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line.trim_start().starts_with("Clock")
            && line.contains("WNS(ns)")
            && line.contains("TNS(ns)")
        {
            let Some(separator) = lines.next() else {
                break;
            };
            if !separator.contains("---") {
                continue;
            }
            for row in lines.by_ref() {
                let trimmed = row.trim();
                if trimmed.is_empty() || trimmed.starts_with("---") {
                    break;
                }
                let cols: Vec<&str> = trimmed.split_whitespace().collect();
                if cols.len() < 3 {
                    continue;
                }
                let name = cols[0].to_owned();
                let wns = cols[1].parse::<f64>().ok();
                let tns = cols[2].parse::<f64>().ok();
                if wns.is_some() || tns.is_some() {
                    entries.push((name, wns, tns));
                }
            }
            break;
        }
    }
    entries
}

fn parse_vivado_worst_path(text: &str) -> Option<TimingPathSummary> {
    let mut slack_ns = None;
    let mut source = None;
    let mut destination = None;
    let mut data_path_delay_ns = None;
    let mut logic_levels = None;
    let mut in_path = false;

    for line in text.lines() {
        let trimmed = line.trim();
        if !in_path {
            if let Some(rest) = trimmed.strip_prefix("Slack (")
                && let Some((_, after_colon)) = rest.split_once(':')
            {
                in_path = true;
                slack_ns = parse_leading_number_with_unit(after_colon);
            }
            continue;
        }
        if trimmed.starts_with("Slack (") || trimmed.starts_with("Path ") && source.is_some() {
            break;
        }
        if source.is_none()
            && let Some(rest) = trimmed.strip_prefix("Source:")
        {
            let value = rest.split_whitespace().next().unwrap_or_default();
            if !value.is_empty() {
                source = Some(value.to_owned());
            }
        } else if destination.is_none()
            && let Some(rest) = trimmed.strip_prefix("Destination:")
        {
            let value = rest.split_whitespace().next().unwrap_or_default();
            if !value.is_empty() {
                destination = Some(value.to_owned());
            }
        } else if data_path_delay_ns.is_none()
            && let Some(rest) = trimmed.strip_prefix("Data Path Delay:")
        {
            data_path_delay_ns = parse_leading_number_with_unit(rest);
        } else if logic_levels.is_none()
            && let Some(rest) = trimmed.strip_prefix("Logic Levels:")
        {
            logic_levels = rest
                .split_whitespace()
                .next()
                .and_then(|token| token.parse::<u32>().ok());
            break;
        }
    }

    if source.is_none() && destination.is_none() {
        return None;
    }
    Some(TimingPathSummary {
        slack_ns,
        source,
        destination,
        data_path_delay_ns,
        logic_levels,
    })
}

fn parse_icecube_clocks(text: &str) -> Vec<ClockTiming> {
    let mut clocks = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line.contains("Starting Clock") && line.contains("Frequency") && line.contains("Slack") {
            let Some(separator) = lines.next() else {
                break;
            };
            if !separator.contains("---") {
                continue;
            }
            for row in lines.by_ref() {
                let trimmed = row.trim();
                if trimmed.is_empty() || trimmed.starts_with("---") || trimmed.starts_with("===") {
                    break;
                }
                let cols: Vec<&str> = trimmed.split_whitespace().collect();
                if cols.len() < 3 {
                    continue;
                }
                let name = cols[0].to_owned();
                // Rows look like: `clk_clk  100.0 MHz  2.830` or `clk_clk  100.0 MHz  139.5 MHz  2.830`
                let freq_mhz = cols[1].parse::<f64>().ok().filter(|f| *f > 0.0);
                let slack_ns = cols
                    .last()
                    .and_then(|token| parse_leading_number_with_unit(token));
                let period_ns = freq_mhz.map(|f| 1000.0 / f);
                let achieved_mhz = period_ns
                    .zip(slack_ns)
                    .and_then(|(p, s)| estimate_fmax_mhz(p, s));
                if period_ns.is_some() || slack_ns.is_some() {
                    clocks.push(ClockTiming {
                        name,
                        period_ns,
                        wns_ns: slack_ns,
                        tns_ns: slack_ns.map(|s| s.min(0.0)),
                        achieved_mhz,
                        constraints_met: slack_ns.is_some_and(|s| s >= 0.0),
                    });
                }
            }
            break;
        }
    }
    clocks
}

fn parse_icecube_worst_path(text: &str, worst_slack: Option<f64>) -> Option<TimingPathSummary> {
    let mut source = None;
    let mut destination = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if source.is_none()
            && let Some(rest) = trimmed.strip_prefix("Starting point:")
        {
            let value = rest.split_whitespace().next().unwrap_or_default();
            if !value.is_empty() {
                source = Some(value.to_owned());
            }
        } else if destination.is_none()
            && let Some(rest) = trimmed.strip_prefix("Ending point:")
        {
            let value = rest.split_whitespace().next().unwrap_or_default();
            if !value.is_empty() {
                destination = Some(value.to_owned());
            }
        }
        if source.is_some() && destination.is_some() {
            break;
        }
    }
    if source.is_none() && destination.is_none() {
        return None;
    }
    Some(TimingPathSummary {
        slack_ns: worst_slack,
        source,
        destination,
        data_path_delay_ns: None,
        logic_levels: None,
    })
}

fn parse_leading_number_with_unit(text: &str) -> Option<f64> {
    let token = text.split_whitespace().next()?;
    let trimmed =
        token.trim_end_matches(|ch: char| ch.is_ascii_alphabetic() || matches!(ch, ',' | ';'));
    trimmed.parse::<f64>().ok()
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

    #[test]
    fn parse_vivado_timing_extracts_clock_fmax_failing_endpoints_and_worst_path() {
        let report = "\
| Design Timing Summary
    WNS(ns)      TNS(ns)  TNS Failing Endpoints  TNS Total Endpoints
    -------      -------  ---------------------  -------------------
     -1.250       -4.500                      3                  120

Timing constraints are not met.

| Clock Summary
Clock        Waveform(ns)       Period(ns)      Frequency(MHz)
-----        ------------       ----------      --------------
clk_0        {0.000 5.000}      10.000          100.000

| Intra Clock Table
Clock             WNS(ns)      TNS(ns)  TNS Failing Endpoints  TNS Total Endpoints
-----             -------      -------  ---------------------  -------------------
clk_0              -1.250       -4.500                      3                  120

Slack (VIOLATED) :        -1.250ns  (required time - arrival time)
  Source:                 alu_reg[0]/C
  Destination:            acc_reg[31]/D
  Data Path Delay:        11.050ns  (logic 4.200ns (38.0%)  route 6.850ns (62.0%))
  Logic Levels:           8  (CARRY4=6 LUT3=2)
";
        let summary = parse_vivado_timing(report);
        assert!(!summary.constraints_met);
        assert_eq!(summary.wns_ns, Some(-1.25));
        assert_eq!(summary.tns_ns, Some(-4.5));
        assert_eq!(summary.failing_endpoints, Some(3));
        assert_eq!(summary.period_ns, Some(10.0));
        // Achieved period = 10.0 - (-1.25) = 11.25 ns -> 88.888... MHz
        let fmax = summary.estimated_fmax_mhz().expect("expected Fmax");
        assert!((fmax - (1000.0 / 11.25)).abs() < 0.01, "got {fmax}");

        let path = summary.worst_path.expect("expected worst path");
        assert_eq!(path.slack_ns, Some(-1.25));
        assert_eq!(path.source.as_deref(), Some("alu_reg[0]/C"));
        assert_eq!(path.destination.as_deref(), Some("acc_reg[31]/D"));
        assert_eq!(path.data_path_delay_ns, Some(11.05));
        assert_eq!(path.logic_levels, Some(8));
    }

    #[test]
    fn parse_nextpnr_report_extracts_fmax_and_critical_path() {
        let report = r#"{
            "fmax": {
                "clk": {"constraint": 100.0, "achieved": 112.4}
            },
            "critical_paths": [
                {
                    "from": "cnt_q[0]$_DFF_P_.Q",
                    "to": "cnt_q[23]$_DFF_P_.D",
                    "path": [
                        {"type": "logic", "delay": 1.2},
                        {"type": "routing", "delay": 2.3},
                        {"type": "logic", "delay": 0.8}
                    ]
                }
            ]
        }"#;
        let (timing, _) = parse_nextpnr_report(report);
        assert!(timing.constraints_met);
        assert!((timing.estimated_fmax_mhz().unwrap() - 112.4).abs() < 0.01);
        let path = timing.worst_path.expect("expected critical path");
        assert_eq!(path.source.as_deref(), Some("cnt_q[0]$_DFF_P_.Q"));
        assert_eq!(path.destination.as_deref(), Some("cnt_q[23]$_DFF_P_.D"));
        assert!((path.data_path_delay_ns.unwrap() - 4.3).abs() < 0.001);
        assert_eq!(path.logic_levels, Some(2));
    }

    #[test]
    fn parse_icecube_timing_extracts_fmax_and_endpoints() {
        let srr = "\
Worst slack in design: 2.830

Starting Clock     Frequency     Slack
--------------------------------------
clk_clk            100.0 MHz     2.830

Starting point:                 reg_a_q[0] / Q
Ending point:                   reg_b_q[7] / D
";
        let summary = parse_icecube_timing(srr);
        assert!(summary.constraints_met);
        assert_eq!(summary.period_ns, Some(10.0));
        // Achieved period = 10.0 - 2.830 = 7.170 ns -> ~139.47 MHz
        let fmax = summary.estimated_fmax_mhz().expect("expected Fmax");
        assert!((fmax - (1000.0 / 7.17)).abs() < 0.05, "got {fmax}");
        let path = summary.worst_path.expect("expected worst path");
        assert_eq!(path.source.as_deref(), Some("reg_a_q[0]"));
        assert_eq!(path.destination.as_deref(), Some("reg_b_q[7]"));
    }
}
