use std::path::PathBuf;

use alchitry_toolchain::{CxxStatus, Platform, Profile, Toolchain};

use crate::{Simulator, Trace};

#[derive(Clone, Debug)]
pub struct SimOptions {
    pub out_dir: PathBuf,
    pub simulator: Option<Simulator>,
    pub default_simulator: Simulator,
    pub trace: Trace,
    pub jobs: usize,
    pub filter: Option<String>,
}

impl Default for SimOptions {
    fn default() -> Self {
        Self {
            out_dir: PathBuf::from("sim_out"),
            simulator: None,
            default_simulator: Simulator::Icarus,
            trace: Trace::Fst,
            jobs: 1,
            filter: None,
        }
    }
}

pub fn resolve_simulator(
    cli: Option<Simulator>,
    per_test: Option<Simulator>,
    default: Simulator,
) -> Simulator {
    cli.or(per_test).unwrap_or(default)
}

pub fn parse_simulator(name: &str) -> Result<Simulator, String> {
    match name.trim().to_ascii_lowercase().as_str() {
        "icarus" | "iverilog" => Ok(Simulator::Icarus),
        "verilator" => Ok(Simulator::Verilator),
        other => Err(format!(
            "unknown simulator '{other}'; expected 'icarus' or 'verilator'"
        )),
    }
}

pub fn require(simulator: Simulator, toolchain: &Toolchain, cocotb: bool) -> Result<(), String> {
    if !toolchain.has(Profile::Sim) {
        return Err(
            "the active toolchain is missing the 'sim' profile; install it with `alchitry toolchain install --profile sim,ice40`"
                .to_owned(),
        );
    }
    if simulator == Simulator::Verilator {
        if cocotb && toolchain.platform.platform == Platform::WindowsX64 {
            return Err(
                "cocotb with Verilator is unsupported on Windows; use Icarus (the default) or run on Linux/macOS"
                    .to_owned(),
            );
        }
        if let CxxStatus::Missing { reason } = &toolchain.cxx {
            return Err(format!(
                "Verilator requires a C++20 compiler and make: {reason} (install g++/clang++ and make, or set ALCHITRY_CXX)"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{parse_simulator, resolve_simulator};
    use crate::Simulator;

    #[test]
    fn simulator_resolution_respects_priority() {
        assert_eq!(
            resolve_simulator(None, None, Simulator::Icarus),
            Simulator::Icarus
        );
        assert_eq!(
            resolve_simulator(None, None, Simulator::Verilator),
            Simulator::Verilator
        );
        assert_eq!(
            resolve_simulator(None, Some(Simulator::Verilator), Simulator::Icarus),
            Simulator::Verilator
        );
        assert_eq!(
            resolve_simulator(
                Some(Simulator::Icarus),
                Some(Simulator::Verilator),
                Simulator::Verilator
            ),
            Simulator::Icarus
        );
    }

    #[test]
    fn parse_simulator_validates_names() {
        assert_eq!(parse_simulator("icarus"), Ok(Simulator::Icarus));
        assert_eq!(parse_simulator("Verilator"), Ok(Simulator::Verilator));
        assert!(parse_simulator("modelsim").is_err());
    }
}
