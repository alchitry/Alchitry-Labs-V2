//! Live constraint caching and selected-clock frequency resolution for the
//! Hardware Debugger panel.

use std::rc::Rc;

use alchitry_boards::Board;
use alchitry_build::{
    TimingSummary, resolve_clock_freq_from_constraints, resolve_clock_freq_from_timing,
};
use alchitry_diagnostics::FileId;
use alchitry_project::{
    Language,
    constraints::{
        ConstraintFile, ConstraintSet, NativeClockConstraint, PortDirection, TopPorts, check_acf,
        parse_native_clock_constraints,
    },
};

use super::HardwareDebuggerPanel;
use crate::workspace::BuildState;

#[derive(Clone, Debug, PartialEq, Eq)]
struct CachedLiveConstraintsKey {
    generation: u64,
    top_ports_revision: u64,
    board: Option<Board>,
    acf_revisions: Vec<(FileId, u64)>,
    native_revisions: Vec<(FileId, u64)>,
}

pub(super) struct CachedLiveConstraints {
    key: CachedLiveConstraintsKey,
    constraints: Rc<Option<ConstraintSet>>,
    native_clocks: Rc<Vec<NativeClockConstraint>>,
    top_ports: Rc<Option<TopPorts>>,
    has_native_constraint_files: bool,
}

pub(super) type LiveConstraints = (
    Rc<Option<ConstraintSet>>,
    Rc<Vec<NativeClockConstraint>>,
    Rc<Option<TopPorts>>,
    bool,
);

impl HardwareDebuggerPanel {
    pub(super) fn live_constraints(&mut self) -> LiveConstraints {
        let generation = self.shared.generation.get();
        let (board, top_ports_revision) = {
            let session = self.shared.session.borrow();
            let Some(session) = session.as_ref() else {
                self.cached_live_constraints = None;
                return (Rc::new(None), Rc::new(Vec::new()), Rc::new(None), false);
            };
            (session.info.board, session.analysis.top_ports_revision())
        };
        let (acf_revisions, native_revisions, has_native_constraint_files) = {
            let docs = self.shared.documents.borrow();
            let mut acf_revisions = Vec::new();
            let mut native_revisions = Vec::new();
            for doc in docs.iter() {
                match doc.language {
                    Language::Acf => acf_revisions.push((doc.id, doc.revision)),
                    Language::NativeConstraint(_) => {
                        native_revisions.push((doc.id, doc.revision));
                    }
                    _ => {}
                }
            }
            let has_native = !native_revisions.is_empty();
            (acf_revisions, native_revisions, has_native)
        };
        let key = CachedLiveConstraintsKey {
            generation,
            top_ports_revision,
            board,
            acf_revisions,
            native_revisions,
        };
        if let Some(cached) = &self.cached_live_constraints
            && cached.key == key
        {
            return (
                cached.constraints.clone(),
                cached.native_clocks.clone(),
                cached.top_ports.clone(),
                cached.has_native_constraint_files,
            );
        }
        let top_ports = {
            let session = self.shared.session.borrow();
            session
                .as_ref()
                .and_then(|session| session.analysis.top_ports())
        };
        let (files, mut native_clocks): (Vec<ConstraintFile>, Vec<NativeClockConstraint>) = {
            let docs = self.shared.documents.borrow();
            let mut acf_files = Vec::new();
            let mut clocks = Vec::new();
            for doc in docs.iter() {
                match doc.language {
                    Language::Acf => acf_files.push(ConstraintFile {
                        file: doc.id,
                        path: doc.path.clone(),
                        text: doc.text.clone(),
                        library: doc.read_only,
                    }),
                    Language::NativeConstraint(format) => {
                        let is_clock_format = matches!(
                            format,
                            alchitry_project::constraints::ConstraintFormat::Xdc
                                | alchitry_project::constraints::ConstraintFormat::Sdc
                        );
                        let supports_board =
                            board.is_none_or(|b| format.supports_family(b.family()));
                        if is_clock_format && supports_board {
                            clocks.extend(parse_native_clock_constraints(&doc.text));
                        }
                    }
                    _ => {}
                }
            }
            (acf_files, clocks)
        };
        let set = if files.is_empty() {
            None
        } else {
            let (set, _) = check_acf(&files, board, top_ports.as_ref());
            for block in &set.native {
                native_clocks.extend(parse_native_clock_constraints(&block.text));
            }
            Some(set)
        };
        let constraints = Rc::new(set);
        let native_clocks = Rc::new(native_clocks);
        let top_ports = Rc::new(top_ports);
        self.cached_live_constraints = Some(CachedLiveConstraints {
            key,
            constraints: constraints.clone(),
            native_clocks: native_clocks.clone(),
            top_ports: top_ports.clone(),
            has_native_constraint_files,
        });
        (
            constraints,
            native_clocks,
            top_ports,
            has_native_constraint_files,
        )
    }

    pub(super) fn resolve_clock_freq_hz(&mut self, clock_signal: &str) -> Option<u64> {
        let (constraints, native_clocks, top_ports, has_native_constraint_files) =
            self.live_constraints();
        let last_build = self.shared.last_build.borrow();
        let timing = build_timing_summary(last_build.as_ref());
        resolve_selected_clock_freq_hz(
            clock_signal,
            constraints.as_ref().as_ref(),
            native_clocks.as_slice(),
            top_ports.as_ref().as_ref(),
            has_native_constraint_files,
            timing,
        )
    }
}

pub(super) fn build_timing_summary(last_build: Option<&BuildState>) -> Option<&TimingSummary> {
    match last_build {
        Some(
            BuildState::Succeeded {
                timing: Some(t), ..
            }
            | BuildState::Previous {
                timing: Some(t), ..
            },
        ) => Some(t),
        _ => None,
    }
}

pub(super) fn resolve_selected_clock_freq_hz(
    clock_signal: &str,
    constraints: Option<&ConstraintSet>,
    native_clocks: &[NativeClockConstraint],
    top_ports: Option<&TopPorts>,
    has_native_constraint_files: bool,
    timing: Option<&TimingSummary>,
) -> Option<u64> {
    let trimmed = clock_signal.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(set) = constraints
        && let Some(hz) = resolve_clock_freq_from_constraints(trimmed, set)
    {
        return Some(hz);
    }
    if let Some(clock) = native_clocks
        .iter()
        .find(|clock| clock.port == trimmed && clock.frequency_hz > 0)
        .or_else(|| {
            native_clocks.iter().find(|clock| {
                clock.clock_name.as_deref() == Some(trimmed) && clock.frequency_hz > 0
            })
        })
    {
        return Some(clock.frequency_hz);
    }
    // If this signal is a top-level ACF pin or top-level input port without a FREQUENCY(...)
    // attribute and the project has no native constraint files or `native { ... }` blocks that
    // could declare a `create_clock` for it, do not fall back to a stale post-build timing
    // summary (e.g. after removing FREQUENCY(...) or deleting/commenting out the pin line).
    let has_native_constraints =
        has_native_constraint_files || constraints.is_some_and(|set| !set.native.is_empty());
    if !has_native_constraints {
        let is_unconstrained_acf_pin = constraints.is_some_and(|set| {
            set.pins.iter().any(|pin| {
                pin.port.to_string() == trimmed || pin.resolved_port.as_deref() == Some(trimmed)
            })
        });
        let root_name = trimmed.split(['[', '.']).next().unwrap_or(trimmed);
        let is_top_input_port = top_ports.is_some_and(|ports| {
            ports
                .get(root_name)
                .is_some_and(|port| port.direction == PortDirection::Input)
        });
        if is_unconstrained_acf_pin || is_top_input_port {
            return None;
        }
    }
    timing.and_then(|summary| resolve_clock_freq_from_timing(trimmed, summary))
}

pub(super) fn format_clock_freq_hz(freq_hz: u64) -> String {
    let format_scaled = |val: f64, unit: &str| -> String {
        let rounded = (val * 100.0).round() / 100.0;
        let s = format!("{rounded:.2}");
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        format!("{trimmed} {unit}")
    };
    if freq_hz >= 999_995_000 {
        format_scaled(freq_hz as f64 / 1_000_000_000.0, "GHz")
    } else if freq_hz >= 999_995 {
        format_scaled(freq_hz as f64 / 1_000_000.0, "MHz")
    } else if freq_hz >= 1_000 {
        format_scaled(freq_hz as f64 / 1_000.0, "kHz")
    } else {
        format!("{freq_hz} Hz")
    }
}

pub(super) fn max_probe_bits_for_config(
    flex_buffer: alchitry_project::FlexibleBufferMode,
    rle_mode: alchitry_project::DebugRleMode,
) -> u32 {
    match flex_buffer {
        alchitry_project::FlexibleBufferMode::None => match rle_mode {
            alchitry_project::DebugRleMode::Off => 255,
            alchitry_project::DebugRleMode::Word => 240,
            alchitry_project::DebugRleMode::Byte => 128,
        },
        alchitry_project::FlexibleBufferMode::PowerOfTwo => 128,
        alchitry_project::FlexibleBufferMode::ByteExact => 256,
    }
}

pub(super) fn format_logic_count(units: u32) -> String {
    if units >= 10_000 {
        format!("{:.0}k", units as f64 / 1_000.0)
    } else if units >= 1_000 {
        format!("{:.1}k", units as f64 / 1_000.0)
    } else {
        units.to_string()
    }
}

#[cfg(test)]
mod tests {
    use alchitry_boards::Board;
    use alchitry_build::{ClockTiming, TimingSummary};
    use alchitry_project::{FileRole, Workspace, constraints::parse_native_clock_constraints};

    use super::{format_clock_freq_hz, resolve_selected_clock_freq_hz};

    #[test]
    fn formats_clock_frequencies_with_clean_units() {
        assert_eq!(format_clock_freq_hz(100), "100 Hz");
        assert_eq!(format_clock_freq_hz(999), "999 Hz");
        assert_eq!(format_clock_freq_hz(500_000), "500 kHz");
        assert_eq!(format_clock_freq_hz(32_768), "32.77 kHz");
        assert_eq!(format_clock_freq_hz(999_999), "1 MHz");
        assert_eq!(format_clock_freq_hz(12_500_000), "12.5 MHz");
        assert_eq!(format_clock_freq_hz(25_175_000), "25.18 MHz");
        assert_eq!(format_clock_freq_hz(100_000_000), "100 MHz");
        assert_eq!(format_clock_freq_hz(999_999_999), "1 GHz");
        assert_eq!(format_clock_freq_hz(1_000_000_000), "1 GHz");
    }

    #[test]
    fn resolves_selected_clock_freq_from_acf_and_build_timing_without_stale_pin_fallback() {
        let mut ws = Workspace::new_empty();
        ws.set_board(Some(Board::Au));
        ws.upsert_file(
            "source/top.luc",
            "module top (input clk, input rst_n, output clk_out) { always { clk_out = clk & rst_n } }\n",
            FileRole::Source,
        )
        .unwrap();
        ws.set_top(Some("top".to_owned()));
        ws.upsert_file(
            "constraint/alchitry.acf",
            "STANDARD(LVCMOS33) {\n    pin clk CLOCK FREQUENCY(100MHz)\n    pin rst_n RESET\n}\n",
            FileRole::Source,
        )
        .unwrap();
        let constrained = ws.constraint_set();
        let top_ports = ws.top_ports();

        assert_eq!(
            resolve_selected_clock_freq_hz(
                "clk",
                Some(&constrained),
                &[],
                top_ports.as_ref(),
                false,
                None
            ),
            Some(100_000_000)
        );
        assert_eq!(
            resolve_selected_clock_freq_hz(
                "rst_n",
                Some(&constrained),
                &[],
                top_ports.as_ref(),
                false,
                None
            ),
            None
        );
        assert_eq!(
            resolve_selected_clock_freq_hz(
                "",
                Some(&constrained),
                &[],
                top_ports.as_ref(),
                false,
                None
            ),
            None
        );

        let timing = TimingSummary {
            clocks: vec![
                ClockTiming {
                    name: "clk".to_owned(),
                    period_ns: Some(10.0),
                    ..Default::default()
                },
                ClockTiming {
                    name: "u_pll/clk_25m".to_owned(),
                    period_ns: Some(40.0),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        // Generated PLL clock is unknown before a build, and known once timing reports it.
        assert_eq!(
            resolve_selected_clock_freq_hz(
                "u_pll.clk_25m",
                Some(&constrained),
                &[],
                top_ports.as_ref(),
                false,
                None
            ),
            None
        );
        assert_eq!(
            resolve_selected_clock_freq_hz(
                "u_pll.clk_25m",
                Some(&constrained),
                &[],
                top_ports.as_ref(),
                false,
                Some(&timing)
            ),
            Some(25_000_000)
        );

        // Submodule signal named `reset_cond.clk` must NOT falsely match top-level `clk`.
        assert_eq!(
            resolve_selected_clock_freq_hz(
                "reset_cond.clk",
                Some(&constrained),
                &[],
                top_ports.as_ref(),
                false,
                Some(&timing)
            ),
            None
        );

        // Removing FREQUENCY(...) from an ACF pin — or deleting the pin line entirely —
        // must immediately report unknown timing rather than falling back to a stale
        // post-build timing summary when no native constraints exist.
        let mut ws_unconstrained = Workspace::new_empty();
        ws_unconstrained.set_board(Some(Board::Au));
        ws_unconstrained
            .upsert_file(
                "constraint/alchitry.acf",
                "STANDARD(LVCMOS33) {\n    pin clk CLOCK\n}\n",
                FileRole::Source,
            )
            .unwrap();
        let unconstrained = ws_unconstrained.constraint_set();
        assert_eq!(
            resolve_selected_clock_freq_hz(
                "clk",
                Some(&unconstrained),
                &[],
                top_ports.as_ref(),
                false,
                Some(&timing)
            ),
            None
        );
        assert_eq!(
            resolve_selected_clock_freq_hz(
                "clk",
                None,
                &[],
                top_ports.as_ref(),
                false,
                Some(&timing)
            ),
            None
        );

        // Native .xdc/.sdc `create_clock` resolves pre-build clock frequency without ACF FREQUENCY(...).
        let native_clocks =
            parse_native_clock_constraints("create_clock -period 12.5 [get_ports {clk}]\n");
        assert_eq!(
            resolve_selected_clock_freq_hz(
                "clk",
                None,
                &native_clocks,
                top_ports.as_ref(),
                true,
                None
            ),
            Some(80_000_000)
        );

        // When native constraint files (e.g. .xdc/.sdc) are present, post-build timing
        // can still supply the clock frequency.
        assert_eq!(
            resolve_selected_clock_freq_hz(
                "clk",
                Some(&unconstrained),
                &[],
                top_ports.as_ref(),
                true,
                Some(&timing)
            ),
            Some(100_000_000)
        );
    }
}
