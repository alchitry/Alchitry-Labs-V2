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
    use super::{parse_icecube_timing, parse_vivado_timing};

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
