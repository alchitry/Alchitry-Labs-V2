use std::collections::{BTreeMap, BTreeSet};

use acf_syntax::{ast::AstNode, parse};
use alchitry_build::TimingSummary;
use alchitry_project::constraints::{ClockGroupKind, ConstraintSet, PortDirection, TopPorts};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClockRelationState {
    Timed,
    Asynchronous,
    Exclusive,
}

impl ClockRelationState {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Timed => "Timed",
            Self::Asynchronous => "Asynchronous",
            Self::Exclusive => "Exclusive",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ClockPairEntry {
    pub(crate) clock_a: String,
    pub(crate) clock_b: String,
    pub(crate) state: ClockRelationState,
    pub(crate) interaction_wns_ns: Option<f64>,
    pub(crate) unsafe_cdc: bool,
    /// `true` when this pair interacts in the timing report, is configured in ACF,
    /// connects two user ACF clocks, or the design has at most 6 total clocks.
    pub(crate) is_relevant: bool,
}

/// Normalizes a Vivado/SDC clock name (e.g. `clk_ft_clk`) to its ACF port name (`ft_clk`)
/// when `known_acf_clocks` contains that port.
pub(crate) fn normalize_clock_name(raw: &str, known_acf_clocks: &BTreeSet<String>) -> String {
    let trimmed = raw.trim();
    if known_acf_clocks.contains(trimmed) {
        return trimmed.to_owned();
    }
    if let Some(stripped) = trimmed.strip_prefix("clk_")
        && known_acf_clocks.contains(stripped)
    {
        return stripped.to_owned();
    }
    trimmed.to_owned()
}

fn clocks_match(a: &str, b: &str) -> bool {
    a == b
        || a.strip_prefix("clk_").is_some_and(|s| s == b)
        || b.strip_prefix("clk_").is_some_and(|s| s == a)
}

/// Collects all unique clock pairs across the project's ACF `FREQUENCY(...)` pins and the
/// latest build's `TimingSummary`, annotated with their current relationship in `constraints`.
pub(crate) fn collect_clock_pairs(
    constraints: Option<&ConstraintSet>,
    timing: Option<&TimingSummary>,
) -> Vec<ClockPairEntry> {
    let mut acf_clocks = BTreeSet::new();
    let mut ordered_clocks = Vec::new();
    let mut seen = BTreeSet::new();

    if let Some(set) = constraints {
        for pin in &set.pins {
            if pin.attributes.frequency_hz.is_some() {
                let name = pin.port.to_string();
                acf_clocks.insert(name.clone());
                if seen.insert(name.clone()) {
                    ordered_clocks.push(name);
                }
            }
        }
        for group in &set.clock_groups {
            for bucket in &group.groups {
                for clk in bucket {
                    let norm = normalize_clock_name(clk, &acf_clocks);
                    if seen.insert(norm.clone()) {
                        ordered_clocks.push(norm);
                    }
                }
            }
        }
    }

    if let Some(summary) = timing {
        for clk in &summary.clocks {
            let norm = normalize_clock_name(&clk.name, &acf_clocks);
            if !norm.is_empty() && seen.insert(norm.clone()) {
                ordered_clocks.push(norm);
            }
        }
        for ci in &summary.clock_interactions {
            for raw in [&ci.from_clock, &ci.to_clock] {
                let norm = normalize_clock_name(raw, &acf_clocks);
                if !norm.is_empty() && seen.insert(norm.clone()) {
                    ordered_clocks.push(norm);
                }
            }
        }
    }

    // Index worst interaction metrics per unordered clock pair (from both the clock interaction
    // matrix and any captured cross-clock timing paths).
    let mut interactions: BTreeMap<(String, String), (Option<f64>, bool)> = BTreeMap::new();
    if let Some(summary) = timing {
        for ci in &summary.clock_interactions {
            let a = normalize_clock_name(&ci.from_clock, &acf_clocks);
            let b = normalize_clock_name(&ci.to_clock, &acf_clocks);
            if a == b || a.is_empty() || b.is_empty() {
                continue;
            }
            let key = if a < b { (a, b) } else { (b, a) };
            let entry = interactions.entry(key).or_insert((None, false));
            if let Some(wns) = ci.wns_ns {
                entry.0 = Some(entry.0.map_or(wns, |prev| prev.min(wns)));
            }
            entry.1 |= ci.unsafe_cdc;
        }
        for path in &summary.paths {
            let (Some(launch), Some(capture)) =
                (path.launch_clock.as_deref(), path.capture_clock.as_deref())
            else {
                continue;
            };
            let a = normalize_clock_name(launch, &acf_clocks);
            let b = normalize_clock_name(capture, &acf_clocks);
            if a == b || a.is_empty() || b.is_empty() {
                continue;
            }
            let key = if a < b { (a, b) } else { (b, a) };
            let entry = interactions.entry(key).or_insert((None, false));
            if let Some(slack) = path.slack_ns {
                entry.0 = Some(entry.0.map_or(slack, |prev| prev.min(slack)));
            }
        }
    }

    let small_clock_set = ordered_clocks.len() <= 6;
    let mut pairs = Vec::new();
    for i in 0..ordered_clocks.len() {
        for j in (i + 1)..ordered_clocks.len() {
            let clk_a = &ordered_clocks[i];
            let clk_b = &ordered_clocks[j];
            let state = pair_relation_in_constraints(constraints, clk_a, clk_b);
            let key = if clk_a < clk_b {
                (clk_a.clone(), clk_b.clone())
            } else {
                (clk_b.clone(), clk_a.clone())
            };
            let interaction = interactions.get(&key).copied();
            let has_interaction = interaction.is_some();
            let (interaction_wns_ns, unsafe_cdc) = interaction.unwrap_or((None, false));
            let both_acf = acf_clocks.contains(clk_a) && acf_clocks.contains(clk_b);
            let is_relevant = small_clock_set
                || has_interaction
                || state != ClockRelationState::Timed
                || both_acf;
            pairs.push(ClockPairEntry {
                clock_a: clk_a.clone(),
                clock_b: clk_b.clone(),
                state,
                interaction_wns_ns,
                unsafe_cdc,
                is_relevant,
            });
        }
    }
    pairs
}

fn pair_relation_in_constraints(
    constraints: Option<&ConstraintSet>,
    clk_a: &str,
    clk_b: &str,
) -> ClockRelationState {
    let Some(set) = constraints else {
        return ClockRelationState::Timed;
    };
    for group in &set.clock_groups {
        let idx_a = group
            .groups
            .iter()
            .position(|bucket| bucket.iter().any(|c| clocks_match(c, clk_a)));
        let idx_b = group
            .groups
            .iter()
            .position(|bucket| bucket.iter().any(|c| clocks_match(c, clk_b)));
        if let (Some(a), Some(b)) = (idx_a, idx_b)
            && a != b
        {
            return match group.kind {
                ClockGroupKind::Asynchronous => ClockRelationState::Asynchronous,
                ClockGroupKind::LogicallyExclusive | ClockGroupKind::PhysicallyExclusive => {
                    ClockRelationState::Exclusive
                }
            };
        }
    }
    ClockRelationState::Timed
}

fn format_acf_clock_token(name: &str) -> String {
    let is_simple = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.');
    if is_simple && !name.as_bytes()[0].is_ascii_digit() {
        name.to_owned()
    } else {
        format!("\"{}\"", name.replace('"', "\\\""))
    }
}

/// Adds or removes an asynchronous `clock_group async { clk_a, clk_b }` entry in an ACF file.
pub(crate) fn set_clock_pair_async_in_acf(
    text: &str,
    clk_a: &str,
    clk_b: &str,
    make_async: bool,
) -> String {
    let parsed = parse(text);
    let groups: Vec<_> = parsed.tree().clock_groups().collect();

    if make_async {
        // Check if already separated by an existing `clock_group async`.
        for group in &groups {
            if group
                .kind_token()
                .is_none_or(|t| !t.text().eq_ignore_ascii_case("async"))
            {
                continue;
            }
            let buckets: Vec<Vec<String>> = group
                .items()
                .map(|item| item.clocks().into_iter().map(|(c, _)| c).collect())
                .collect();
            let idx_a = buckets
                .iter()
                .position(|b| b.iter().any(|c| clocks_match(c, clk_a)));
            let idx_b = buckets
                .iter()
                .position(|b| b.iter().any(|c| clocks_match(c, clk_b)));
            if let (Some(a), Some(b)) = (idx_a, idx_b)
                && a != b
            {
                return text.to_owned();
            }
        }
        let mut out = text.to_owned();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str(&format!(
            "clock_group async {{ {}, {} }}\n",
            format_acf_clock_token(clk_a),
            format_acf_clock_token(clk_b)
        ));
        return out;
    }

    // Removing async relationship: find matching `clock_group async` statements and either remove
    // a 2-group statement or merge the two clocks into a single tuple `(clk_a, clk_b)` if 3+ groups.
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for group in groups {
        if group
            .kind_token()
            .is_none_or(|t| !t.text().eq_ignore_ascii_case("async"))
        {
            continue;
        }
        let mut buckets: Vec<Vec<String>> = group
            .items()
            .map(|item| item.clocks().into_iter().map(|(c, _)| c).collect())
            .collect();
        let idx_a = buckets
            .iter()
            .position(|b| b.iter().any(|c| clocks_match(c, clk_a)));
        let idx_b = buckets
            .iter()
            .position(|b| b.iter().any(|c| clocks_match(c, clk_b)));
        let (Some(a), Some(b)) = (idx_a, idx_b) else {
            continue;
        };
        if a == b {
            continue;
        }
        let range = group.syntax().text_range();
        let mut start = usize::from(range.start());
        let mut end = usize::from(range.end());
        if buckets.len() == 2 {
            // Remove whole line cleanly.
            while start > 0 && text.as_bytes()[start - 1] == b' ' {
                start -= 1;
            }
            if end < text.len() && text.as_bytes()[end] == b'\r' {
                end += 1;
            }
            if end < text.len() && text.as_bytes()[end] == b'\n' {
                end += 1;
            }
            edits.push((start, end, String::new()));
        } else {
            let (first, second) = if a < b { (a, b) } else { (b, a) };
            let merged = buckets.remove(second);
            buckets[first].extend(merged);
            let rendered_items: Vec<String> = buckets
                .into_iter()
                .map(|bucket| {
                    if bucket.len() == 1 {
                        format_acf_clock_token(&bucket[0])
                    } else {
                        format!(
                            "({})",
                            bucket
                                .iter()
                                .map(|c| format_acf_clock_token(c))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    }
                })
                .collect();
            edits.push((
                start,
                end,
                format!("clock_group async {{ {} }}", rendered_items.join(", ")),
            ));
        }
    }

    if edits.is_empty() {
        return text.to_owned();
    }
    edits.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut out = text.to_owned();
    for (start, end, replacement) in edits {
        out.replace_range(start..end, &replacement);
    }
    out
}

/// Marks a top-level port as `UNTIMED` in a writable ACF file.
///
/// - If the file already defines `pin <port> ...`, appends `UNTIMED` to each matching pin line
///   (unless already present).
/// - Otherwise (e.g. the pin is defined in a read-only library ACF), appends a `native { ... }`
///   false-path constraint using `acf_port(...)` so the pin is not duplicated.
pub(crate) fn mark_port_untimed_in_acf(
    text: &str,
    port_name: &str,
    direction: PortDirection,
) -> String {
    let parsed = parse(text);
    let mut pin_edits: Vec<(usize, usize, String)> = Vec::new();
    for pin in parsed.tree().pins() {
        let Some(port) = pin.port() else {
            continue;
        };
        let segments = port.segments();
        let Some(first) = segments.first() else {
            continue;
        };
        let full_signal = port.syntax().text().to_string().trim().to_owned();
        if first.name != port_name && full_signal != port_name {
            continue;
        }
        let already_untimed = pin.attributes().any(|attr| {
            attr.name()
                .is_some_and(|tok| tok.text().eq_ignore_ascii_case("UNTIMED"))
        });
        if already_untimed {
            return text.to_owned();
        }
        let raw = pin.syntax().text().to_string();
        let trimmed = raw.trim_end();
        let has_semi = trimmed.ends_with(';');
        let body = trimmed.strip_suffix(';').unwrap_or(trimmed).trim_end();
        let replacement = if has_semi {
            format!("{body} UNTIMED;")
        } else {
            format!("{body} UNTIMED")
        };
        let range = pin.syntax().text_range();
        let start = usize::from(range.start());
        let end = start + trimmed.len();
        pin_edits.push((start, end, replacement));
    }

    if !pin_edits.is_empty() {
        pin_edits.sort_by_key(|a| std::cmp::Reverse(a.0));
        let mut out = text.to_owned();
        for (start, end, replacement) in pin_edits {
            out.replace_range(start..end, &replacement);
        }
        return out;
    }

    let line = match direction {
        PortDirection::Input => {
            format!("set_false_path -from [get_ports {{{port_name} {port_name}[*]}}]")
        }
        PortDirection::Output => {
            format!("set_false_path -to [get_ports {{{port_name} {port_name}[*]}}]")
        }
        PortDirection::InOut => format!(
            "set_false_path -from [get_ports {{{port_name} {port_name}[*]}}]\n    set_false_path -to [get_ports {{{port_name} {port_name}[*]}}]"
        ),
    };
    if text.contains(&line) {
        return text.to_owned();
    }
    let mut out = text.to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.is_empty() && !out.ends_with("\n\n") {
        out.push('\n');
    }
    out.push_str(&format!(
        "// Marked untimed from Timing Analyzer\nnative {{\n    {line}\n}}\n"
    ));
    out
}

/// Checks if a failing timing path starts or ends at a top-level port that is not already marked
/// `UNTIMED` and is not a clock pin. Returns `(port_name, direction)` if eligible for the
/// one-click "Mark Port Untimed" quick fix.
pub(crate) fn untimed_port_quickfix_target(
    source: &str,
    destination: &str,
    top_ports: Option<&TopPorts>,
    constraints: Option<&ConstraintSet>,
) -> Option<(String, PortDirection)> {
    let top_ports = top_ports?;
    for raw in [source, destination] {
        let base = raw
            .trim()
            .split('/')
            .next()
            .unwrap_or(raw)
            .split('[')
            .next()
            .unwrap_or(raw)
            .trim();
        let Some(port) = top_ports.ports.iter().find(|p| p.name == base) else {
            continue;
        };
        if let Some(set) = constraints {
            let matching_pins: Vec<_> = set
                .pins
                .iter()
                .filter(|pin| pin.port.name == port.name)
                .collect();
            if matching_pins
                .iter()
                .any(|pin| pin.attributes.frequency_hz.is_some())
            {
                continue;
            }
            if !matching_pins.is_empty()
                && matching_pins
                    .iter()
                    .all(|pin| pin.attributes.untimed.as_ref().is_some_and(|u| u.value))
            {
                continue;
            }
        }
        return Some((port.name.clone(), port.direction));
    }
    None
}

#[cfg(test)]
mod tests {
    use alchitry_project::constraints::PortDirection;

    use super::{mark_port_untimed_in_acf, set_clock_pair_async_in_acf};

    #[test]
    fn toggling_clock_pair_async_adds_removes_and_splits_groups_cleanly() {
        let base = "pin clk CLOCK FREQUENCY(100MHz)\npin ft_clk A41 FREQUENCY(100MHz)\n";
        let added = set_clock_pair_async_in_acf(base, "clk", "ft_clk", true);
        assert!(
            added.contains("clock_group async { clk, ft_clk }"),
            "{added}"
        );
        // Idempotent when already async.
        assert_eq!(
            set_clock_pair_async_in_acf(&added, "ft_clk", "clk", true),
            added
        );
        // Removing a 2-clock group removes the statement cleanly.
        let removed = set_clock_pair_async_in_acf(&added, "clk", "ft_clk", false);
        assert!(!removed.contains("clock_group"), "{removed}");

        // Removing a pair from a 3-clock group merges those two into a synchronous subgroup.
        let three = "clock_group async { clk, ft_clk, pclk }\n";
        let merged = set_clock_pair_async_in_acf(three, "clk", "pclk", false);
        assert!(
            merged.contains("clock_group async { (clk, pclk), ft_clk }"),
            "{merged}"
        );
    }

    #[test]
    fn mark_port_untimed_updates_inline_pin_or_appends_native_fallback() {
        let local = "STANDARD(LVCMOS33) {\n    pin btn A2\n    pin led[0] A3;\n}\n";
        let updated = mark_port_untimed_in_acf(local, "btn", PortDirection::Input);
        assert!(updated.contains("pin btn A2 UNTIMED\n"), "{updated}");
        // Idempotent.
        assert_eq!(
            mark_port_untimed_in_acf(&updated, "btn", PortDirection::Input),
            updated
        );

        let updated_led = mark_port_untimed_in_acf(local, "led", PortDirection::Output);
        assert!(
            updated_led.contains("pin led[0] A3 UNTIMED;\n"),
            "{updated_led}"
        );

        // Port only defined in a read-only library file falls back to native set_false_path.
        let fallback = mark_port_untimed_in_acf(local, "usb_rx", PortDirection::Input);
        assert!(
            fallback.contains("set_false_path -from [get_ports {usb_rx usb_rx[*]}]"),
            "{fallback}"
        );
    }
}
