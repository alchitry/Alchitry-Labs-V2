use crate::{ResourceUsage, UtilizationSummary, timing_model::estimate_fmax_mhz};

pub use crate::timing_model::{
    ClockInteraction, ClockTiming, MappedTimingEndpoint, ModuleTimingHotspot,
    PostRoutePhysOptOutcome, ResolvedEndpointConfidence, ResolvedLucidLocation,
    TIMING_HISTORY_FILE, TIMING_REPORT_FILE, TimingCheckMetrics, TimingCheckType,
    TimingCheckWarning, TimingDiagnosis, TimingDiagnosisKind, TimingHistoryEntry, TimingHop,
    TimingHopKind, TimingPath, TimingPathSummary, TimingReportStage, TimingStatus, TimingSummary,
    TimingToolchain, VIVADO_TIMING_META_FILE, read_timing_history, record_timing_history,
};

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
                whs_ns: None,
                ths_ns: None,
                failing_endpoints: Some(u32::from(slack_ns < 0.0)),
                total_endpoints: None,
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
    let paths = parse_nextpnr_critical_paths(&report, &clocks, worst_slack, period_ns, worst_clock);
    let failing_path_count = paths.iter().filter(|p| p.is_failing()).count();
    let failing_endpoints = if !paths.is_empty() && failing_path_count > 0 {
        Some(failing_path_count as u32)
    } else if !clocks.is_empty() {
        Some(failing_clocks as u32)
    } else {
        None
    };
    let worst_path = paths.first().map(TimingPath::to_path_summary);
    let constraints_met = !clocks.is_empty() && clocks.iter().all(|clock| clock.constraints_met);
    let setup = (!clocks.is_empty()).then_some(TimingCheckMetrics {
        worst_slack_ns: worst_slack,
        total_negative_slack_ns: Some(total_negative_slack),
        failing_endpoints,
        total_endpoints: None,
    });
    let mut check_warnings = Vec::new();
    if clocks.is_empty() && !paths.is_empty() {
        check_warnings.push(TimingCheckWarning {
            kind: "no_clock".to_owned(),
            count: 1,
            severity: "warning".to_owned(),
            summary: "No constrained clocks found in nextpnr report; add FREQUENCY(...) in .acf or create_clock in .sdc/.xdc.".to_owned(),
        });
    }
    let mut timing = TimingSummary {
        status: if constraints_met {
            TimingStatus::Met
        } else if !clocks.is_empty() {
            TimingStatus::Failed
        } else {
            TimingStatus::Unknown
        },
        constraints_met,
        toolchain: TimingToolchain::Unknown,
        report_stage: TimingReportStage::PostRoute,
        post_route_phys_opt: None,
        marginal_warning: None,
        setup,
        hold: None,
        pulse_width: None,
        wns_ns: worst_slack,
        tns_ns: (!clocks.is_empty()).then_some(total_negative_slack),
        period_ns,
        fmax_mhz,
        failing_endpoints,
        worst_path,
        clocks,
        clock_interactions: Vec::new(),
        check_warnings,
        paths,
        module_hotspots: Vec::new(),
        raw_report_paths: Vec::new(),
        checkpoint_path: None,
    };
    timing.finalize();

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

fn parse_nextpnr_clock_event(raw: &str) -> Option<Option<&str>> {
    let trimmed = raw.trim();
    if trimmed == "<async>" {
        return Some(None);
    }
    trimmed
        .strip_prefix("posedge ")
        .or_else(|| trimmed.strip_prefix("negedge "))
        .map(str::trim)
        .filter(|clk| !clk.is_empty())
        .map(Some)
}

fn nextpnr_hop_endpoint(hop: &serde_json::Value, side: &str) -> Option<String> {
    let side_val = hop.get(side)?;
    if let Some(s) = side_val.as_str() {
        return (!s.is_empty()).then(|| s.to_owned());
    }
    let cell = side_val.get("cell").and_then(serde_json::Value::as_str)?;
    if cell.is_empty() {
        return None;
    }
    if let Some(port) = side_val
        .get("port")
        .and_then(serde_json::Value::as_str)
        .filter(|p| !p.is_empty())
    {
        Some(format!("{cell}.{port}"))
    } else {
        Some(cell.to_owned())
    }
}

fn parse_nextpnr_critical_paths(
    report: &serde_json::Value,
    clocks: &[ClockTiming],
    worst_slack: Option<f64>,
    worst_period_ns: Option<f64>,
    worst_clock: Option<&ClockTiming>,
) -> Vec<TimingPath> {
    let Some(paths) = report
        .get("critical_paths")
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };
    let mut parsed = Vec::new();
    let mut seen_intra_clocks = std::collections::HashSet::new();
    for (idx, item) in paths.iter().enumerate() {
        let raw_from = item
            .get("from")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let raw_to = item
            .get("to")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let from_event = parse_nextpnr_clock_event(raw_from);
        let to_event = parse_nextpnr_clock_event(raw_to);

        let mut delay_sum = 0.0_f64;
        let mut logic_sum = 0.0_f64;
        let mut route_sum = 0.0_f64;
        let mut has_delay = false;
        let mut logic_levels = 0_u32;
        let mut hops = Vec::new();
        let raw_hops = item.get("path").and_then(serde_json::Value::as_array);
        if let Some(raw_hops) = raw_hops {
            for hop in raw_hops {
                let delay = hop.get("delay").and_then(json_number);
                if let Some(d) = delay {
                    delay_sum += d;
                    has_delay = true;
                }
                let kind_str = hop
                    .get("type")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                let (kind, default_cell_type) = if kind_str.eq_ignore_ascii_case("logic") {
                    logic_levels = logic_levels.saturating_add(1);
                    if let Some(d) = delay {
                        logic_sum += d;
                    }
                    (TimingHopKind::Logic, Some("LOGIC"))
                } else if kind_str.eq_ignore_ascii_case("clk-to-q")
                    || kind_str.eq_ignore_ascii_case("clk_to_q")
                {
                    if let Some(d) = delay {
                        logic_sum += d;
                    }
                    (TimingHopKind::Logic, Some("CLK-TO-Q"))
                } else if kind_str.eq_ignore_ascii_case("setup") {
                    if let Some(d) = delay {
                        logic_sum += d;
                    }
                    (TimingHopKind::Logic, Some("SETUP"))
                } else if kind_str.eq_ignore_ascii_case("source") {
                    if let Some(d) = delay {
                        logic_sum += d;
                    }
                    (TimingHopKind::Logic, Some("SOURCE"))
                } else if kind_str.eq_ignore_ascii_case("routing")
                    || kind_str.eq_ignore_ascii_case("route")
                {
                    if let Some(d) = delay {
                        route_sum += d;
                    }
                    (TimingHopKind::Route, Some("NET"))
                } else {
                    (TimingHopKind::Unknown, None)
                };
                let net_name = hop.get("net").and_then(serde_json::Value::as_str);
                let resource = if kind == TimingHopKind::Route {
                    net_name
                        .map(str::to_owned)
                        .or_else(|| nextpnr_hop_endpoint(hop, "from"))
                        .or_else(|| nextpnr_hop_endpoint(hop, "to"))
                } else {
                    nextpnr_hop_endpoint(hop, "from")
                        .or_else(|| nextpnr_hop_endpoint(hop, "to"))
                        .or_else(|| net_name.map(str::to_owned))
                }
                .unwrap_or_else(|| kind_str.to_owned());
                let cell_type = hop
                    .get("cell_type")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| default_cell_type.map(str::to_owned));
                let location = hop
                    .get("from")
                    .and_then(|v| v.get("loc"))
                    .or_else(|| hop.get("to").and_then(|v| v.get("loc")))
                    .and_then(|loc| {
                        let arr = loc.as_array()?;
                        if arr.len() >= 2 {
                            Some(format!("X{}Y{}", arr[0], arr[1]))
                        } else {
                            None
                        }
                    });
                hops.push(TimingHop {
                    kind,
                    cell_type,
                    resource,
                    location,
                    fanout: hop
                        .get("fanout")
                        .and_then(serde_json::Value::as_u64)
                        .and_then(|v| u32::try_from(v).ok()),
                    incr_delay_ns: delay,
                    cumulative_ns: has_delay.then_some(delay_sum),
                    lucid: None,
                });
            }
        }
        let first_hop_src = raw_hops
            .and_then(|arr| arr.first())
            .and_then(|h| nextpnr_hop_endpoint(h, "from"));
        let last_hop_dst = raw_hops
            .and_then(|arr| arr.last())
            .and_then(|h| nextpnr_hop_endpoint(h, "to"));

        let (launch_clock, source) = match from_event {
            Some(clk) => (
                clk.map(str::to_owned),
                first_hop_src.unwrap_or_else(|| raw_from.to_owned()),
            ),
            None => (
                worst_clock.map(|c| c.name.clone()),
                if !raw_from.is_empty() {
                    raw_from.to_owned()
                } else {
                    first_hop_src.unwrap_or_default()
                },
            ),
        };
        let (capture_clock, destination) = match to_event {
            Some(clk) => (
                clk.map(str::to_owned),
                last_hop_dst.unwrap_or_else(|| raw_to.to_owned()),
            ),
            None => (
                worst_clock.map(|c| c.name.clone()),
                if !raw_to.is_empty() {
                    raw_to.to_owned()
                } else {
                    last_hop_dst.unwrap_or_default()
                },
            ),
        };

        if source.is_empty() && destination.is_empty() && !has_delay {
            continue;
        }

        let explicit_slack = item.get("slack").and_then(json_number);
        let (requirement_ns, path_slack) = if from_event.is_some() || to_event.is_some() {
            if let Some(clk_name) = launch_clock
                .as_deref()
                .filter(|_| launch_clock == capture_clock)
            {
                let domain_clk = clocks.iter().find(|c| c.name == clk_name);
                let req = domain_clk.and_then(|c| c.period_ns);
                let computed = req.zip(has_delay.then_some(delay_sum)).map(|(p, d)| p - d);
                let first_for_domain = seen_intra_clocks.insert(clk_name.to_owned());
                let slack = explicit_slack.or_else(|| {
                    if first_for_domain {
                        domain_clk.and_then(|c| c.wns_ns).or(computed)
                    } else {
                        computed
                    }
                });
                (req, slack)
            } else if launch_clock != capture_clock {
                let cap_req = capture_clock
                    .as_deref()
                    .and_then(|cn| clocks.iter().find(|c| c.name == cn))
                    .and_then(|c| c.period_ns);
                let slack = explicit_slack.or_else(|| {
                    cap_req
                        .zip(has_delay.then_some(delay_sum))
                        .map(|(p, d)| p - d)
                });
                (cap_req, slack)
            } else {
                (None, explicit_slack)
            }
        } else {
            let slack = explicit_slack.or_else(|| {
                if idx == 0 {
                    worst_slack.or_else(|| {
                        worst_period_ns
                            .zip(has_delay.then_some(delay_sum))
                            .map(|(p, d)| p - d)
                    })
                } else {
                    worst_period_ns
                        .zip(has_delay.then_some(delay_sum))
                        .map(|(p, d)| p - d)
                        .or(worst_slack)
                }
            });
            (worst_period_ns, slack)
        };

        parsed.push(TimingPath {
            index: idx + 1,
            check_type: TimingCheckType::Setup,
            slack_ns: path_slack,
            requirement_ns,
            launch_clock,
            capture_clock,
            clock_skew_ns: None,
            clock_uncertainty_ns: None,
            data_path_delay_ns: has_delay.then_some(delay_sum),
            logic_delay_ns: has_delay.then_some(logic_sum),
            route_delay_ns: has_delay.then_some(route_sum),
            logic_levels: (logic_levels > 0).then_some(logic_levels),
            max_fanout: hops.iter().filter_map(|h| h.fanout).max(),
            source,
            destination,
            source_lucid: None,
            destination_lucid: None,
            hops,
            diagnoses: Vec::new(),
        });
    }
    parsed.sort_by(|a, b| {
        a.slack_ns
            .unwrap_or(f64::INFINITY)
            .total_cmp(&b.slack_ns.unwrap_or(f64::INFINITY))
    });
    for (idx, path) in parsed.iter_mut().enumerate() {
        path.index = idx + 1;
    }
    parsed
}

fn json_number(value: &serde_json::Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
}

pub fn parse_vivado_timing(text: &str) -> TimingSummary {
    let table = parse_vivado_table(text).unwrap_or_else(|| VivadoTableSummary {
        wns: number_after(text, "WNS(ns)"),
        tns: number_after(text, "TNS(ns)"),
        tns_failing: None,
        tns_total: None,
        whs: number_after(text, "WHS(ns)"),
        ths: number_after(text, "THS(ns)"),
        ths_failing: None,
        ths_total: None,
        wpws: number_after(text, "WPWS(ns)"),
        tpws: number_after(text, "TPWS(ns)"),
        tpws_failing: None,
        tpws_total: None,
        extra_failed: false,
    });
    let met_banner = text.contains("All user specified timing constraints are met.");
    let not_met_banner = text.contains("Timing constraints are not met.");
    let mut clocks = parse_vivado_clocks(text);
    let intra_clocks = parse_vivado_intra_clock_table(text);
    for entry in intra_clocks {
        if let Some(clock) = clocks.iter_mut().find(|clock| clock.name == entry.name) {
            clock.wns_ns = entry.wns;
            clock.tns_ns = entry.tns;
            clock.whs_ns = entry.whs;
            clock.ths_ns = entry.ths;
            clock.failing_endpoints = entry.failing_endpoints;
            clock.total_endpoints = entry.total_endpoints;
            clock.constraints_met = entry.wns.is_none_or(|v| v >= 0.0)
                && entry.tns.is_none_or(|v| v >= 0.0)
                && entry.whs.is_none_or(|v| v >= 0.0)
                && entry.ths.is_none_or(|v| v >= 0.0)
                && (entry.wns.is_some() || entry.whs.is_some());
            clock.achieved_mhz = clock
                .period_ns
                .zip(entry.wns)
                .and_then(|(p, s)| estimate_fmax_mhz(p, s));
        } else {
            clocks.push(ClockTiming {
                name: entry.name,
                period_ns: None,
                wns_ns: entry.wns,
                tns_ns: entry.tns,
                whs_ns: entry.whs,
                ths_ns: entry.ths,
                failing_endpoints: entry.failing_endpoints,
                total_endpoints: entry.total_endpoints,
                achieved_mhz: None,
                constraints_met: entry.wns.is_none_or(|v| v >= 0.0)
                    && entry.tns.is_none_or(|v| v >= 0.0)
                    && entry.whs.is_none_or(|v| v >= 0.0)
                    && entry.ths.is_none_or(|v| v >= 0.0)
                    && (entry.wns.is_some() || entry.whs.is_some()),
            });
        }
    }
    if clocks.len() == 1 && clocks[0].wns_ns.is_none() {
        clocks[0].wns_ns = table.wns;
        clocks[0].tns_ns = table.tns;
        clocks[0].whs_ns = table.whs;
        clocks[0].ths_ns = table.ths;
        clocks[0].failing_endpoints = table.tns_failing;
        clocks[0].total_endpoints = table.tns_total;
        clocks[0].constraints_met = table.wns.is_some_and(|v| v >= 0.0)
            && table.tns.is_none_or(|v| v >= 0.0)
            && table.whs.is_none_or(|v| v >= 0.0)
            && table.ths.is_none_or(|v| v >= 0.0);
        clocks[0].achieved_mhz = clocks[0]
            .period_ns
            .zip(table.wns)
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
    let paths = parse_vivado_paths(text);
    let worst_path = paths.first().map(TimingPath::to_path_summary);
    let check_warnings = parse_vivado_check_timing(text);
    let setup = TimingCheckMetrics {
        worst_slack_ns: table.wns,
        total_negative_slack_ns: table.tns,
        failing_endpoints: table.tns_failing,
        total_endpoints: table.tns_total,
    };
    let hold = TimingCheckMetrics {
        worst_slack_ns: table.whs,
        total_negative_slack_ns: table.ths,
        failing_endpoints: table.ths_failing,
        total_endpoints: table.ths_total,
    };
    let pulse_width = TimingCheckMetrics {
        worst_slack_ns: table.wpws,
        total_negative_slack_ns: table.tpws,
        failing_endpoints: table.tpws_failing,
        total_endpoints: table.tpws_total,
    };
    let has_failure = not_met_banner
        || table.extra_failed
        || setup.has_failure()
        || hold.has_failure()
        || pulse_width.has_failure();
    let constraints_met = !has_failure
        && ((table.wns.is_some_and(|value| value >= 0.0)
            && table.tns.is_some_and(|value| value >= 0.0))
            || (met_banner && table.wns.is_none()));
    let mut summary = TimingSummary {
        status: if constraints_met {
            TimingStatus::Met
        } else if has_failure {
            TimingStatus::Failed
        } else {
            TimingStatus::Unknown
        },
        constraints_met,
        toolchain: TimingToolchain::Vivado,
        report_stage: TimingReportStage::PostRoute,
        post_route_phys_opt: None,
        marginal_warning: None,
        setup: (!setup.is_empty()).then_some(setup),
        hold: (!hold.is_empty()).then_some(hold),
        pulse_width: (!pulse_width.is_empty()).then_some(pulse_width),
        wns_ns: table.wns,
        tns_ns: table.tns,
        period_ns,
        fmax_mhz: None,
        failing_endpoints: table.tns_failing,
        worst_path,
        clocks,
        clock_interactions: Vec::new(),
        check_warnings,
        paths,
        module_hotspots: Vec::new(),
        raw_report_paths: Vec::new(),
        checkpoint_path: None,
    };
    summary.fmax_mhz = summary.estimated_fmax_mhz();
    summary.finalize();
    summary
}

pub fn parse_vivado_timing_meta(text: &str) -> Option<PostRoutePhysOptOutcome> {
    let val: serde_json::Value = serde_json::from_str(text).ok()?;
    let ran = val
        .get("post_route_phys_opt_ran")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let closed_timing = val
        .get("closed_timing")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    Some(PostRoutePhysOptOutcome {
        ran,
        pre_wns_ns: val.get("pre_wns_ns").and_then(json_number),
        pre_whs_ns: val.get("pre_whs_ns").and_then(json_number),
        post_wns_ns: val.get("post_wns_ns").and_then(json_number),
        post_whs_ns: val.get("post_whs_ns").and_then(json_number),
        closed_timing,
    })
}

fn dash_column_spans(separator: &str) -> Vec<(usize, usize)> {
    let bytes = separator.as_bytes();
    let mut spans = Vec::new();
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'-' {
            let start = idx;
            while idx < bytes.len() && bytes[idx] == b'-' {
                idx += 1;
            }
            spans.push((start, idx));
        } else {
            idx += 1;
        }
    }
    spans
}

fn slice_dash_column<'a>(line: &'a str, spans: &[(usize, usize)], col_idx: usize) -> &'a str {
    let Some(&(dash_start, dash_end)) = spans.get(col_idx) else {
        return "";
    };
    if dash_start >= line.len() {
        return "";
    }
    let prev_end = col_idx
        .checked_sub(1)
        .and_then(|prev| spans.get(prev).map(|&(_, end)| end))
        .unwrap_or(0)
        .min(line.len());
    let mut start = dash_start.min(line.len());
    let bytes = line.as_bytes();
    while start > prev_end && !bytes[start - 1].is_ascii_whitespace() {
        start -= 1;
    }
    let end = if col_idx + 1 >= spans.len() {
        line.len()
    } else {
        let next_start = spans[col_idx + 1].0.min(line.len());
        let mut end = dash_end.min(line.len());
        while end < next_start && !bytes[end].is_ascii_whitespace() {
            end += 1;
        }
        end
    };
    if start <= end && line.is_char_boundary(start) && line.is_char_boundary(end) {
        line[start..end].trim()
    } else {
        ""
    }
}

pub fn parse_vivado_clock_interaction(text: &str) -> Vec<ClockInteraction> {
    let mut interactions = Vec::new();
    let mut lines = text.lines();
    while let Some(header_line) = lines.next() {
        if header_line.contains("From Clock")
            && header_line.contains("To Clock")
            && header_line.contains("WNS(ns)")
        {
            let Some(separator) = lines.next() else {
                break;
            };
            if !separator.contains("---") {
                continue;
            }
            let spans = dash_column_spans(separator);
            let mut from_col = None;
            let mut to_col = None;
            let mut wns_col = None;
            let mut tns_col = None;
            let mut failing_col = None;
            let mut total_col = None;
            let mut req_col = None;
            let mut constraints_col = None;

            for idx in 0..spans.len() {
                let col_name = slice_dash_column(header_line, &spans, idx).to_ascii_lowercase();
                if col_name == "from clock" {
                    from_col = Some(idx);
                } else if col_name == "to clock" {
                    to_col = Some(idx);
                } else if col_name == "wns(ns)" || col_name == "wns" {
                    wns_col = Some(idx);
                } else if col_name == "tns(ns)" || col_name == "tns" {
                    tns_col = Some(idx);
                } else if col_name.contains("failing endpoints")
                    && !col_name.contains("ths")
                    && !col_name.contains("tpws")
                {
                    failing_col = Some(idx);
                } else if col_name.contains("total endpoints")
                    && !col_name.contains("ths")
                    && !col_name.contains("tpws")
                {
                    total_col = Some(idx);
                } else if col_name.contains("requirement") {
                    req_col = Some(idx);
                } else if col_name.contains("constraints") {
                    constraints_col = Some(idx);
                }
            }

            for row in lines.by_ref() {
                let trimmed = row.trim();
                if trimmed.is_empty() || trimmed.starts_with("---") {
                    break;
                }
                if spans.len() >= 4 && from_col.is_some() && to_col.is_some() {
                    let cell = |col: Option<usize>| {
                        col.map(|idx| slice_dash_column(row, &spans, idx))
                            .unwrap_or("")
                    };
                    let parse_f64 = |col: Option<usize>| {
                        let s = cell(col);
                        (!s.is_empty() && !s.eq_ignore_ascii_case("NA"))
                            .then(|| s.parse::<f64>().ok())
                            .flatten()
                    };
                    let parse_u32 = |col: Option<usize>| {
                        let s = cell(col);
                        (!s.is_empty() && !s.eq_ignore_ascii_case("NA"))
                            .then(|| s.parse::<u32>().ok())
                            .flatten()
                    };
                    let from_clock = cell(from_col).to_owned();
                    let to_clock = cell(to_col).to_owned();
                    if from_clock.is_empty() || to_clock.is_empty() {
                        continue;
                    }
                    let wns_ns = parse_f64(wns_col);
                    let tns_ns = parse_f64(tns_col);
                    let failing_endpoints = parse_u32(failing_col);
                    let total_endpoints = parse_u32(total_col);
                    let path_requirement_ns = parse_f64(req_col);
                    let tail = cell(constraints_col).to_owned();
                    let unsafe_cdc = tail.to_ascii_lowercase().contains("unsafe")
                        || (from_clock != to_clock && wns_ns.is_some_and(|v| v < 0.0));
                    interactions.push(ClockInteraction {
                        from_clock,
                        to_clock,
                        wns_ns,
                        tns_ns,
                        failing_endpoints,
                        total_endpoints,
                        path_requirement_ns,
                        inter_clock_constraints: tail,
                        unsafe_cdc,
                    });
                }
            }
            break;
        }
    }
    interactions
}

pub fn parse_vivado_paths(text: &str) -> Vec<TimingPath> {
    let mut paths = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0usize;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        let Some(rest) = trimmed.strip_prefix("Slack (") else {
            i += 1;
            continue;
        };
        let Some((_, after_colon)) = rest.split_once(':') else {
            i += 1;
            continue;
        };
        let slack_ns = parse_leading_number_with_unit(after_colon);
        let mut path = TimingPath {
            index: paths.len() + 1,
            check_type: TimingCheckType::Setup,
            slack_ns,
            ..TimingPath::default()
        };
        i += 1;

        let mut in_data_path_table = false;
        let mut section_started = false;
        let mut in_clock_section = false;
        while i < lines.len() {
            let line = lines[i];
            let trimmed = line.trim();
            if trimmed.starts_with("Slack (")
                || (trimmed.starts_with("----") && !in_data_path_table && !path.hops.is_empty())
                || trimmed.starts_with("| ")
            {
                break;
            }

            if !in_data_path_table {
                if let Some(val) = trimmed.strip_prefix("Source:") {
                    let token = val.split_whitespace().next().unwrap_or_default();
                    if !token.is_empty() {
                        path.source = token.to_owned();
                    }
                    if let Some(clk) = extract_clocked_by(val) {
                        path.launch_clock = Some(clk);
                    }
                } else if path.launch_clock.is_none()
                    && trimmed.contains("clocked by")
                    && path.destination.is_empty()
                {
                    path.launch_clock = extract_clocked_by(trimmed);
                } else if let Some(val) = trimmed.strip_prefix("Destination:") {
                    let token = val.split_whitespace().next().unwrap_or_default();
                    if !token.is_empty() {
                        path.destination = token.to_owned();
                    }
                    if let Some(clk) = extract_clocked_by(val) {
                        path.capture_clock = Some(clk);
                    }
                } else if path.capture_clock.is_none()
                    && trimmed.contains("clocked by")
                    && !path.destination.is_empty()
                {
                    path.capture_clock = extract_clocked_by(trimmed);
                } else if let Some(val) = trimmed.strip_prefix("Path Type:") {
                    let lower = val.to_ascii_lowercase();
                    path.check_type = if lower.contains("hold") {
                        TimingCheckType::Hold
                    } else if lower.contains("pulse") {
                        TimingCheckType::PulseWidth
                    } else if lower.contains("recovery") {
                        TimingCheckType::Recovery
                    } else if lower.contains("removal") {
                        TimingCheckType::Removal
                    } else {
                        TimingCheckType::Setup
                    };
                } else if let Some(val) = trimmed.strip_prefix("Requirement:") {
                    path.requirement_ns = parse_leading_number_with_unit(val);
                } else if let Some(val) = trimmed.strip_prefix("Data Path Delay:") {
                    path.data_path_delay_ns = parse_leading_number_with_unit(val);
                    if let Some((_, after_logic)) = val.split_once("logic ") {
                        path.logic_delay_ns = parse_leading_number_with_unit(after_logic);
                    }
                    if let Some((_, after_route)) = val.split_once("route ") {
                        path.route_delay_ns = parse_leading_number_with_unit(after_route);
                    }
                } else if let Some(val) = trimmed.strip_prefix("Logic Levels:") {
                    path.logic_levels = val
                        .split_whitespace()
                        .next()
                        .and_then(|token| token.parse::<u32>().ok());
                } else if let Some(val) = trimmed.strip_prefix("Clock Path Skew:") {
                    path.clock_skew_ns = parse_leading_number_with_unit(val);
                } else if let Some(val) = trimmed.strip_prefix("Clock Uncertainty:") {
                    path.clock_uncertainty_ns = parse_leading_number_with_unit(val);
                } else if trimmed.contains("Location")
                    && trimmed.contains("Delay type")
                    && trimmed.contains("Netlist Resource")
                {
                    in_data_path_table = true;
                    section_started = false;
                    in_clock_section = false;
                    // Skip dashes separator line if present
                    if i + 1 < lines.len() && lines[i + 1].contains("---") {
                        i += 1;
                    }
                }
            } else if trimmed.is_empty() {
                // Blank lines can separate launch clock / data path / destination clock sections.
            } else if trimmed.starts_with("slack")
                || trimmed.starts_with("required time")
                || trimmed.starts_with("data required time")
                || trimmed.starts_with("arrival time")
                || trimmed.starts_with("data arrival time")
                || trimmed.starts_with("Path ")
            {
                break;
            } else if trimmed.starts_with("---") {
                if in_clock_section && path.hops.is_empty() {
                    // Finished launch clock tree section; advance into the data path section.
                    in_clock_section = false;
                    section_started = false;
                } else if !path.hops.is_empty() {
                    break;
                }
            } else {
                if !section_started {
                    section_started = true;
                    in_clock_section =
                        trimmed.starts_with("(clock ") || trimmed.starts_with("clock ");
                }
                if !in_clock_section && let Some(hop) = parse_vivado_hop_line(line) {
                    if let Some(fo) = hop.fanout {
                        path.max_fanout = Some(path.max_fanout.map_or(fo, |cur| cur.max(fo)));
                    }
                    path.hops.push(hop);
                }
            }
            i += 1;
        }

        if !path.source.is_empty() || !path.destination.is_empty() {
            paths.push(path);
        }
    }

    paths
}

fn extract_clocked_by(text: &str) -> Option<String> {
    let (_, after) = text.split_once("clocked by ")?;
    let token = after
        .split_whitespace()
        .next()?
        .trim_end_matches([')', '}', ',', ';']);
    (!token.is_empty()).then(|| token.to_owned())
}

fn parse_vivado_hop_line(line: &str) -> Option<TimingHop> {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("clock ")
        || trimmed.starts_with("required")
        || trimmed.starts_with("arrival")
        || trimmed.starts_with("data arrival")
        || trimmed.starts_with("max delay")
    {
        return None;
    }

    // Standard Vivado row examples:
    //   SLICE_X12Y45         FDRE (Prop_fdre_C_Q)         0.456     5.210 r  alu/D_acc_q_reg[0]/Q
    //                        net (fo=12, routed)          1.123     6.333    alu/D_acc_q[0]
    //   SLICE_X14Y46         LUT6 (Prop_lut6_I0_O)        0.124     6.457 r  alu/D_res_d[15]_i_2/O
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.len() < 4 {
        return None;
    }

    // Find the two consecutive floating-point numbers (`Incr(ns)` and `Path(ns)`).
    let mut num_idx = None;
    for idx in 1..tokens.len().saturating_sub(1) {
        if tokens[idx].parse::<f64>().is_ok() && tokens[idx + 1].parse::<f64>().is_ok() {
            num_idx = Some(idx);
            break;
        }
    }
    let num_idx = num_idx?;
    let incr = tokens[num_idx].parse::<f64>().ok()?;
    let cumul = tokens[num_idx + 1].parse::<f64>().ok()?;

    // Extract resource after `Path(ns)` (skip optional edge marker `r` or `f`).
    let mut res_start = num_idx + 2;
    if res_start < tokens.len() && matches!(tokens[res_start], "r" | "f") {
        res_start += 1;
    }
    if res_start >= tokens.len() {
        return None;
    }
    let resource = tokens[res_start..].join(" ");
    let prefix = tokens[..num_idx].join(" ");

    let is_net = prefix.contains("net (") || tokens[0] == "net";
    let fanout = if let Some((_, after_fo)) = prefix.split_once("fo=") {
        after_fo
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .and_then(|digits| digits.parse::<u32>().ok())
    } else {
        None
    };

    let (location, cell_type, kind) = if is_net {
        (None, Some("NET".to_owned()), TimingHopKind::Route)
    } else {
        let has_location = tokens[0].contains('_')
            && (tokens[0].starts_with("SLICE")
                || tokens[0].starts_with("RAMB")
                || tokens[0].starts_with("DSP")
                || tokens[0].starts_with("BUFG")
                || tokens[0].starts_with("MMCME")
                || tokens[0].starts_with("PLLE")
                || tokens[0].starts_with("IOB")
                || tokens[0]
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()));
        if has_location && num_idx >= 2 {
            let ct = tokens[1].to_owned();
            let k = if ct.starts_with("BUFG") || ct.starts_with("MMCM") || ct.starts_with("PLL") {
                TimingHopKind::Clock
            } else {
                TimingHopKind::Logic
            };
            (Some(tokens[0].to_owned()), Some(ct), k)
        } else {
            let ct = tokens[0].to_owned();
            let k = if ct.eq_ignore_ascii_case("clock") {
                TimingHopKind::Clock
            } else {
                TimingHopKind::Logic
            };
            (None, Some(ct), k)
        }
    };

    Some(TimingHop {
        kind,
        cell_type,
        resource,
        location,
        fanout,
        incr_delay_ns: Some(incr),
        cumulative_ns: Some(cumul),
        lucid: None,
    })
}

fn parse_vivado_check_timing(text: &str) -> Vec<TimingCheckWarning> {
    let mut warnings = Vec::new();
    let checks = [
        (
            "checking no_clock",
            "no_clock",
            "Registers have no clock defined",
        ),
        (
            "checking unconstrained_internal_endpoints",
            "unconstrained_internal_endpoints",
            "Internal register endpoints are unconstrained",
        ),
        (
            "checking loops",
            "combinational_loops",
            "Combinational timing loops detected",
        ),
        (
            "checking latch_loops",
            "latch_loops",
            "Latch loops detected",
        ),
        (
            "checking multiple_clock",
            "multiple_clock",
            "Register pins are driven by multiple clocks",
        ),
    ];
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        for (needle, kind, summary) in checks {
            if let Some(pos) = lower.find(needle) {
                let tail = &line[pos + needle.len()..];
                if let Some(open) = tail.find('(')
                    && let Some(close) = tail[open + 1..].find(')')
                    && let Ok(count) = tail[open + 1..open + 1 + close].trim().parse::<u32>()
                    && count > 0
                {
                    warnings.push(TimingCheckWarning {
                        kind: kind.to_owned(),
                        count,
                        severity: if kind.contains("loop") {
                            "error".to_owned()
                        } else {
                            "warning".to_owned()
                        },
                        summary: format!("{summary} ({count})"),
                    });
                }
            }
        }
    }
    warnings
}

pub fn parse_icecube_timing(text: &str) -> TimingSummary {
    let is_sbtimer = text.contains("sbtimer")
        || text.contains("Clock Summary")
        || text.contains("Path Details")
        || text.contains("Timing Analysis Summary")
        || (text.contains("Slack") && text.contains("Data Path Delay"));
    let report_stage = if is_sbtimer {
        TimingReportStage::PostRoute
    } else {
        TimingReportStage::PostSynthesis
    };

    let clocks = parse_icecube_clocks(text);
    let mut wns = number_after(text, "Worst slack in design")
        .or_else(|| number_after(text, "Worst Slack"))
        .or_else(|| number_after(text, "Worst slack"))
        .or_else(|| number_after(text, "Worst Setup Slack"))
        .or_else(|| number_after(text, "Path Slack:"))
        .or_else(|| number_after(text, "Slack:"))
        .or_else(|| {
            clocks
                .iter()
                .filter_map(|c| c.wns_ns)
                .min_by(f64::total_cmp)
        });
    let tns = number_after(text, "Total Negative Slack");
    let whs = number_after(text, "Worst Hold Slack");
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
    let fmax_mhz = number_after(text, "Estimated Frequency")
        .or_else(|| number_after(text, "Achieved Frequency"))
        .filter(|freq| *freq > 0.0);
    let paths = parse_icecube_paths(text, wns, period_ns);
    if wns.is_none() {
        wns = paths
            .iter()
            .filter_map(|p| p.slack_ns)
            .min_by(f64::total_cmp);
    }
    let worst_path = paths.first().map(TimingPath::to_path_summary);
    let failing_paths = paths.iter().filter(|p| p.is_failing()).count();
    let failing_endpoints = (failing_paths > 0).then_some(failing_paths as u32);
    let has_failure = wns.is_some_and(|value| value < 0.0)
        || tns.is_some_and(|value| value < 0.0)
        || whs.is_some_and(|value| value < 0.0)
        || failing_paths > 0;
    let constraints_met = !has_failure
        && wns.is_some_and(|value| value >= 0.0)
        && tns.is_none_or(|value| value >= 0.0)
        && whs.is_none_or(|value| value >= 0.0);
    let setup = (wns.is_some() || tns.is_some()).then_some(TimingCheckMetrics {
        worst_slack_ns: wns,
        total_negative_slack_ns: tns,
        failing_endpoints,
        total_endpoints: None,
    });
    let hold = whs.map(|whs_val| TimingCheckMetrics {
        worst_slack_ns: Some(whs_val),
        total_negative_slack_ns: None,
        failing_endpoints: None,
        total_endpoints: None,
    });
    let mut summary = TimingSummary {
        status: if constraints_met {
            TimingStatus::Met
        } else if has_failure {
            TimingStatus::Failed
        } else {
            TimingStatus::Unknown
        },
        constraints_met,
        toolchain: TimingToolchain::IceCube2,
        report_stage,
        post_route_phys_opt: None,
        marginal_warning: None,
        setup,
        hold,
        pulse_width: None,
        wns_ns: wns,
        tns_ns: tns,
        period_ns,
        fmax_mhz,
        failing_endpoints,
        worst_path,
        clocks,
        clock_interactions: Vec::new(),
        check_warnings: Vec::new(),
        paths,
        module_hotspots: Vec::new(),
        raw_report_paths: Vec::new(),
        checkpoint_path: None,
    };
    summary.fmax_mhz = summary.estimated_fmax_mhz();
    summary.finalize();
    summary
}

struct VivadoTableSummary {
    wns: Option<f64>,
    tns: Option<f64>,
    tns_failing: Option<u32>,
    tns_total: Option<u32>,
    whs: Option<f64>,
    ths: Option<f64>,
    ths_failing: Option<u32>,
    ths_total: Option<u32>,
    wpws: Option<f64>,
    tpws: Option<f64>,
    tpws_failing: Option<u32>,
    tpws_total: Option<u32>,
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
            let parse_f64 = |idx: usize| cols.get(idx).and_then(|token| token.parse::<f64>().ok());
            let parse_u32 = |idx: usize| cols.get(idx).and_then(|token| token.parse::<u32>().ok());
            let wns = parse_f64(0);
            let tns = parse_f64(1);
            let tns_failing = parse_u32(2);
            let tns_total = parse_u32(3);
            let (whs, ths, ths_failing, ths_total) = if line.contains("WHS(ns)") {
                (parse_f64(4), parse_f64(5), parse_u32(6), parse_u32(7))
            } else {
                (None, None, None, None)
            };
            let (wpws, tpws, tpws_failing, tpws_total) = if line.contains("WPWS(ns)") {
                (parse_f64(8), parse_f64(9), parse_u32(10), parse_u32(11))
            } else {
                (None, None, None, None)
            };
            let extra_failed = whs.is_some_and(|v| v < 0.0)
                || ths.is_some_and(|v| v < 0.0)
                || wpws.is_some_and(|v| v < 0.0)
                || tpws.is_some_and(|v| v < 0.0);
            return Some(VivadoTableSummary {
                wns,
                tns,
                tns_failing,
                tns_total,
                whs,
                ths,
                ths_failing,
                ths_total,
                wpws,
                tpws,
                tpws_failing,
                tpws_total,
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
                        constraints_met: true,
                        ..ClockTiming::default()
                    });
                }
            }
            break;
        }
    }
    clocks
}

struct IntraClockRow {
    name: String,
    wns: Option<f64>,
    tns: Option<f64>,
    failing_endpoints: Option<u32>,
    total_endpoints: Option<u32>,
    whs: Option<f64>,
    ths: Option<f64>,
}

fn parse_vivado_intra_clock_table(text: &str) -> Vec<IntraClockRow> {
    let mut entries = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line.trim_start().starts_with("Clock")
            && line.contains("WNS(ns)")
            && line.contains("TNS(ns)")
        {
            let has_whs = line.contains("WHS(ns)");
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
                let failing_endpoints = cols.get(3).and_then(|t| t.parse::<u32>().ok());
                let total_endpoints = cols.get(4).and_then(|t| t.parse::<u32>().ok());
                let (whs, ths) = if has_whs {
                    (
                        cols.get(5).and_then(|t| t.parse::<f64>().ok()),
                        cols.get(6).and_then(|t| t.parse::<f64>().ok()),
                    )
                } else {
                    (None, None)
                };
                if wns.is_some() || tns.is_some() || whs.is_some() {
                    entries.push(IntraClockRow {
                        name,
                        wns,
                        tns,
                        failing_endpoints,
                        total_endpoints,
                        whs,
                        ths,
                    });
                }
            }
            break;
        }
    }
    entries
}

fn parse_icecube_clocks(text: &str) -> Vec<ClockTiming> {
    let mut clocks = Vec::new();
    let mut lines = text.lines();
    let mut prev_line = "";
    while let Some(line) = lines.next() {
        let is_header = (line.contains("Starting Clock")
            || line.contains("Clock Name")
            || (prev_line.contains("Starting") && line.trim_start().starts_with("Clock")))
            && line.contains("Frequency")
            && line.contains("Slack");
        prev_line = line;
        if is_header {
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
                let freq_mhz = parse_leading_number_with_unit(cols[1]).filter(|f| *f > 0.0);
                let mut slack_ns = None;
                for token in cols.iter().skip(2).rev() {
                    if token.eq_ignore_ascii_case("NA")
                        || token.eq_ignore_ascii_case("N/A")
                        || *token == "-"
                    {
                        break;
                    }
                    if let Some(val) = parse_leading_number_with_unit(token) {
                        slack_ns = Some(val);
                        break;
                    }
                }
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
                        whs_ns: None,
                        ths_ns: None,
                        failing_endpoints: slack_ns.map(|s| u32::from(s < 0.0)),
                        total_endpoints: None,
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

fn parse_icecube_paths(
    text: &str,
    default_slack: Option<f64>,
    default_period: Option<f64>,
) -> Vec<TimingPath> {
    let mut paths = Vec::new();
    let mut current: Option<(TimingPath, Option<f64>, Option<f64>)> = None;

    let flush = |current: &mut Option<(TimingPath, Option<f64>, Option<f64>)>,
                 paths: &mut Vec<TimingPath>| {
        if let Some((mut path, hop_logic, hop_route)) = current.take()
            && (!path.source.is_empty() || !path.destination.is_empty())
        {
            if path.logic_delay_ns.is_none() {
                path.logic_delay_ns = hop_logic;
            }
            if path.route_delay_ns.is_none() {
                path.route_delay_ns = hop_route;
            }
            if path.data_path_delay_ns.is_none()
                && (path.logic_delay_ns.is_some() || path.route_delay_ns.is_some())
            {
                path.data_path_delay_ns =
                    Some(path.logic_delay_ns.unwrap_or(0.0) + path.route_delay_ns.unwrap_or(0.0));
            }
            if path.slack_ns.is_none() && paths.is_empty() {
                path.slack_ns = default_slack;
            }
            if path.requirement_ns.is_none() {
                path.requirement_ns = default_period;
            }
            path.index = paths.len() + 1;
            paths.push(path);
        }
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("Starting point:")
            .or_else(|| trimmed.strip_prefix("Startpoint:"))
        {
            flush(&mut current, &mut paths);
            let value = rest.split_whitespace().next().unwrap_or_default();
            if !value.is_empty() {
                current = Some((
                    TimingPath {
                        source: value.to_owned(),
                        check_type: TimingCheckType::Setup,
                        ..TimingPath::default()
                    },
                    None,
                    None,
                ));
            }
        } else if let Some((path, hop_logic, hop_route)) = current.as_mut() {
            if let Some(rest) = trimmed
                .strip_prefix("Ending point:")
                .or_else(|| trimmed.strip_prefix("Endpoint:"))
            {
                let value = rest.split_whitespace().next().unwrap_or_default();
                if !value.is_empty() {
                    path.destination = value.to_owned();
                }
            } else if let Some(rest) = trimmed
                .strip_prefix("Path Slack:")
                .or_else(|| trimmed.strip_prefix("Slack:"))
            {
                path.slack_ns = parse_leading_number_with_unit(rest);
            } else if let Some(rest) = trimmed.strip_prefix("Data Path Delay:") {
                path.data_path_delay_ns = parse_leading_number_with_unit(rest);
            } else if let Some(rest) = trimmed.strip_prefix("Total path delay:") {
                path.data_path_delay_ns = parse_leading_number_with_unit(rest);
                if let Some((_, after_logic)) = rest.split_once("logic:") {
                    path.logic_delay_ns = parse_leading_number_with_unit(after_logic);
                }
                if let Some((_, after_route)) = rest.split_once("route:") {
                    path.route_delay_ns = parse_leading_number_with_unit(after_route);
                }
            } else if let Some(rest) = trimmed.strip_prefix("Starting clock:") {
                let value = rest.split_whitespace().next().unwrap_or_default();
                if !value.is_empty() {
                    path.launch_clock = Some(value.to_owned());
                }
            } else if let Some(rest) = trimmed.strip_prefix("Ending clock:") {
                let value = rest.split_whitespace().next().unwrap_or_default();
                if !value.is_empty() {
                    path.capture_clock = Some(value.to_owned());
                }
            } else if let Some(hop) = parse_icecube_hop_line(trimmed) {
                if let Some(fo) = hop.fanout {
                    path.max_fanout = Some(path.max_fanout.map_or(fo, |cur| cur.max(fo)));
                }
                if hop.kind == TimingHopKind::Logic {
                    path.logic_levels = Some(path.logic_levels.unwrap_or(0).saturating_add(1));
                    if let Some(d) = hop.incr_delay_ns {
                        *hop_logic = Some(hop_logic.unwrap_or(0.0) + d);
                    }
                } else if hop.kind == TimingHopKind::Route
                    && let Some(d) = hop.incr_delay_ns
                {
                    *hop_route = Some(hop_route.unwrap_or(0.0) + d);
                }
                path.hops.push(hop);
            }
        }
    }
    flush(&mut current, &mut paths);
    paths
}

fn parse_icecube_hop_line(trimmed: &str) -> Option<TimingHop> {
    // Synplify / sbtimer path rows look like:
    //   reg_a_q[0]  SB_DFF  Q  Out  0.540  0.540  r  -
    //   net_foo     Net     -  -    1.230  1.770  -  3
    let cols: Vec<&str> = trimmed.split_whitespace().collect();
    if cols.len() < 6 {
        return None;
    }
    let cell_type = cols[1];
    let is_net = cell_type.eq_ignore_ascii_case("Net");
    let is_cell = cell_type.starts_with("SB_") || cell_type.starts_with("ICE_");
    if !is_net && !is_cell {
        return None;
    }
    let mut num_idx = None;
    for idx in 2..cols.len().saturating_sub(1) {
        if cols[idx].parse::<f64>().is_ok() && cols[idx + 1].parse::<f64>().is_ok() {
            num_idx = Some(idx);
            break;
        }
    }
    let num_idx = num_idx?;
    let incr = cols[num_idx].parse::<f64>().ok()?;
    let cumul = cols[num_idx + 1].parse::<f64>().ok()?;
    let fanout = is_net
        .then(|| cols.last().and_then(|c| c.parse::<u32>().ok()))
        .flatten();
    Some(TimingHop {
        kind: if is_net {
            TimingHopKind::Route
        } else {
            TimingHopKind::Logic
        },
        cell_type: Some(cell_type.to_owned()),
        resource: cols[0].to_owned(),
        location: None,
        fanout,
        incr_delay_ns: Some(incr),
        cumulative_ns: Some(cumul),
        lucid: None,
    })
}

/// Resolves post-P&R STA critical path endpoints (`source` and `destination`)
/// from Vivado, `nextpnr-ice40` / `nextpnr-himbaechel`, or iCEcube2 back to
/// their original Lucid module, `var`/DFF signal, file path, and byte offset
/// using the translation [`lucid_sv::NameMap`].
pub fn resolve_timing_with_name_map(timing: &mut TimingSummary, name_map: &lucid_sv::NameMap) {
    let Some(path) = timing.worst_path.as_mut() else {
        return;
    };
    if let Some(src) = path.source.as_deref() {
        path.lucid_source = map_timing_endpoint(src, name_map);
    }
    if let Some(dst) = path.destination.as_deref() {
        path.lucid_destination = map_timing_endpoint(dst, name_map);
    }
}

/// Maps a single raw synthesis/P&R net or cell endpoint (e.g.
/// `dp/V_acc/out_reg[15]/C`, `dp.V_acc.out_SB_DFF_Q[7]`, or
/// `top/D_count_q_reg[0]/Q`) back to its original Lucid module and signal via
/// `name_map`.
pub fn map_timing_endpoint(
    raw_path: &str,
    name_map: &lucid_sv::NameMap,
) -> Option<MappedTimingEndpoint> {
    if name_map.modules.is_empty() && name_map.sv_modules.is_empty() {
        return None;
    }
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Split on `/` and `.` (handling Vivado, nextpnr, and iCEcube2 separators),
    // stripping leading Verilog escaped-identifier backslashes.
    let mut segments: Vec<String> = trimmed
        .split(['/', '.'])
        .map(|seg| seg.trim().trim_start_matches('\\').to_owned())
        .filter(|seg| !seg.is_empty())
        .collect();
    if segments.is_empty() {
        return None;
    }

    // Drop trailing primitive pin names (e.g. `/C`, `/D`, `/Q`, `.Q`, `/CE`).
    while segments.len() > 1 && is_primitive_pin(segments.last().map(String::as_str).unwrap_or(""))
    {
        segments.pop();
    }

    let cleaned: Vec<String> = segments
        .iter()
        .map(|seg| strip_synth_suffixes(seg))
        .collect();

    // Try matching from deepest segment upwards so leaf `var` / DFF registers
    // take priority over enclosing module instance names.
    for idx in (0..cleaned.len()).rev() {
        let candidate = cleaned[idx].as_str();
        if candidate.is_empty() || is_internal_calyx_cell(candidate) {
            continue;
        }
        if let Some((module, signal)) =
            find_signal_in_name_map(candidate, &cleaned[..idx], name_map)
        {
            let prefix = format_hierarchy_prefix(&cleaned[..idx], name_map);
            let display = if prefix.is_empty() {
                signal.lucid_name.clone()
            } else {
                format!("{prefix}.{}", signal.lucid_name)
            };
            let has_span = signal.start > 0 || signal.end > 0;
            return Some(MappedTimingEndpoint {
                display,
                module: module.lucid_module.clone(),
                signal: Some(signal.lucid_name.clone()),
                file: (!module.lucid_file.is_empty()).then(|| module.lucid_file.clone()),
                byte_start: has_span.then_some(signal.start),
                byte_end: has_span.then_some(signal.end),
            });
        }
    }

    // Fallback: match a module or monomorphized specialization name so users
    // still see the unmangled module & file instead of `foo__W_16`.
    for idx in (0..cleaned.len()).rev() {
        let candidate = cleaned[idx].as_str();
        if let Some(module) = name_map
            .all_modules()
            .find(|m| m.sv_module == candidate || m.lucid_module == candidate)
        {
            let prefix = format_hierarchy_prefix(&cleaned[..=idx], name_map);
            return Some(MappedTimingEndpoint {
                display: if prefix.is_empty() {
                    module.lucid_module.clone()
                } else {
                    prefix
                },
                module: module.lucid_module.clone(),
                signal: None,
                file: (!module.lucid_file.is_empty()).then(|| module.lucid_file.clone()),
                byte_start: None,
                byte_end: None,
            });
        }
    }

    None
}

fn is_primitive_pin(seg: &str) -> bool {
    matches!(
        seg,
        "C" | "D"
            | "Q"
            | "QN"
            | "CE"
            | "CLK"
            | "R"
            | "S"
            | "CLR"
            | "PRE"
            | "E"
            | "O"
            | "I"
            | "I0"
            | "I1"
            | "I2"
            | "I3"
            | "I4"
            | "I5"
            | "CO"
            | "LO"
            | "P"
            | "A"
            | "B"
            | "DIN"
            | "DOUT"
            | "WDATA"
            | "RDATA"
            | "WE"
            | "EN"
            | "out"
            | "in"
            | "write_en"
    )
}

fn is_internal_calyx_cell(seg: &str) -> bool {
    matches!(seg, "out" | "in" | "u_core" | "fsm" | "std_reg" | "reg")
        || seg.starts_with("SB_")
        || seg.starts_with("ICESTORM_")
        || seg.starts_with("SLICE_")
        || seg.starts_with("FDRE")
        || seg.starts_with("FDSE")
        || seg.starts_with("FDCE")
        || seg.starts_with("LUT")
}

/// Strips synthesis/P&R suffixes (bit indices `[15]`, Yosys `$_DFF_P_`,
/// Vivado `_reg`, nextpnr `_SB_DFF*`, iCEcube2 trailing decorators) from one
/// hierarchy segment while preserving Lucid / Calyx prefixes (`D_`, `V_`, `_c_`).
fn strip_synth_suffixes(seg: &str) -> String {
    let mut s = seg.trim();
    // Strip Yosys/nextpnr `$...` cell-type suffixes (e.g. `cnt_q[0]$_DFF_P_`).
    if let Some((head, _)) = s.split_once('$') {
        s = head;
    }
    // Strip trailing bit/array index brackets (e.g. `out_reg[15]` or `D_cnt_q[3]`).
    while let Some(open) = s.rfind('[') {
        if s.ends_with(']') {
            s = &s[..open];
        } else {
            break;
        }
    }
    // Strip common synthesis FF suffixes.
    for marker in ["_SB_DFF", "_DFF", "_FDRE", "_FDSE", "_FDCE", "_FDPE"] {
        if let Some((head, _)) = s.split_once(marker)
            && !head.is_empty()
        {
            s = head;
        }
    }
    // Strip Vivado `_reg` / `_reg_n_0` / `_reg_repN` suffixes, but NOT combinational
    // LUT suffixes like `_reg_i_1`.
    loop {
        if let Some(head) = s.strip_suffix("_reg") {
            s = head;
        } else if let Some((head, tail)) = s.rsplit_once("_reg_")
            && !head.is_empty()
            && !tail.starts_with("i_")
            && tail.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            s = head;
        } else {
            break;
        }
    }
    s.to_owned()
}

fn find_signal_in_name_map<'a>(
    candidate: &str,
    ancestors: &[String],
    name_map: &'a lucid_sv::NameMap,
) -> Option<(&'a lucid_sv::ModuleName, &'a lucid_sv::SignalName)> {
    // Score modules so if an ancestor explicitly names a module or instance in
    // `name_map`, we prefer signals belonging to that module.
    let mut best: Option<(u8, &'a lucid_sv::ModuleName, &'a lucid_sv::SignalName)> = None;

    for module in name_map.all_modules() {
        let ancestor_bonus: u8 = if ancestors
            .iter()
            .any(|a| a == &module.sv_module || a == &module.lucid_module)
        {
            2
        } else {
            0
        };

        for sig in &module.signals {
            let match_score = signal_match_score(candidate, sig);
            if match_score == 0 {
                continue;
            }
            let total = match_score + ancestor_bonus;
            if best.is_none_or(|(best_score, _, _)| total > best_score) {
                best = Some((total, module, sig));
            }
        }
    }

    best.map(|(_, module, sig)| (module, sig))
}

fn signal_match_score(candidate: &str, sig: &lucid_sv::SignalName) -> u8 {
    // 1. Exact SV signal name match (e.g. `D_count_q`, `_c_V_acc_out`, `out`).
    if candidate == sig.sv_name {
        return 10;
    }
    // 2. Calyx HLS `var` register cell match: `NameMap` records
    //    `sv_name = "_c_V_<name>_out"` (or `_c_<cell>_out`), while Vivado /
    //    nextpnr report the register cell as `V_<name>/out_reg[i]/C` or `V_<name>`.
    if let Some(inner) = sig
        .sv_name
        .strip_prefix("_c_")
        .and_then(|s| s.strip_suffix("_out"))
        && candidate == inner
    {
        return 9;
    }
    // 3. Streaming `hls pipeline` stage / skid buffer registers:
    //    `_main_<out>`, `_skid_<out>`, `_s<N>_<var>`.
    if let Some(rest) = candidate
        .strip_prefix("_main_")
        .or_else(|| candidate.strip_prefix("_skid_"))
        && (rest == sig.sv_name || rest == sig.lucid_name)
    {
        return 8;
    }
    if let Some(rest) = candidate.strip_prefix("_s")
        && let Some((digits, tail)) = rest.split_once('_')
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (tail == sig.sv_name || tail == sig.lucid_name)
    {
        return 7;
    }
    // 4. Calyx `V_<name>` or `_c_V_<name>` without `_out` suffix.
    if let Some(var_name) = candidate
        .strip_prefix("V_")
        .or_else(|| candidate.strip_prefix("_c_V_"))
        && sig.kind == "Var"
        && var_name == sig.lucid_name
    {
        return 8;
    }
    // 5. RTL DFF `D_<name>_q` / `D_<name>_d` when synthesis strips `_q` or keeps base.
    if let Some(base) = sig.sv_name.strip_suffix("_q")
        && candidate == base
    {
        return 6;
    }
    0
}

fn format_hierarchy_prefix(ancestors: &[String], name_map: &lucid_sv::NameMap) -> String {
    let mut parts = Vec::new();
    for seg in ancestors {
        if seg.is_empty() || is_internal_calyx_cell(seg) {
            continue;
        }
        // Unmangle any monomorphized SV module name appearing in the hierarchy.
        if let Some(m) = name_map.all_modules().find(|m| m.sv_module == *seg) {
            parts.push(m.lucid_module.clone());
        } else {
            parts.push(seg.clone());
        }
    }
    parts.join(".")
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
    use super::{
        TimingCheckType, TimingHopKind, TimingReportStage, TimingStatus, parse_icecube_timing,
        parse_nextpnr_report, parse_vivado_clock_interaction, parse_vivado_timing,
        parse_vivado_timing_meta,
    };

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
        assert_eq!(timing.status, TimingStatus::Failed);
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
        assert_eq!(array_timing.status, TimingStatus::Met);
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
            "    WNS(ns)      TNS(ns)  TNS Failing Endpoints  TNS Total Endpoints      WHS(ns)      THS(ns)  THS Failing Endpoints  THS Total Endpoints     WPWS(ns)     TPWS(ns)  TPWS Failing Endpoints  TPWS Total Endpoints\n    -------      -------  ---------------------  -------------------      -------      -------  ---------------------  -------------------     --------     --------  ----------------------  --------------------\n      7.389        0.000                      0                  100        0.150        0.000                      0                  100        4.500        0.000                       0                    50\n\nAll user specified timing constraints are met.\n",
        );
        assert!(tabular.constraints_met);
        assert_eq!(tabular.wns_ns, Some(7.389));
        assert_eq!(tabular.tns_ns, Some(0.0));
        assert_eq!(tabular.whs_ns(), Some(0.150));
        assert_eq!(tabular.wpws_ns(), Some(4.500));
    }

    #[test]
    fn parse_vivado_timing_surfaces_hold_violation_when_setup_passes() {
        let hold_fail = parse_vivado_timing(
            "    WNS(ns)      TNS(ns)  TNS Failing Endpoints  TNS Total Endpoints      WHS(ns)      THS(ns)  THS Failing Endpoints  THS Total Endpoints     WPWS(ns)     TPWS(ns)  TPWS Failing Endpoints  TPWS Total Endpoints\n    -------      -------  ---------------------  -------------------      -------      -------  ---------------------  -------------------     --------     --------  ----------------------  --------------------\n      2.100        0.000                      0                  100       -0.180       -0.420                      3                  100        4.500        0.000                       0                    50\n\nTiming constraints are not met.\n",
        );
        assert!(!hold_fail.constraints_met);
        assert_eq!(hold_fail.status, TimingStatus::Failed);
        assert_eq!(hold_fail.wns_ns, Some(2.1));
        assert_eq!(hold_fail.whs_ns(), Some(-0.18));
        assert_eq!(hold_fail.ths_ns(), Some(-0.42));
        assert_eq!(hold_fail.total_failing_endpoints(), 3);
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
    fn parse_vivado_timing_extracts_multiple_paths_hops_and_check_warnings() {
        let report = "\
| Check Timing
1. checking no_clock (4)
2. checking unconstrained_internal_endpoints (8)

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
                            (rising edge-triggered cell FDRE clocked by clk_0)
  Destination:            acc_reg[31]/D
                            (rising edge-triggered cell FDRE clocked by clk_0)
  Path Type:              Setup (Max at Slow Process Corner)
  Requirement:            10.000ns
  Data Path Delay:        11.050ns  (logic 4.200ns (38.0%)  route 6.850ns (62.0%))
  Logic Levels:           8  (CARRY4=6 LUT3=2)
  Clock Path Skew:        -0.045ns
  Clock Uncertainty:      0.035ns

    Location             Delay type                Incr(ns)  Path(ns)    Netlist Resource(s)
  -------------------------------------------------------------------    -------------------
    SLICE_X12Y45         FDRE (Prop_fdre_C_Q)         0.456     5.210 r  alu_reg[0]/Q
                         net (fo=85, routed)          1.850     7.060    alu_net[0]
    SLICE_X14Y46         LUT3 (Prop_lut3_I0_O)        0.124     7.184 r  acc_i_1/O
  -------------------------------------------------------------------    -------------------
                         arrival time                                    -11.050

Slack (VIOLATED) :        -0.120ns  (required time - arrival time)
  Source:                 a_reg/C
  Destination:            b_reg/D
  Path Type:              Hold (Min at Fast Process Corner)
  Data Path Delay:        0.210ns  (logic 0.140ns (66.7%)  route 0.070ns (33.3%))
";
        let summary = parse_vivado_timing(report);
        assert!(!summary.constraints_met);
        assert_eq!(summary.wns_ns, Some(-1.25));
        assert_eq!(summary.tns_ns, Some(-4.5));
        assert_eq!(summary.failing_endpoints, Some(3));
        assert_eq!(summary.period_ns, Some(10.0));
        assert_eq!(summary.check_warnings.len(), 2);
        assert_eq!(summary.check_warnings[0].kind, "no_clock");
        assert_eq!(summary.check_warnings[0].count, 4);

        let fmax = summary.estimated_fmax_mhz().expect("expected Fmax");
        assert!((fmax - (1000.0 / 11.25)).abs() < 0.01, "got {fmax}");

        assert_eq!(summary.paths.len(), 2);
        let p0 = &summary.paths[0];
        assert_eq!(p0.check_type, TimingCheckType::Setup);
        assert_eq!(p0.launch_clock.as_deref(), Some("clk_0"));
        assert_eq!(p0.capture_clock.as_deref(), Some("clk_0"));
        assert_eq!(p0.logic_delay_ns, Some(4.2));
        assert_eq!(p0.route_delay_ns, Some(6.85));
        assert_eq!(p0.max_fanout, Some(85));
        assert_eq!(p0.hops.len(), 3);
        assert_eq!(p0.hops[0].cell_type.as_deref(), Some("FDRE"));
        assert_eq!(p0.hops[1].kind, TimingHopKind::Route);
        assert_eq!(p0.hops[1].fanout, Some(85));

        let p1 = &summary.paths[1];
        assert_eq!(p1.check_type, TimingCheckType::Hold);
        assert_eq!(p1.slack_ns, Some(-0.12));

        let path = summary.worst_path.expect("expected worst path");
        assert_eq!(path.slack_ns, Some(-1.25));
        assert_eq!(path.source.as_deref(), Some("alu_reg[0]/C"));
        assert_eq!(path.destination.as_deref(), Some("acc_reg[31]/D"));
        assert_eq!(path.data_path_delay_ns, Some(11.05));
        assert_eq!(path.logic_levels, Some(8));
    }

    #[test]
    fn parses_vivado_clock_interaction_and_timing_meta() {
        let ci_text = "\
From Clock   To Clock   WNS(ns)  TNS(ns)  TNS Failing Endpoints  TNS Total Endpoints  WHS(ns)  Inter-Clock Constraints
----------   --------   -------  -------  ---------------------  -------------------  -------  -----------------------
clk_100      clk_mig     -0.450   -2.100                      4                   12       NA  Timed (unsafe)
clk_100      clk_100      1.200    0.000                      0                  100    0.150  Timed
";
        let interactions = parse_vivado_clock_interaction(ci_text);
        assert_eq!(interactions.len(), 2);
        assert_eq!(interactions[0].from_clock, "clk_100");
        assert_eq!(interactions[0].to_clock, "clk_mig");
        assert!(interactions[0].unsafe_cdc);
        assert!(!interactions[1].unsafe_cdc);

        let meta = parse_vivado_timing_meta(
            r#"{"post_route_phys_opt_ran":true,"pre_wns_ns":-0.18,"post_wns_ns":0.04,"closed_timing":true}"#,
        )
        .expect("should parse meta");
        assert!(meta.ran);
        assert!(meta.closed_timing);
        let msg = meta.marginal_warning_message().expect("expected warning");
        assert!(msg.contains("-0.180 ns"));
        assert!(msg.contains("+0.040 ns"));
    }

    #[test]
    fn parse_nextpnr_report_extracts_all_critical_paths_and_hops() {
        let report = r#"{
            "fmax": {
                "clk": {"constraint": 100.0, "achieved": 112.4}
            },
            "critical_paths": [
                {
                    "from": "cnt_q[0]$_DFF_P_.Q",
                    "to": "cnt_q[23]$_DFF_P_.D",
                    "path": [
                        {"type": "logic", "delay": 1.2, "from": {"cell": "cnt_q[0]$_DFF_P_", "loc": [4, 5]}},
                        {"type": "routing", "delay": 2.3, "net": "cnt_net_0"},
                        {"type": "logic", "delay": 0.8, "to": {"cell": "cnt_q[23]$_DFF_P_"}}
                    ]
                },
                {
                    "from": "a_q.Q",
                    "to": "b_q.D",
                    "path": [
                        {"type": "logic", "delay": 0.9},
                        {"type": "routing", "delay": 1.5}
                    ]
                }
            ]
        }"#;
        let (timing, _) = parse_nextpnr_report(report);
        assert!(timing.constraints_met);
        assert!((timing.estimated_fmax_mhz().unwrap() - 112.4).abs() < 0.01);
        assert_eq!(timing.paths.len(), 2);
        assert_eq!(timing.paths[0].hops.len(), 3);
        assert!((timing.paths[0].logic_delay_ns.unwrap() - 2.0).abs() < 0.001);
        assert!((timing.paths[0].route_delay_ns.unwrap() - 2.3).abs() < 0.001);
        assert_eq!(timing.paths[0].hops[0].location.as_deref(), Some("X4Y5"));
        let path = timing.worst_path.expect("expected critical path");
        assert_eq!(path.source.as_deref(), Some("cnt_q[0]$_DFF_P_.Q"));
        assert_eq!(path.destination.as_deref(), Some("cnt_q[23]$_DFF_P_.D"));
        assert!((path.data_path_delay_ns.unwrap() - 4.3).abs() < 0.001);
        assert_eq!(path.logic_levels, Some(2));
    }

    #[test]
    fn parse_icecube_timing_handles_generic_srr_and_sbtimer_reports() {
        let icecube = parse_icecube_timing("Worst Slack : -0.75\nTotal Negative Slack : -2.0");
        assert!(!icecube.constraints_met);
        assert_eq!(icecube.wns_ns, Some(-0.75));
        assert_eq!(icecube.tns_ns, Some(-2.0));

        let srr = "\
Worst slack in design: 2.830

Starting Clock     Frequency     Slack
--------------------------------------
clk_clk            100.0 MHz     2.830

Starting point:                 reg_a_q[0] / Q
Ending point:                   reg_b_q[7] / D
reg_a_q[0]  SB_DFF  Q  Out  0.540  0.540  r  -
net_foo     Net     -  -    1.230  1.770  -  3
";
        let summary = parse_icecube_timing(srr);
        assert!(summary.constraints_met);
        assert_eq!(summary.report_stage, TimingReportStage::PostSynthesis);
        assert_eq!(summary.period_ns, Some(10.0));
        let fmax = summary.estimated_fmax_mhz().expect("expected Fmax");
        assert!((fmax - (1000.0 / 7.17)).abs() < 0.05, "got {fmax}");
        assert_eq!(summary.paths.len(), 1);
        assert_eq!(summary.paths[0].hops.len(), 2);
        assert_eq!(summary.paths[0].hops[1].fanout, Some(3));
        let path = summary.worst_path.expect("expected worst path");
        assert_eq!(path.source.as_deref(), Some("reg_a_q[0]"));
        assert_eq!(path.destination.as_deref(), Some("reg_b_q[7]"));

        let sbtimer = "Timing Analysis Summary\nWorst Slack : -0.40\nStarting point: a_q[0]\nEnding point: b_q[0]\nData Path Delay: 10.40 ns\n";
        let sbt = parse_icecube_timing(sbtimer);
        assert_eq!(sbt.report_stage, TimingReportStage::PostRoute);
        assert!(!sbt.constraints_met);
    }

    #[test]
    fn parse_nextpnr_report_parses_real_clock_event_paths_multi_clock_and_hop_types() {
        let report = r#"{
            "fmax": {
                "clk_fast": {"constraint": 100.0, "achieved": 125.0},
                "clk_slow": {"constraint": 50.0, "achieved": 40.0}
            },
            "critical_paths": [
                {
                    "from": "posedge clk_fast",
                    "to": "posedge clk_fast",
                    "path": [
                        {"type": "clk-to-q", "delay": 0.5, "from": {"cell": "D_fast_q[0]$_DFF_P_", "port": "Q", "loc": [1, 2]}, "to": {"cell": "D_fast_q[0]$_DFF_P_", "port": "Q", "loc": [1, 2]}},
                        {"type": "routing", "delay": 1.2, "net": "fast_net", "from": {"cell": "D_fast_q[0]$_DFF_P_", "port": "Q", "loc": [1, 2]}, "to": {"cell": "D_fast_q[1]$_DFF_P_", "port": "D", "loc": [1, 3]}},
                        {"type": "setup", "delay": 0.3, "from": {"cell": "D_fast_q[1]$_DFF_P_", "port": "D", "loc": [1, 3]}, "to": {"cell": "D_fast_q[1]$_DFF_P_", "port": "D", "loc": [1, 3]}}
                    ]
                },
                {
                    "from": "posedge clk_slow",
                    "to": "posedge clk_slow",
                    "path": [
                        {"type": "clk-to-q", "delay": 0.6, "from": {"cell": "D_slow_q[0]$_DFF_P_", "port": "Q", "loc": [4, 5]}, "to": {"cell": "D_slow_q[0]$_DFF_P_", "port": "Q", "loc": [4, 5]}},
                        {"type": "routing", "delay": 10.0, "net": "slow_net_0", "from": {"cell": "D_slow_q[0]$_DFF_P_", "port": "Q", "loc": [4, 5]}, "to": {"cell": "lut_add", "port": "I0", "loc": [8, 9]}},
                        {"type": "logic", "delay": 1.4, "from": {"cell": "lut_add", "port": "I0", "loc": [8, 9]}, "to": {"cell": "lut_add", "port": "O", "loc": [8, 9]}},
                        {"type": "routing", "delay": 12.6, "net": "slow_net_1", "from": {"cell": "lut_add", "port": "O", "loc": [8, 9]}, "to": {"cell": "D_slow_q[7]$_DFF_P_", "port": "D", "loc": [10, 11]}},
                        {"type": "setup", "delay": 0.4, "from": {"cell": "D_slow_q[7]$_DFF_P_", "port": "D", "loc": [10, 11]}, "to": {"cell": "D_slow_q[7]$_DFF_P_", "port": "D", "loc": [10, 11]}}
                    ]
                },
                {
                    "from": "posedge clk_fast",
                    "to": "negedge clk_slow",
                    "path": [
                        {"type": "clk-to-q", "delay": 0.5, "from": {"cell": "D_cdc_src_q$_DFF_P_", "port": "Q", "loc": [2, 2]}, "to": {"cell": "D_cdc_src_q$_DFF_P_", "port": "Q", "loc": [2, 2]}},
                        {"type": "routing", "delay": 3.0, "net": "cdc_net", "from": {"cell": "D_cdc_src_q$_DFF_P_", "port": "Q", "loc": [2, 2]}, "to": {"cell": "D_cdc_dst_q$_DFF_N_", "port": "D", "loc": [3, 3]}}
                    ]
                }
            ]
        }"#;

        let (timing, _) = parse_nextpnr_report(report);
        assert!(!timing.constraints_met);
        assert_eq!(timing.paths.len(), 3);

        // Worst path must be clk_slow (-5.0 ns), with real cell endpoints rather than "posedge clk_slow".
        let worst = &timing.paths[0];
        assert_eq!(worst.index, 1);
        assert_eq!(worst.launch_clock.as_deref(), Some("clk_slow"));
        assert_eq!(worst.capture_clock.as_deref(), Some("clk_slow"));
        assert_eq!(worst.source, "D_slow_q[0]$_DFF_P_.Q");
        assert_eq!(worst.destination, "D_slow_q[7]$_DFF_P_.D");
        assert!((worst.slack_ns.unwrap() - (-5.0)).abs() < 0.001);
        assert_eq!(worst.requirement_ns, Some(20.0));
        assert_eq!(worst.logic_levels, Some(1));
        assert!((worst.logic_delay_ns.unwrap() - 2.4).abs() < 0.001);
        assert!((worst.route_delay_ns.unwrap() - 22.6).abs() < 0.001);
        assert!(
            (worst.logic_percent().unwrap() + worst.route_percent().unwrap() - 100.0).abs() < 0.01
        );
        assert!(
            worst
                .hops
                .iter()
                .all(|hop| hop.kind != TimingHopKind::Unknown)
        );

        let fast = timing
            .paths
            .iter()
            .find(|p| {
                p.launch_clock.as_deref() == Some("clk_fast")
                    && p.capture_clock.as_deref() == Some("clk_fast")
            })
            .expect("expected clk_fast path");
        assert!((fast.slack_ns.unwrap() - 2.0).abs() < 0.001);
        assert_eq!(fast.requirement_ns, Some(10.0));
        assert_eq!(fast.source, "D_fast_q[0]$_DFF_P_.Q");
        assert_eq!(fast.destination, "D_fast_q[1]$_DFF_P_.D");

        let cdc = timing
            .paths
            .iter()
            .find(|p| p.launch_clock != p.capture_clock)
            .expect("expected cross-clock path");
        assert_eq!(cdc.launch_clock.as_deref(), Some("clk_fast"));
        assert_eq!(cdc.capture_clock.as_deref(), Some("clk_slow"));
        assert_eq!(cdc.source, "D_cdc_src_q$_DFF_P_.Q");
        assert_eq!(cdc.destination, "D_cdc_dst_q$_DFF_N_.D");
    }

    #[test]
    fn parse_unconstrained_combinational_designs_stay_unknown_and_not_failed() {
        let nextpnr_comb = r#"{
            "fmax": {},
            "critical_paths": [
                {
                    "from": "<async>",
                    "to": "<async>",
                    "path": [
                        {"type": "source", "delay": 0.0, "from": {"cell": "btn_ibuf", "port": "O", "loc": [0, 1]}, "to": {"cell": "btn_ibuf", "port": "O", "loc": [0, 1]}},
                        {"type": "routing", "delay": 1.8, "net": "btn_c", "from": {"cell": "btn_ibuf", "port": "O", "loc": [0, 1]}, "to": {"cell": "led_obuf", "port": "I", "loc": [0, 2]}}
                    ]
                }
            ]
        }"#;
        let (comb_timing, _) = parse_nextpnr_report(nextpnr_comb);
        assert_eq!(comb_timing.status, TimingStatus::Unknown);
        assert!(!comb_timing.is_failed());
        assert_eq!(comb_timing.paths[0].launch_clock, None);
        assert_eq!(comb_timing.paths[0].source, "btn_ibuf.O");
        assert_eq!(comb_timing.paths[0].destination, "led_obuf.I");

        let vivado_unconstrained = "\
    WNS(ns)      TNS(ns)  TNS Failing Endpoints  TNS Total Endpoints      WHS(ns)      THS(ns)  THS Failing Endpoints  THS Total Endpoints     WPWS(ns)     TPWS(ns)  TPWS Failing Endpoints  TPWS Total Endpoints
    -------      -------  ---------------------  -------------------      -------      -------  ---------------------  -------------------     --------     --------  ----------------------  --------------------
         NA           NA                      0                    0           NA           NA                      0                    0           NA           NA                       0                    0

There are no user specified timing constraints.
";
        let vivado_comb = parse_vivado_timing(vivado_unconstrained);
        assert_eq!(vivado_comb.status, TimingStatus::Unknown);
        assert!(!vivado_comb.is_failed());
    }

    #[test]
    fn parse_vivado_paths_skips_clock_tree_sections_in_full_clock_reports() {
        let report = "\
Slack (VIOLATED) :        -0.850ns  (required time - arrival time)
  Source:                 alu/D_acc_q_reg[0]/C
                            (rising edge-triggered cell FDRE clocked by clk_0  {rise@0.000ns fall@5.000ns period=10.000ns})
  Destination:            alu/D_res_q_reg[31]/D
                            (rising edge-triggered cell FDRE clocked by clk_0  {rise@0.000ns fall@5.000ns period=10.000ns})
  Path Group:             clk_0
  Path Type:              Setup (Max at Slow Process Corner)
  Requirement:            10.000ns  (clk_0 rise@10.000ns - clk_0 rise@0.000ns)
  Data Path Delay:        10.750ns  (logic 4.100ns (38.1%)  route 6.650ns (61.9%))
  Logic Levels:           6  (CARRY4=5 LUT6=1)

    Location             Delay type                Incr(ns)  Path(ns)    Netlist Resource(s)
  -------------------------------------------------------------------    -------------------
                         (clock clk_0 rise edge)      0.000     0.000 r  
    N14                                               0.000     0.000 r  clk (IN)
                         net (fo=0)                   0.000     0.000    clk
    N14                  IBUF (Prop_ibuf_I_O)         1.440     1.440 r  clk_IBUF_inst/O
                         net (fo=1, routed)           1.972     3.412    clk_IBUF
    BUFGCTRL_X0Y0        BUFG (Prop_bufg_I_O)         0.096     3.508 r  clk_IBUF_BUFG_inst/O
                         net (fo=512, routed)         1.610     5.118    clk_IBUF_BUFG
    SLICE_X12Y45         FDRE                                         r  alu/D_acc_q_reg[0]/C
  -------------------------------------------------------------------    -------------------
    SLICE_X12Y45         FDRE (Prop_fdre_C_Q)         0.456     5.574 r  alu/D_acc_q_reg[0]/Q
                         net (fo=12, routed)          1.850     7.424    alu/D_acc_q[0]
    SLICE_X13Y45         CARRY4 (Prop_carry4_CI_CO[3]) 0.114    7.538 r  alu/add_carry_0/CO[3]
    SLICE_X13Y46         CARRY4 (Prop_carry4_CI_CO[3]) 0.114    7.652 r  alu/add_carry_1/CO[3]
    SLICE_X13Y47         CARRY4 (Prop_carry4_CI_CO[3]) 0.114    7.766 r  alu/add_carry_2/CO[3]
    SLICE_X13Y48         CARRY4 (Prop_carry4_CI_CO[3]) 0.114    7.880 r  alu/add_carry_3/CO[3]
    SLICE_X13Y49         CARRY4 (Prop_carry4_CI_O[3]) 0.220     8.100 r  alu/add_carry_4/O[3]
                         net (fo=2, routed)           4.800    12.900    alu/sum_net[31]
    SLICE_X14Y49         LUT6 (Prop_lut6_I0_O)        0.124    13.024 r  alu/D_res_d[31]_i_1/O
    SLICE_X14Y49         FDRE                                         r  alu/D_res_q_reg[31]/D
  -------------------------------------------------------------------    -------------------

                         (clock clk_0 rise edge)     10.000    10.000 r  
    N14                                               0.000    10.000 r  clk (IN)
                         net (fo=512, routed)         1.500    14.900    clk_IBUF_BUFG
  -------------------------------------------------------------------    -------------------
                         required time                         14.800    
                         arrival time                         -15.650    
  -------------------------------------------------------------------    -------------------
                         slack                                 -0.850    
";
        let summary = parse_vivado_timing(report);
        assert_eq!(summary.paths.len(), 1);
        let p = &summary.paths[0];
        assert_eq!(p.hops.len(), 9, "got hops: {:#?}", p.hops);
        assert_eq!(p.hops[0].cell_type.as_deref(), Some("FDRE"));
        assert_eq!(p.max_fanout, Some(12));
        assert!(
            !p.hops.iter().any(|h| h.resource.contains("clk_IBUF_BUFG")),
            "clock tree hops should not pollute data path breakdown"
        );
    }

    #[test]
    fn parse_vivado_clock_interaction_handles_fixed_width_columns_with_clock_edges() {
        let ci_text = "\
From Clock    To Clock      Clock Edges    WNS(ns)  TNS(ns)  Failing Endpoints  Total Endpoints  WNS Path Requirement(ns)  Clock Pair Classification  Inter-Clock Constraints
----------    --------      -----------    -------  -------  -----------------  ---------------  ------------------------  -------------------------  -----------------------
clk_100       clk_mig       rise - rise     -0.450   -2.100                  4               12                     2.500  No Common Clock            Timed (unsafe)
clk_100       clk_100       rise - rise      1.200    0.000                  0              100                    10.000  Clean                      Timed
";
        let interactions = parse_vivado_clock_interaction(ci_text);
        assert_eq!(interactions.len(), 2);
        assert_eq!(interactions[0].from_clock, "clk_100");
        assert_eq!(interactions[0].to_clock, "clk_mig");
        assert_eq!(interactions[0].wns_ns, Some(-0.45));
        assert_eq!(interactions[0].tns_ns, Some(-2.1));
        assert_eq!(interactions[0].failing_endpoints, Some(4));
        assert_eq!(interactions[0].total_endpoints, Some(12));
        assert_eq!(interactions[0].path_requirement_ns, Some(2.5));
        assert_eq!(interactions[0].inter_clock_constraints, "Timed (unsafe)");
        assert!(interactions[0].unsafe_cdc);

        assert_eq!(interactions[1].wns_ns, Some(1.2));
        assert_eq!(interactions[1].path_requirement_ns, Some(10.0));
        assert_eq!(interactions[1].inter_clock_constraints, "Timed");
        assert!(!interactions[1].unsafe_cdc);

        // Also ensure a WHS(ns) column is NOT misparsed into path_requirement_ns.
        let with_whs = "\
From Clock   To Clock   WNS(ns)  TNS(ns)  TNS Failing Endpoints  TNS Total Endpoints  WHS(ns)  Inter-Clock Constraints
----------   --------   -------  -------  ---------------------  -------------------  -------  -----------------------
clk_100      clk_100      1.200    0.000                      0                  100    0.150  Timed
";
        let parsed_whs = parse_vivado_clock_interaction(with_whs);
        assert_eq!(parsed_whs[0].path_requirement_ns, None);
    }

    #[test]
    fn parse_icecube_timing_handles_requested_frequency_synplify_headers_and_delay_totals() {
        // "Requested Frequency" must not be mistaken for achieved Fmax via substring "Frequency".
        let failing_sbtimer = "\
Timing Analysis Summary
Requested Frequency : 100.0 MHz
Worst Slack : -2.50 ns
";
        let sbt = parse_icecube_timing(failing_sbtimer);
        assert!(!sbt.constraints_met);
        assert_eq!(sbt.period_ns, Some(10.0));
        let fmax = sbt.estimated_fmax_mhz().expect("expected estimated fmax");
        assert!((fmax - 80.0).abs() < 0.05, "expected 80.0 MHz, got {fmax}");

        // Real two-line Synplify Performance Summary table with trailing Clock Type ("inferred")
        // and Total path delay header combined with hop rows.
        let synplify_srr = "\
Performance Summary
*******************
Starting                                         Requested     Estimated     Requested     Estimated                Clock
Clock              Frequency                     Frequency     Frequency     Period        Period        Slack      Type
----------------------------------------------------------------------------------------------------------------------------
alchitry_top|clk   100.0 MHz                     100.0 MHz     85.0 MHz      10.000        11.765        -1.765     inferred

Path information for path number 1:
Starting point:   D_a_q[0] / Q
Ending point:     D_b_q[7] / D
Total path delay: 5.000 ns (logic: 2.000 ns, route: 3.000 ns)
D_a_q[0]    SB_DFF   Q   Out   0.540   0.540   r   -
net_high    Net      -   -     3.000   3.540   -   40
lut_1       SB_LUT4  I0  In    1.460   5.000   r   -
";
        let syn = parse_icecube_timing(synplify_srr);
        assert!(!syn.constraints_met);
        assert_eq!(syn.clocks.len(), 1);
        assert_eq!(syn.clocks[0].wns_ns, Some(-1.765));
        assert_eq!(syn.wns_ns, Some(-1.765));
        assert_eq!(syn.paths.len(), 1);
        assert_eq!(syn.paths[0].logic_delay_ns, Some(2.0));
        assert_eq!(syn.paths[0].route_delay_ns, Some(3.0));
        assert_eq!(syn.paths[0].max_fanout, Some(40));
    }

    #[test]
    fn resolves_vivado_nextpnr_and_icecube_hls_paths_via_name_map() {
        let name_map = lucid_sv::NameMap {
            modules: vec![
                lucid_sv::ModuleName {
                    lucid_module: "dot_product".to_owned(),
                    lucid_file: "source/dot_product.luc".to_owned(),
                    sv_module: "dot_product__LEN_64".to_owned(),
                    sv_file: "dot_product__LEN_64.sv".to_owned(),
                    signals: vec![
                        lucid_sv::SignalName {
                            lucid_name: "acc".to_owned(),
                            sv_name: "_c_V_acc_out".to_owned(),
                            kind: "Var".to_owned(),
                            start: 140,
                            end: 143,
                            shape: None,
                            dims: Vec::new(),
                            signed: false,
                        },
                        lucid_sv::SignalName {
                            lucid_name: "prod".to_owned(),
                            sv_name: "_c_V_prod_out".to_owned(),
                            kind: "Var".to_owned(),
                            start: 175,
                            end: 179,
                            shape: None,
                            dims: Vec::new(),
                            signed: false,
                        },
                    ],
                    instances: Vec::new(),
                    timing_constraints: Vec::new(),
                },
                lucid_sv::ModuleName {
                    lucid_module: "mac_pipe".to_owned(),
                    lucid_file: "source/mac_pipe.luc".to_owned(),
                    sv_module: "mac_pipe".to_owned(),
                    sv_file: "mac_pipe.sv".to_owned(),
                    signals: vec![lucid_sv::SignalName {
                        lucid_name: "y".to_owned(),
                        sv_name: "y".to_owned(),
                        kind: "Output".to_owned(),
                        start: 88,
                        end: 89,
                        shape: None,
                        dims: Vec::new(),
                        signed: false,
                    }],
                    instances: Vec::new(),
                    timing_constraints: Vec::new(),
                },
            ],
            sv_modules: Vec::new(),
        };

        // 1. Vivado hierarchical HLS register path (`dp/V_prod/out_reg[15]/C` -> `dp/V_acc/out_reg[31]/D`)
        let vivado_report = "\
Slack (VIOLATED) :        -0.420ns
  Source:                 dp/V_prod/out_reg[15]/C
  Destination:            dp/V_acc/out_reg[31]/D
  Data Path Delay:        10.420ns
  Logic Levels:           6
";
        let mut vivado_timing = parse_vivado_timing(vivado_report);
        super::resolve_timing_with_name_map(&mut vivado_timing, &name_map);
        let vpath = vivado_timing.worst_path.unwrap();
        let vsrc = vpath.lucid_source.expect("mapped vivado source");
        assert_eq!(vsrc.display, "dp.prod");
        assert_eq!(vsrc.module, "dot_product");
        assert_eq!(vsrc.signal.as_deref(), Some("prod"));
        assert_eq!(vsrc.file.as_deref(), Some("source/dot_product.luc"));
        assert_eq!(vsrc.byte_start, Some(175));
        let vdst = vpath.lucid_destination.expect("mapped vivado destination");
        assert_eq!(vdst.display, "dp.acc");
        assert_eq!(vdst.byte_start, Some(140));

        // 2. nextpnr-ice40 path with monomorphized module name and `_SB_DFF` suffix
        let nextpnr_src =
            super::map_timing_endpoint("dot_product__LEN_64.V_acc.out_SB_DFF_Q[15]", &name_map)
                .expect("mapped nextpnr endpoint");
        assert_eq!(nextpnr_src.display, "dot_product.acc");
        assert_eq!(nextpnr_src.module, "dot_product");
        assert_eq!(nextpnr_src.signal.as_deref(), Some("acc"));

        // 3. Streaming `hls pipeline` skid-buffer register endpoint (`pipe/_skid_y_reg[31]/C`)
        let skid_ep = super::map_timing_endpoint("pipe/_skid_y_reg[31]/C", &name_map)
            .expect("mapped skid buffer endpoint");
        assert_eq!(skid_ep.display, "pipe.y");
        assert_eq!(skid_ep.module, "mac_pipe");
        assert_eq!(skid_ep.signal.as_deref(), Some("y"));
        assert_eq!(skid_ep.byte_start, Some(88));
    }
}
