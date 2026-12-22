#[derive(Clone, Debug, PartialEq)]
pub struct ResourceUsage {
    pub name: String,
    pub used: f64,
    pub available: Option<f64>,
}

impl ResourceUsage {
    pub fn percent(&self) -> Option<f64> {
        self.available
            .filter(|available| *available > 0.0)
            .map(|available| self.used / available * 100.0)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UtilizationSummary {
    pub resources: Vec<ResourceUsage>,
}

pub fn parse_vivado_utilization(text: &str) -> UtilizationSummary {
    let mut summary = UtilizationSummary::default();
    let lines = text.lines().collect::<Vec<_>>();
    let mut index = 0;
    while index < lines.len() {
        let columns = lines[index].split('|').map(str::trim).collect::<Vec<_>>();
        let (Some(site_type), Some(used), Some(available)) = (
            column_index(&columns, "Site Type"),
            column_index(&columns, "Used"),
            column_index(&columns, "Available"),
        ) else {
            index += 1;
            continue;
        };
        let end = columns.len().saturating_sub(1);
        if site_type >= end || used >= end || available >= end {
            index += 1;
            continue;
        }
        index += 1;
        while index < lines.len()
            && (lines[index].contains('|') || lines[index].trim_start().starts_with('+'))
        {
            let row = lines[index].split('|').map(str::trim).collect::<Vec<_>>();
            if row.len() > end
                && let Some(name) = vivado_resource_name(row[site_type])
                && let Some(used) = parse_number(row[used])
            {
                push_first(
                    &mut summary,
                    ResourceUsage {
                        name: name.to_owned(),
                        used,
                        available: parse_number(row[available]),
                    },
                );
            }
            index += 1;
        }
    }
    summary
}

pub fn parse_icecube_utilization(text: &str) -> UtilizationSummary {
    let lines = text.lines().collect::<Vec<_>>();
    let mut summary = UtilizationSummary::default();
    let mut logic_cells = None;

    if let Some(start) = lines
        .iter()
        .rposition(|line| line.contains("Final Design Statistics"))
    {
        for line in &lines[start + 1..] {
            if line.contains("Device Utilization Summary") {
                break;
            }
            if let Some(value) = number_after(line, "Number of LUTs") {
                push_first(
                    &mut summary,
                    ResourceUsage {
                        name: "LUT".to_owned(),
                        used: value,
                        available: None,
                    },
                );
            }
            if let Some(value) = number_after(line, "Number of DFFs") {
                push_first(
                    &mut summary,
                    ResourceUsage {
                        name: "FF".to_owned(),
                        used: value,
                        available: None,
                    },
                );
            }
            if line.trim_start().starts_with("LogicCells") {
                logic_cells = line
                    .split_once(':')
                    .and_then(|(_, value)| parse_number(value));
            }
        }
    }

    if let Some(start) = lines
        .iter()
        .rposition(|line| line.contains("Device Utilization Summary"))
    {
        for line in &lines[start + 1..] {
            let Some((label, value)) = line.split_once(':') else {
                continue;
            };
            let Some(name) = icecube_resource_name(label.trim()) else {
                continue;
            };
            if let Some((used, available)) = parse_ratio(value) {
                push_first(
                    &mut summary,
                    ResourceUsage {
                        name: name.to_owned(),
                        used,
                        available: Some(available),
                    },
                );
            }
        }
    }

    if let Some(available) = logic_cells {
        for resource in &mut summary.resources {
            if matches!(resource.name.as_str(), "LUT" | "FF") && resource.available.is_none() {
                resource.available = Some(available);
            }
        }
    }
    summary
}

fn column_index(columns: &[&str], name: &str) -> Option<usize> {
    columns
        .iter()
        .position(|column| column.eq_ignore_ascii_case(name))
}

fn vivado_resource_name(name: &str) -> Option<&'static str> {
    let name = name.trim().trim_end_matches('*').trim();
    if name.eq_ignore_ascii_case("Slice LUTs") {
        Some("LUT")
    } else if name.eq_ignore_ascii_case("Slice Registers") {
        Some("FF")
    } else if name.eq_ignore_ascii_case("Block RAM Tile") {
        Some("BRAM")
    } else if name.eq_ignore_ascii_case("DSPs") {
        Some("DSP")
    } else if name.eq_ignore_ascii_case("Bonded IOB") {
        Some("IO")
    } else if name.eq_ignore_ascii_case("BUFGCTRL") {
        Some("BUFG")
    } else if name.eq_ignore_ascii_case("MMCME2_ADV") {
        Some("MMCM")
    } else if name.eq_ignore_ascii_case("PLLE2_ADV") {
        Some("PLL")
    } else {
        None
    }
}

fn icecube_resource_name(name: &str) -> Option<&'static str> {
    if name.eq_ignore_ascii_case("LogicCells") {
        Some("Logic Cells")
    } else if name.eq_ignore_ascii_case("PLBs") {
        Some("PLBs")
    } else if name.eq_ignore_ascii_case("BRAMs") {
        Some("BRAM")
    } else if name.eq_ignore_ascii_case("IOs") || name.eq_ignore_ascii_case("IOs and GBIOs") {
        Some("IO")
    } else if name.eq_ignore_ascii_case("GBIOs") {
        Some("GBIO")
    } else if name.eq_ignore_ascii_case("PLLs") {
        Some("PLL")
    } else {
        None
    }
}

fn number_after(line: &str, label: &str) -> Option<f64> {
    let (_, value) = line.split_once(label)?;
    parse_number(value)
}

fn parse_number(value: &str) -> Option<f64> {
    let token = value
        .trim()
        .trim_start_matches(':')
        .split_whitespace()
        .next()?
        .trim_end_matches(',');
    let token = token.replace(',', "");
    token.parse().ok()
}

fn parse_ratio(value: &str) -> Option<(f64, f64)> {
    let (used, available) = value.split_once('/')?;
    Some((parse_number(used)?, parse_number(available)?))
}

fn push_first(summary: &mut UtilizationSummary, resource: ResourceUsage) {
    if !summary
        .resources
        .iter()
        .any(|existing| existing.name == resource.name)
    {
        summary.resources.push(resource);
    }
}

#[cfg(test)]
mod tests {
    use super::{ResourceUsage, parse_icecube_utilization, parse_number, parse_vivado_utilization};

    #[test]
    fn resource_usage_percent_returns_none_for_missing_or_nonpositive_available() {
        let none = ResourceUsage {
            name: "LUT".to_owned(),
            used: 10.0,
            available: None,
        };
        let zero = ResourceUsage {
            name: "LUT".to_owned(),
            used: 10.0,
            available: Some(0.0),
        };
        let negative = ResourceUsage {
            name: "LUT".to_owned(),
            used: 10.0,
            available: Some(-1.0),
        };
        assert_eq!(none.percent(), None);
        assert_eq!(zero.percent(), None);
        assert_eq!(negative.percent(), None);
    }

    #[test]
    fn parse_number_strips_thousands_commas() {
        assert_eq!(parse_number("1,234"), Some(1234.0));
        assert_eq!(parse_number(": 20,800,"), Some(20800.0));
        assert_eq!(parse_number("N/A"), None);
    }

    #[test]
    fn parses_vivado_utilization_tables_with_optional_columns() {
        let report = "\
| Site Type | Used | Fixed | Prohibited | Available | Util% |
| Slice LUTs* | 26 | 0 | 0 | 20800 | 0.12 |
| Slice Registers | 18 | 0 | 0 | 41600 | 0.04 |
| Block RAM Tile | 1.5 | 0 | 0 | 50 | 3.00 |
| DSPs | 2 | 0 | 0 | 90 | 2.22 |
| Bonded IOB | 9 | 0 | 0 | 210 | 4.29 |
| BUFGCTRL | 1 | 0 | 0 | 32 | 3.13 |
| MMCME2_ADV | 1 | 0 | 0 | 5 | 20.00 |
| PLLE2_ADV | 0 | 0 | 0 | 5 | 0.00 |

| Site Type | Used | Available | Util% |
| Slice LUTs | 999 | 0 | N/A |
";
        let summary = parse_vivado_utilization(report);

        assert_eq!(summary.resources.len(), 8);
        assert_eq!(summary.resources[0].name, "LUT");
        assert_eq!(summary.resources[0].used, 26.0);
        assert_eq!(summary.resources[0].available, Some(20800.0));
        assert!((summary.resources[0].percent().unwrap() - 0.125).abs() < 0.001);
        assert_eq!(summary.resources[2].name, "BRAM");
        assert_eq!(summary.resources[2].used, 1.5);
        assert_eq!(summary.resources[2].percent(), Some(3.0));
        assert_eq!(summary.resources[7].name, "PLL");
    }

    #[test]
    fn parses_vivado_utilization_tables_with_separator_lines() {
        let report = "\
+----------------------+--------+-----------+--------+
| Site Type            | Used   | Available | Util%  |
+----------------------+--------+-----------+--------+
| Slice LUTs*          | 26     | 20800     | 0.12   |
| Slice Registers      | 18     | 41600     | 0.04   |
+----------------------+--------+-----------+--------+
";
        let summary = parse_vivado_utilization(report);

        assert_eq!(summary.resources.len(), 2);
        assert_eq!(summary.resources[0].name, "LUT");
        assert_eq!(summary.resources[0].used, 26.0);
        assert_eq!(summary.resources[0].available, Some(20800.0));
        assert_eq!(summary.resources[1].name, "FF");
    }

    #[test]
    fn parses_vivado_utilization_handles_malformed_rows_and_na_values() {
        let report = "\
| Site Type | Used | Available | Util% |
| Slice LUTs | 1,024 | N/A | N/A |
| Slice Registers | N/A | 41600 | N/A |
| short row
";
        let summary = parse_vivado_utilization(report);
        assert_eq!(summary.resources.len(), 1);
        assert_eq!(summary.resources[0].name, "LUT");
        assert_eq!(summary.resources[0].used, 1024.0);
        assert_eq!(summary.resources[0].available, None);
    }

    #[test]
    fn parses_last_icecube_statistics_and_device_summary() {
        let log = "\
Final Design Statistics
Number of LUTs: 3
Number of DFFs: 2
LogicCells: 8
Device Utilization Summary
LogicCells: 3/8 (37%)

Final Design Statistics
Number of LUTs: 12
Number of DFFs: 7
LogicCells: 32
Device Utilization Summary
LogicCells: 12/32 (37%)
PLBs: 4/8 (50%)
BRAMs: 1/2 (50%)
IOs and GBIOs: 9/20 (45%)
PLLs: 0/1 (0%)
";
        let summary = parse_icecube_utilization(log);
        let resource = |name| {
            summary
                .resources
                .iter()
                .find(|resource| resource.name == name)
        };

        assert_eq!(resource("LUT").unwrap().used, 12.0);
        assert_eq!(resource("LUT").unwrap().available, Some(32.0));
        assert_eq!(resource("FF").unwrap().used, 7.0);
        assert_eq!(resource("Logic Cells").unwrap().used, 12.0);
        assert_eq!(resource("PLBs").unwrap().available, Some(8.0));
        assert_eq!(resource("BRAM").unwrap().used, 1.0);
        assert_eq!(resource("IO").unwrap().used, 9.0);
        assert_eq!(resource("PLL").unwrap().used, 0.0);
    }

    #[test]
    fn parses_icecube_separate_ios_gbios_and_handles_missing_sections() {
        assert!(
            parse_icecube_utilization("unrelated log\n")
                .resources
                .is_empty()
        );

        let log = "\
Device Utilization Summary
IOs: 5/96 (5%)
GBIOs: 2/8 (25%)
Unknown: 1/1
";
        let summary = parse_icecube_utilization(log);
        assert_eq!(summary.resources.len(), 2);
        assert_eq!(summary.resources[0].name, "IO");
        assert_eq!(summary.resources[0].used, 5.0);
        assert_eq!(summary.resources[0].available, Some(96.0));
        assert_eq!(summary.resources[1].name, "GBIO");
        assert_eq!(summary.resources[1].used, 2.0);
        assert_eq!(summary.resources[1].available, Some(8.0));
    }
}
