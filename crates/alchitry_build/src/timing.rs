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
    let wns = number_after(text, "WNS(ns)");
    let tns = number_after(text, "TNS(ns)");
    TimingSummary {
        constraints_met: wns.is_some_and(|value| value >= 0.0)
            && tns.is_some_and(|value| value >= 0.0),
        wns_ns: wns,
        tns_ns: tns,
        clocks: Vec::new(),
    }
}

pub fn parse_icecube_timing(text: &str) -> TimingSummary {
    let wns = number_after(text, "Worst Slack").or_else(|| number_after(text, "Slack"));
    let tns = number_after(text, "Total Negative Slack");
    TimingSummary {
        constraints_met: wns.is_some_and(|value| value >= 0.0)
            && tns.is_none_or(|value| value >= 0.0),
        wns_ns: wns,
        tns_ns: tns,
        clocks: Vec::new(),
    }
}

fn number_after(text: &str, label: &str) -> Option<f64> {
    let position = text.find(label)? + label.len();
    text[position..]
        .split(|character: char| {
            !(character.is_ascii_digit() || matches!(character, '.' | '-' | '+'))
        })
        .find(|token| !token.is_empty())?
        .parse()
        .ok()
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
    }
}
