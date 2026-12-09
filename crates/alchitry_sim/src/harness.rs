use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::AtomicBool,
};

use alchitry_build::process::run_split;
use alchitry_constraints::PortDirection;
use alchitry_toolchain::{Tool, Toolchain};
use sha2::{Digest, Sha256};

use crate::{
    SimError, Simulator, StagedDesign,
    interactive::{BitRef, BoardBinding},
    simulator::require,
};

const VERILATOR_WARN_FLAGS: &[&str] = &[
    "-Wno-TIMESCALEMOD",
    "-Wno-WIDTH",
    "-Wno-WIDTHEXPAND",
    "-Wno-WIDTHTRUNC",
    "-Wno-UNOPTFLAT",
    "-Wno-INITIALDLY",
    "-Wno-BLKANDNBLK",
    "-Wno-CASEINCOMPLETE",
    "-Wno-LATCH",
    "-Wno-PINMISSING",
    "-Wno-MULTIDRIVEN",
    "-Wno-COMBDLY",
    "-Wno-UNUSEDSIGNAL",
    "-Wno-UNUSEDPARAM",
    "-Wno-PINCONNECTEMPTY",
    "-Wno-SYNCASYNCNET",
    "-Wno-DECLFILENAME",
    "-Wno-GENUNNAMED",
    "-Wno-IMPLICIT",
    "-Wno-ASSIGNDLY",
    "-Wno-STMTDLY",
];

#[derive(Clone, Debug)]
pub struct BuiltHarness {
    pub simulator: Simulator,
    pub artifact: PathBuf,
    pub input_ports: BTreeMap<String, usize>,
    pub has_io: bool,
}

impl BuiltHarness {
    pub fn spawn(&self, toolchain: &Toolchain) -> Result<Child, SimError> {
        let mut command = match self.simulator {
            Simulator::Icarus => {
                let mut cmd = toolchain.command(Tool::Vvp);
                cmd.arg("-n").arg(&self.artifact);
                cmd
            }
            Simulator::Verilator => {
                let mut cmd = Command::new(&self.artifact);
                for (key, value) in toolchain.env() {
                    cmd.env(key, value);
                }
                cmd
            }
        };
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        Ok(command.spawn()?)
    }
}

pub fn generate_harness_sv(binding: &BoardBinding) -> (String, BTreeMap<String, usize>) {
    let mut sv = String::new();
    let mut input_ports = BTreeMap::<String, usize>::new();

    writeln!(sv, "`timescale 1ns/1ps").unwrap();
    writeln!(sv, "module alchitry_interactive_tb;").unwrap();

    // Declare nets/regs for every top-module port.
    let mut input_list = Vec::<(usize, String, u32)>::new();
    for port in &binding.ports {
        let width = port.bits.max(1);
        let range = if width > 1 {
            format!("[{}:0] ", width - 1)
        } else {
            String::new()
        };
        if port.sv_name == binding.clock {
            writeln!(sv, "    logic p_{} = 1'b0;", port.sv_name).unwrap();
        } else if port.direction == PortDirection::Input {
            let idx = input_list.len();
            input_ports.insert(port.sv_name.clone(), idx);
            input_list.push((idx, port.sv_name.clone(), width));
            let initial = match &binding.reset {
                Some((rst_port, true)) if rst_port == &port.sv_name => "1'b1",
                _ => "'0",
            };
            writeln!(sv, "    logic {range}p_{} = {initial};", port.sv_name).unwrap();
        } else {
            writeln!(sv, "    logic {range}p_{};", port.sv_name).unwrap();
        }
    }

    // Instantiate DUT.
    writeln!(sv, "    {} dut (", binding.sv_top_module).unwrap();
    for (index, port) in binding.ports.iter().enumerate() {
        let comma = if index + 1 == binding.ports.len() {
            ""
        } else {
            ","
        };
        writeln!(sv, "        .{}(p_{}){comma}", port.sv_name, port.sv_name).unwrap();
    }
    writeln!(sv, "    );").unwrap();

    // Counters for base board LEDs (8), optional Io LEDs (24) and 7-segment (4x8 = 32).
    writeln!(sv, "    longint unsigned total_cycles = 0;").unwrap();
    writeln!(sv, "    longint unsigned batch_cycles = 0;").unwrap();
    writeln!(sv, "    longint unsigned cnt_led[0:7];").unwrap();
    let has_io = binding.io.is_some();
    if has_io {
        writeln!(sv, "    longint unsigned cnt_io_led[0:23];").unwrap();
        writeln!(sv, "    longint unsigned cnt_io_seg[0:31];").unwrap();
    }
    writeln!(sv, "    string line;").unwrap();
    writeln!(sv, "    reg [7:0] cmd;").unwrap();
    writeln!(sv, "    integer rc, arg1, arg2, i, k;").unwrap();
    writeln!(sv, "    reg [63:0] hval;").unwrap();

    writeln!(sv, "    initial begin").unwrap();
    writeln!(sv, "        for (k = 0; k < 8; k = k + 1) cnt_led[k] = 0;").unwrap();
    if has_io {
        writeln!(
            sv,
            "        for (k = 0; k < 24; k = k + 1) cnt_io_led[k] = 0;"
        )
        .unwrap();
        writeln!(
            sv,
            "        for (k = 0; k < 32; k = k + 1) cnt_io_seg[k] = 0;"
        )
        .unwrap();
    }
    writeln!(sv, "        #1;").unwrap();
    writeln!(sv, "        $display(\"READY\");").unwrap();
    writeln!(sv, "        $fflush(32'h8000_0001);").unwrap();

    writeln!(sv, "        while ($fgets(line, 32'h8000_0000) != 0) begin").unwrap();
    writeln!(sv, "            cmd = 0;").unwrap();
    writeln!(sv, "            rc = $sscanf(line, \"%c\", cmd);").unwrap();

    // Command `I <port_idx> <hex64>`: set full input port (up to 64 bits).
    writeln!(sv, "            if (cmd == \"I\") begin").unwrap();
    writeln!(
        sv,
        "                rc = $sscanf(line, \"%c %d %h\", cmd, arg1, hval);"
    )
    .unwrap();
    writeln!(sv, "                case (arg1)").unwrap();
    for (idx, sv_name, width) in &input_list {
        let slice_hi = (*width).min(64) - 1;
        if *width == 1 {
            writeln!(sv, "                    {idx}: p_{sv_name} = hval[0];").unwrap();
        } else {
            writeln!(
                sv,
                "                    {idx}: p_{sv_name}[{slice_hi}:0] = hval[{slice_hi}:0];"
            )
            .unwrap();
        }
    }
    writeln!(sv, "                    default: ;").unwrap();
    writeln!(sv, "                endcase").unwrap();

    // Command `B <port_idx> <bit_idx> <0|1>`: set single bit of an input port.
    writeln!(sv, "            end else if (cmd == \"B\") begin").unwrap();
    writeln!(
        sv,
        "                rc = $sscanf(line, \"%c %d %d %h\", cmd, arg1, arg2, hval);"
    )
    .unwrap();
    writeln!(sv, "                case (arg1)").unwrap();
    for (idx, sv_name, width) in &input_list {
        if *width == 1 {
            writeln!(sv, "                    {idx}: p_{sv_name} = hval[0];").unwrap();
        } else {
            writeln!(
                sv,
                "                    {idx}: if (arg2 >= 0 && arg2 < {width}) p_{sv_name}[arg2] = hval[0];"
            )
            .unwrap();
        }
    }
    writeln!(sv, "                    default: ;").unwrap();
    writeln!(sv, "                endcase").unwrap();

    // Command `R <cycles>`: advance N clock cycles and accumulate output high counts.
    writeln!(sv, "            end else if (cmd == \"R\") begin").unwrap();
    writeln!(
        sv,
        "                rc = $sscanf(line, \"%c %d\", cmd, arg1);"
    )
    .unwrap();
    writeln!(sv, "                for (i = 0; i < arg1; i = i + 1) begin").unwrap();
    writeln!(sv, "                    p_{} = 1'b1;", binding.clock).unwrap();
    writeln!(sv, "                    #5;").unwrap();

    for (led_idx, bit_ref) in binding.leds.iter().enumerate() {
        if let Some(bit_ref) = bit_ref {
            let expr = bit_expr(bit_ref, binding);
            writeln!(
                sv,
                "                    if ({expr} === 1'b1) cnt_led[{led_idx}] = cnt_led[{led_idx}] + 1;"
            )
            .unwrap();
        }
    }

    if let Some(io) = &binding.io {
        for (bank, bank_leds) in io.leds.iter().enumerate() {
            for (bit, slot) in bank_leds.iter().enumerate() {
                if let Some(bit_ref) = slot {
                    let flat = bank * 8 + bit;
                    let expr = bit_expr(bit_ref, binding);
                    writeln!(
                        sv,
                        "                    if ({expr} === 1'b1) cnt_io_led[{flat}] = cnt_io_led[{flat}] + 1;"
                    )
                    .unwrap();
                }
            }
        }
        // 7-segment display (active-low select and active-low segment on Io V1/V2).
        for (digit, sel_slot) in io.selects.iter().enumerate() {
            let Some(sel_ref) = sel_slot else {
                continue;
            };
            let sel_expr = bit_expr(sel_ref, binding);
            writeln!(sv, "                    if ({sel_expr} === 1'b0) begin").unwrap();
            for (seg, seg_slot) in io.segments.iter().enumerate() {
                if let Some(seg_ref) = seg_slot {
                    let flat = digit * 8 + seg;
                    let seg_expr = bit_expr(seg_ref, binding);
                    writeln!(
                        sv,
                        "                        if ({seg_expr} === 1'b0) cnt_io_seg[{flat}] = cnt_io_seg[{flat}] + 1;"
                    )
                    .unwrap();
                }
            }
            writeln!(sv, "                    end").unwrap();
        }
    }

    writeln!(sv, "                    p_{} = 1'b0;", binding.clock).unwrap();
    writeln!(sv, "                    #5;").unwrap();
    writeln!(sv, "                    total_cycles = total_cycles + 1;").unwrap();
    writeln!(sv, "                    batch_cycles = batch_cycles + 1;").unwrap();
    writeln!(sv, "                end").unwrap();

    // Command `S`: print snapshot counts and reset batch counters.
    writeln!(sv, "            end else if (cmd == \"S\") begin").unwrap();
    writeln!(
        sv,
        "                $write(\"S %0d %0d\", total_cycles, batch_cycles);"
    )
    .unwrap();
    writeln!(
        sv,
        "                for (k = 0; k < 8; k = k + 1) begin $write(\" %0x\", cnt_led[k]); cnt_led[k] = 0; end"
    )
    .unwrap();
    if has_io {
        writeln!(
            sv,
            "                for (k = 0; k < 24; k = k + 1) begin $write(\" %0x\", cnt_io_led[k]); cnt_io_led[k] = 0; end"
        )
        .unwrap();
        writeln!(
            sv,
            "                for (k = 0; k < 32; k = k + 1) begin $write(\" %0x\", cnt_io_seg[k]); cnt_io_seg[k] = 0; end"
        )
        .unwrap();
    }
    writeln!(sv, "                $write(\"\\n\");").unwrap();
    writeln!(sv, "                $fflush(32'h8000_0001);").unwrap();
    writeln!(sv, "                batch_cycles = 0;").unwrap();

    // Command `X`: clean shutdown.
    writeln!(sv, "            end else if (cmd == \"X\") begin").unwrap();
    writeln!(sv, "                $display(\"BYE\");").unwrap();
    writeln!(sv, "                $fflush(32'h8000_0001);").unwrap();
    writeln!(sv, "                break;").unwrap();
    writeln!(sv, "            end").unwrap();
    writeln!(sv, "        end").unwrap();
    writeln!(sv, "        $finish;").unwrap();
    writeln!(sv, "    end").unwrap();
    writeln!(sv, "endmodule").unwrap();

    (sv, input_ports)
}

fn bit_expr(bit_ref: &BitRef, binding: &BoardBinding) -> String {
    let width = binding
        .ports
        .iter()
        .find(|port| port.sv_name == bit_ref.port)
        .map(|port| port.bits)
        .unwrap_or(1);
    if width <= 1 {
        format!("p_{}", bit_ref.port)
    } else {
        format!("p_{}[{}]", bit_ref.port, bit_ref.bit)
    }
}

pub fn build_harness(
    staged: &StagedDesign,
    binding: &BoardBinding,
    toolchain: &Toolchain,
    simulator: Simulator,
) -> Result<BuiltHarness, SimError> {
    require(simulator, toolchain, false).map_err(SimError::Build)?;
    let (harness_sv, input_ports) = generate_harness_sv(binding);
    let hash = harness_hash(&staged.sources, &harness_sv, simulator);
    let cache_dir = std::env::temp_dir()
        .join("alchitry-interactive")
        .join(format!("{:?}_{}", simulator, &hash[..16]).to_ascii_lowercase());
    fs::create_dir_all(&cache_dir)?;

    let artifact = match simulator {
        Simulator::Icarus => cache_dir.join("interactive.vvp"),
        Simulator::Verilator => cache_dir.join(if cfg!(windows) {
            "Valchitry_interactive_tb.exe"
        } else {
            "Valchitry_interactive_tb"
        }),
    };
    let stamp = cache_dir.join(".built");
    if artifact.is_file()
        && stamp.is_file()
        && fs::read_to_string(&stamp).ok().as_deref() == Some(&hash)
    {
        return Ok(BuiltHarness {
            simulator,
            artifact,
            input_ports,
            has_io: binding.io.is_some(),
        });
    }

    let harness_path = cache_dir.join("alchitry_interactive_tb.sv");
    fs::write(&harness_path, &harness_sv)?;

    let cancelled = AtomicBool::new(false);
    let mut output_lines = Vec::new();
    match simulator {
        Simulator::Icarus => {
            let mut cmd = toolchain.command(Tool::Iverilog);
            cmd.args(["-g2012", "-s", "alchitry_interactive_tb"]);
            for extra in &staged.extra_toplevels {
                cmd.args(["-s", extra]);
            }
            cmd.arg("-o").arg(&artifact);
            for source in &staged.sources {
                cmd.arg(posix_path(source));
            }
            cmd.arg(posix_path(&harness_path));

            let status = run_split(&mut cmd, &cancelled, &mut |_, line| {
                output_lines.push(line.to_owned());
            })
            .map_err(|error| {
                SimError::Build(format!("failed to compile Icarus harness: {error}"))
            })?;
            if !status.success() {
                return Err(SimError::Build(format!(
                    "Icarus interactive harness build failed ({status}):\n{}",
                    output_lines.join("\n")
                )));
            }
        }
        Simulator::Verilator => {
            let mut sources = staged.sources.clone();
            sources.push(harness_path);
            let final_sources = if sources
                .iter()
                .any(|path| path.to_string_lossy().contains(' '))
            {
                let src_dir = cache_dir.join("_src");
                fs::create_dir_all(&src_dir)?;
                let mut copied = Vec::with_capacity(sources.len());
                for (index, src) in sources.iter().enumerate() {
                    let name = src
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("source.sv");
                    let clean: String = name
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                                c
                            } else {
                                '_'
                            }
                        })
                        .collect();
                    let dst = src_dir.join(format!("{index:03}_{clean}"));
                    fs::copy(src, &dst)?;
                    copied.push(dst);
                }
                copied
            } else {
                sources
            };

            let mut cmd = toolchain.command(Tool::Verilator);
            cmd.args([
                "--binary",
                "--timing",
                "-O2",
                "--timescale",
                "1ns/1ps",
                "-j",
                "2",
                "--top-module",
                "alchitry_interactive_tb",
                "--Mdir",
            ])
            .arg(posix_path(&cache_dir))
            .args(VERILATOR_WARN_FLAGS);
            for source in &final_sources {
                cmd.arg(posix_path(source));
            }

            let status = run_split(&mut cmd, &cancelled, &mut |_, line| {
                output_lines.push(line.to_owned());
            })
            .map_err(|error| {
                SimError::Build(format!("failed to compile Verilator harness: {error}"))
            })?;
            if !status.success() {
                return Err(SimError::Build(format!(
                    "Verilator interactive harness build failed ({status}):\n{}",
                    output_lines.join("\n")
                )));
            }
        }
    }

    fs::write(&stamp, &hash)?;
    Ok(BuiltHarness {
        simulator,
        artifact,
        input_ports,
        has_io: binding.io.is_some(),
    })
}

fn harness_hash(sources: &[PathBuf], harness_sv: &str, simulator: Simulator) -> String {
    let mut hash = Sha256::new();
    for source in sources {
        if let Ok(bytes) = fs::read(source) {
            hash.update(bytes);
        }
    }
    hash.update(harness_sv.as_bytes());
    hash.update([simulator as u8]);
    format!("{:x}", hash.finalize())
}

fn posix_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}
