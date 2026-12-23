use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write as _,
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::{Arc, Mutex, OnceLock, PoisonError, atomic::AtomicBool},
};

use alchitry_constraints::PortDirection;
use alchitry_toolchain::{Toolchain, process::ProcessError};
use sha2::{Digest, Sha256};

use crate::{
    SimError, Simulator, StagedDesign, Trace,
    interactive::{BitRef, BoardBinding},
    sim_runner::{SimBackend, SimCompileConfig, SimCompileError, compile_sim, sim_run_command},
    simulator::require,
};

#[derive(Clone, Debug)]
pub struct BuiltHarness {
    pub simulator: Simulator,
    pub artifact: PathBuf,
    pub input_ports: BTreeMap<String, usize>,
    pub has_io: bool,
}

impl BuiltHarness {
    pub fn spawn(&self, toolchain: &Toolchain) -> Result<Child, SimError> {
        let mut command = sim_run_command(self.simulator, &self.artifact, toolchain, false);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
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
    writeln!(sv, "    reg [7:0] x_led = 8'd0;").unwrap();
    let has_io = binding.io.is_some();
    if has_io {
        writeln!(sv, "    longint unsigned cnt_io_led[0:23];").unwrap();
        writeln!(sv, "    longint unsigned cnt_io_seg[0:31];").unwrap();
        writeln!(sv, "    reg [23:0] x_io_led = 24'd0;").unwrap();
        writeln!(sv, "    reg [31:0] x_io_seg = 32'd0;").unwrap();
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
            writeln!(
                sv,
                "                    else if ({expr} === 1'bx) x_led[{led_idx}] = 1'b1;"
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
                    writeln!(
                        sv,
                        "                    else if ({expr} === 1'bx) x_io_led[{flat}] = 1'b1;"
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
                    writeln!(
                        sv,
                        "                        else if ({seg_expr} === 1'bx) x_io_seg[{flat}] = 1'b1;"
                    )
                    .unwrap();
                }
            }
            writeln!(
                sv,
                "                    end else if ({sel_expr} === 1'bx) begin"
            )
            .unwrap();
            for (seg, seg_slot) in io.segments.iter().enumerate() {
                if seg_slot.is_some() {
                    let flat = digit * 8 + seg;
                    writeln!(sv, "                        x_io_seg[{flat}] = 1'b1;").unwrap();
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
        writeln!(
            sv,
            "                $write(\" %0x %0x %0x\", x_led, x_io_led, x_io_seg);"
        )
        .unwrap();
        writeln!(
            sv,
            "                x_led = 8'd0; x_io_led = 24'd0; x_io_seg = 32'd0;"
        )
        .unwrap();
    } else {
        writeln!(sv, "                $write(\" %0x\", x_led);").unwrap();
        writeln!(sv, "                x_led = 8'd0;").unwrap();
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

fn cache_dir_mutex(cache_dir: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(PoisonError::into_inner);
    guard
        .entry(cache_dir.to_path_buf())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

pub fn build_harness(
    staged: &StagedDesign,
    binding: &BoardBinding,
    toolchain: &Toolchain,
    simulator: Simulator,
) -> Result<BuiltHarness, SimError> {
    require(simulator, toolchain, false).map_err(SimError::Build)?;
    let (harness_sv, input_ports) = generate_harness_sv(binding);
    let hash = harness_hash(&staged.sources, &staged.includes, &harness_sv, simulator);
    let cache_dir = std::env::temp_dir()
        .join("alchitry-interactive")
        .join(format!("{:?}_{}", simulator, &hash[..16]).to_ascii_lowercase());
    fs::create_dir_all(&cache_dir)?;

    let in_process_lock = cache_dir_mutex(&cache_dir);
    let _in_process_guard = in_process_lock
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(cache_dir.join(".build.lock"))?;
    lock_file.lock()?;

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

    let mut sources = staged.sources.clone();
    sources.push(harness_path);

    let backend = match simulator {
        Simulator::Icarus => SimBackend::Icarus {
            extra_toplevels: staged.extra_toplevels.clone(),
            vvp_output: artifact,
            vvp_fst: false,
            filter_harmless: false,
        },
        Simulator::Verilator => SimBackend::Verilator {
            build_dir: cache_dir,
            trace: Trace::None,
            jobs: 2,
            assert: false,
            optimize: true,
        },
    };
    let config = SimCompileConfig {
        toolchain,
        top_module: "alchitry_interactive_tb",
        sources: &sources,
        includes: &staged.includes,
        backend,
    };
    let cancelled = AtomicBool::new(false);
    let compiled = compile_sim(&config, &cancelled)
        .map_err(|error| compile_error_to_sim_error(simulator, error))?;

    fs::write(&stamp, &hash)?;
    Ok(BuiltHarness {
        simulator,
        artifact: compiled.artifact,
        input_ports,
        has_io: binding.io.is_some(),
    })
}

fn compile_error_to_sim_error(simulator: Simulator, error: SimCompileError) -> SimError {
    let label = match simulator {
        Simulator::Icarus => "Icarus",
        Simulator::Verilator => "Verilator",
    };
    match error {
        SimCompileError::StageCreateDir { error } | SimCompileError::StageCopy { error, .. } => {
            SimError::Io(error)
        }
        SimCompileError::Cancelled { .. } => SimError::Build(format!(
            "failed to compile {label} harness: {}",
            ProcessError::Cancelled
        )),
        SimCompileError::ToolExec { error, .. } => {
            SimError::Build(format!("failed to compile {label} harness: {error}"))
        }
        SimCompileError::NonZeroExit {
            status,
            output_lines,
            ..
        } => SimError::Build(format!(
            "{label} interactive harness build failed ({status}):\n{}",
            output_lines.join("\n")
        )),
    }
}

fn harness_hash(
    sources: &[PathBuf],
    includes: &[PathBuf],
    harness_sv: &str,
    simulator: Simulator,
) -> String {
    let mut hash = Sha256::new();
    for source in sources {
        if let Ok(bytes) = fs::read(source) {
            hash.update(bytes);
        }
    }
    crate::hash_include_headers(&mut hash, includes);
    hash.update(harness_sv.as_bytes());
    hash.update([simulator as u8]);
    let digest = hash.finalize();
    crate::digest_hex(&digest[..])
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use alchitry_boards::ConverterVersion;
    use alchitry_constraints::PortDirection;
    use alchitry_toolchain::Profile;
    use lucid_sv::{NameMap, Translation};

    use crate::{
        BitRef, BoardBinding, IoBinding, PortDecl, Simulator, StagedDesign, test_toolchain,
    };

    use super::{bit_expr, build_harness, generate_harness_sv, harness_hash};

    fn sample_binding(reset: Option<(String, bool)>, with_io: bool) -> BoardBinding {
        let mut ports = vec![
            PortDecl {
                lucid_name: "clk".to_owned(),
                sv_name: "clk".to_owned(),
                direction: PortDirection::Input,
                bits: 1,
            },
            PortDecl {
                lucid_name: "en".to_owned(),
                sv_name: "en".to_owned(),
                direction: PortDirection::Input,
                bits: 1,
            },
            PortDecl {
                lucid_name: "bus".to_owned(),
                sv_name: "bus".to_owned(),
                direction: PortDirection::Input,
                bits: 8,
            },
            PortDecl {
                lucid_name: "wide".to_owned(),
                sv_name: "wide".to_owned(),
                direction: PortDirection::Input,
                bits: 80,
            },
            PortDecl {
                lucid_name: "led".to_owned(),
                sv_name: "led".to_owned(),
                direction: PortDirection::Output,
                bits: 8,
            },
            PortDecl {
                lucid_name: "single_out".to_owned(),
                sv_name: "single_out".to_owned(),
                direction: PortDirection::Output,
                bits: 1,
            },
        ];
        if let Some((ref rst_name, _)) = reset {
            ports.insert(
                1,
                PortDecl {
                    lucid_name: rst_name.clone(),
                    sv_name: rst_name.clone(),
                    direction: PortDirection::Input,
                    bits: 1,
                },
            );
        }

        let mut leds: [Option<BitRef>; 8] = Default::default();
        leds[0] = Some(BitRef {
            port: "led".to_owned(),
            bit: 0,
        });
        leds[1] = Some(BitRef {
            port: "single_out".to_owned(),
            bit: 0,
        });

        let io = with_io.then(|| {
            let mut binding = IoBinding {
                version: ConverterVersion::V2,
                ..IoBinding::default()
            };
            binding.leds[0][0] = Some(BitRef {
                port: "led".to_owned(),
                bit: 2,
            });
            binding.selects[0] = Some(BitRef {
                port: "led".to_owned(),
                bit: 3,
            });
            binding.segments[0] = Some(BitRef {
                port: "led".to_owned(),
                bit: 4,
            });
            binding
        });

        BoardBinding {
            board: None,
            top_module: "top".to_owned(),
            sv_top_module: "top".to_owned(),
            ports,
            clock: "clk".to_owned(),
            reset,
            leds,
            io,
        }
    }

    #[test]
    fn generate_harness_sv_handles_reset_modes_input_widths_and_io_presence() {
        // Active-low reset initializes to 1'b1; no IO omits io counters.
        let active_low = sample_binding(Some(("rst_n".to_owned(), true)), false);
        let (sv, inputs) = generate_harness_sv(&active_low);
        assert!(sv.contains("logic p_clk = 1'b0;"), "{sv}");
        assert!(sv.contains("logic p_rst_n = 1'b1;"), "{sv}");
        assert!(sv.contains("logic p_en = '0;"), "{sv}");
        assert!(sv.contains("logic [7:0] p_bus = '0;"), "{sv}");
        assert!(sv.contains("logic [79:0] p_wide = '0;"), "{sv}");
        // >64-bit input clamps `I` command slice to [63:0], while `B` checks `< 80`.
        let wide_idx = inputs["wide"];
        assert!(sv.contains(&format!("{wide_idx}: p_wide[63:0] = hval[63:0];")));
        assert!(sv.contains(&format!(
            "{wide_idx}: if (arg2 >= 0 && arg2 < 80) p_wide[arg2] = hval[0];"
        )));
        let en_idx = inputs["en"];
        assert!(sv.contains(&format!("{en_idx}: p_en = hval[0];")));
        assert!(!sv.contains("cnt_io_led"));
        assert!(!sv.contains("cnt_io_seg"));
        assert!(!inputs.contains_key("clk"));
        assert!(!inputs.contains_key("led"));

        // Active-high reset initializes to '0.
        let active_high = sample_binding(Some(("rst".to_owned(), false)), false);
        let (sv_hi, _) = generate_harness_sv(&active_high);
        assert!(sv_hi.contains("logic p_rst = '0;"), "{sv_hi}");

        // No reset + with IO emits io_led and io_seg counters and snapshot fields.
        let with_io = sample_binding(None, true);
        let (sv_io, _) = generate_harness_sv(&with_io);
        assert!(sv_io.contains("cnt_io_led[0:23]"));
        assert!(sv_io.contains("cnt_io_seg[0:31]"));
        assert!(sv_io.contains("x_led, x_io_led, x_io_seg"));
    }

    #[test]
    fn bit_expr_formats_scalar_and_vector_ports() {
        let binding = sample_binding(None, false);
        assert_eq!(
            bit_expr(
                &BitRef {
                    port: "single_out".to_owned(),
                    bit: 0
                },
                &binding
            ),
            "p_single_out"
        );
        assert_eq!(
            bit_expr(
                &BitRef {
                    port: "led".to_owned(),
                    bit: 5
                },
                &binding
            ),
            "p_led[5]"
        );
    }

    #[test]
    fn build_harness_uses_stamp_cache_and_invalidates_on_change() {
        let binding = sample_binding(None, false);
        let (harness_sv, expected_inputs) = generate_harness_sv(&binding);

        let src_dir = std::env::temp_dir().join(format!(
            "alchitry-harness-cache-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&src_dir);
        fs::create_dir_all(&src_dir).unwrap();
        let src_file = src_dir.join("top.sv");
        fs::write(&src_file, "module top; endmodule\n").unwrap();

        let staged = StagedDesign {
            source_directory: src_dir.clone(),
            sources: vec![src_file.clone()],
            includes: Vec::new(),
            extra_toplevels: Vec::new(),
            translation: Translation {
                files: Vec::new(),
                diagnostics: Vec::new(),
                name_map: NameMap::default(),
            },
        };

        let hash = harness_hash(
            &staged.sources,
            &staged.includes,
            &harness_sv,
            Simulator::Icarus,
        );
        let cache_dir = std::env::temp_dir()
            .join("alchitry-interactive")
            .join(format!("icarus_{}", &hash[..16]));
        fs::create_dir_all(&cache_dir).unwrap();
        let artifact = cache_dir.join("interactive.vvp");
        let stamp = cache_dir.join(".built");
        fs::write(&artifact, "cached-vvp").unwrap();
        fs::write(&stamp, &hash).unwrap();

        let mut tc = test_toolchain();
        tc.installed.profiles = vec![Profile::Sim];
        // Point root to a bogus dir so compiling would fail if cache missed.
        tc.installed.root = PathBuf::from("/nonexistent/toolchain/root");

        let hit = build_harness(&staged, &binding, &tc, Simulator::Icarus)
            .expect("matching .built stamp must hit cache without invoking compiler");
        assert_eq!(hit.artifact, artifact);
        assert_eq!(hit.input_ports, expected_inputs);
        assert!(!hit.has_io);

        // Changing source content alters the hash and invalidates the cache (attempting rebuild).
        fs::write(&src_file, "module top; wire x; endmodule\n").unwrap();
        let new_hash = harness_hash(
            &staged.sources,
            &staged.includes,
            &harness_sv,
            Simulator::Icarus,
        );
        assert_ne!(new_hash, hash);
        assert!(build_harness(&staged, &binding, &tc, Simulator::Icarus).is_err());

        // Stale stamp content also forces rebuild.
        fs::write(&src_file, "module top; endmodule\n").unwrap();
        fs::write(&stamp, "stale-hash").unwrap();
        assert!(build_harness(&staged, &binding, &tc, Simulator::Icarus).is_err());

        let _ = fs::remove_dir_all(&cache_dir);
        let _ = fs::remove_dir_all(&src_dir);
    }
}
