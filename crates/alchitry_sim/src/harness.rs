use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write as _,
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::{Arc, Mutex, OnceLock, PoisonError, atomic::AtomicBool},
};

use alchitry_constraints::{NativePortType, PortDirection};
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
    pub work_dir: PathBuf,
    pub input_ports: BTreeMap<String, usize>,
    pub has_io: bool,
    pub has_uart_rx: bool,
    pub has_uart_tx: bool,
}

impl BuiltHarness {
    pub fn spawn(&self, toolchain: &Toolchain) -> Result<Child, SimError> {
        let mut command = sim_run_command(self.simulator, &self.artifact, toolchain, false);
        command
            .current_dir(&self.work_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        Ok(command.spawn()?)
    }
}

/// Generates a compact, SV-safe VCD signal identifier (`a`..`Z`, `aa`..).
pub fn vcd_id(mut index: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let base = ALPHABET.len();
    let mut chars = Vec::new();
    loop {
        chars.push(ALPHABET[index % base] as char);
        if index < base {
            break;
        }
        index = (index / base) - 1;
    }
    chars.into_iter().rev().collect()
}

/// Writes the VCD header (`$timescale`, `$scope`, `$var`, `$enddefinitions`) for a `BoardBinding`.
pub fn format_vcd_header(binding: &BoardBinding) -> String {
    let mut out = String::new();
    writeln!(out, "$timescale 1ns $end").unwrap();
    writeln!(out, "$scope module TOP $end").unwrap();
    writeln!(out, "$scope module {} $end", binding.sv_top_module).unwrap();
    for (idx, port) in binding.ports.iter().enumerate() {
        let bits = port.bits.max(1);
        let id = vcd_id(idx);
        writeln!(out, "$var wire {bits} {id} {} $end", port.sv_name).unwrap();
    }
    writeln!(out, "$upscope $end").unwrap();
    writeln!(out, "$upscope $end").unwrap();
    writeln!(out, "$enddefinitions $end").unwrap();
    out
}

pub fn generate_harness_sv(binding: &BoardBinding) -> (String, BTreeMap<String, usize>) {
    let mut sv = String::new();
    let mut input_ports = BTreeMap::<String, usize>::new();

    let uart_rx = binding.uart.as_ref().and_then(|u| u.rx.as_ref());
    let uart_tx = binding.uart.as_ref().and_then(|u| u.tx.as_ref());
    let has_uart = uart_rx.is_some() || uart_tx.is_some();

    writeln!(sv, "`timescale 1ns/1ps").unwrap();
    writeln!(sv, "module alchitry_interactive_tb;").unwrap();

    // Declare nets/regs for every top-module port.
    let mut input_list = Vec::<(usize, String, u32)>::new();
    let mut unpacked_ports = Vec::<(&crate::interactive::PortDecl, UnpackedPortShape)>::new();
    for port in &binding.ports {
        let width = port.bits.max(1);
        let range = if width > 1 {
            format!("[{}:0] ", width - 1)
        } else {
            String::new()
        };
        let is_unpacked = if let Some(shape) = &port.sv_shape
            && shape.has_unpacked()
            && let Some(unpacked) = split_unpacked_sv_dims(shape, u64::from(width))
        {
            unpacked_ports.push((port, unpacked));
            true
        } else {
            false
        };
        if port.sv_name == binding.clock {
            writeln!(sv, "    logic p_{} = 1'b0;", port.sv_name).unwrap();
        } else if port.direction == PortDirection::Input {
            let idx = input_list.len();
            input_ports.insert(port.sv_name.clone(), idx);
            input_list.push((idx, port.sv_name.clone(), width));
            let is_active_low_reset =
                matches!(&binding.reset, Some((rst_port, true)) if rst_port == &port.sv_name);
            let is_scalar_uart_rx =
                width == 1 && uart_rx.is_some_and(|bit_ref| bit_ref.port == port.sv_name);
            let initial = if is_active_low_reset || is_scalar_uart_rx {
                "1'b1"
            } else {
                "'0"
            };
            writeln!(sv, "    logic {range}p_{} = {initial};", port.sv_name).unwrap();
        } else if port.direction == PortDirection::InOut || is_unpacked {
            writeln!(sv, "    wire {range}p_{};", port.sv_name).unwrap();
        } else {
            writeln!(sv, "    logic {range}p_{};", port.sv_name).unwrap();
        }
    }

    // Bridge any unpacked native-SV array ports between flat `p_<name>` and unpacked `dut_<name>`.
    let mut dut_port_expr = HashMap::<String, String>::new();
    for (port, unpacked) in &unpacked_ports {
        let elem_range = if unpacked.packed_dims.is_empty() {
            String::new()
        } else {
            let dims: String = unpacked
                .packed_dims
                .iter()
                .map(|(left, right)| format!("[{left}:{right}]"))
                .collect();
            format!("{dims} ")
        };
        let dim_suffix: String = unpacked
            .unpacked_dims
            .iter()
            .map(|(left, right)| format!("[{left}:{right}]"))
            .collect();
        writeln!(
            sv,
            "    wire {elem_range}dut_{} {dim_suffix};",
            port.sv_name
        )
        .unwrap();
        emit_unpacked_port_bridge(&mut sv, port, &binding.clock, unpacked);
        dut_port_expr.insert(port.sv_name.clone(), format!("dut_{}", port.sv_name));
    }

    // Shadow registers for delta-encoded VCD waveform capture.
    for port in &binding.ports {
        let width = port.bits.max(1);
        let range = if width > 1 {
            format!("[{}:0] ", width - 1)
        } else {
            String::new()
        };
        writeln!(sv, "    logic {range}prev_p_{};", port.sv_name).unwrap();
    }

    // Instantiate DUT.
    writeln!(sv, "    {} dut (", binding.sv_top_module).unwrap();
    for (index, port) in binding.ports.iter().enumerate() {
        let comma = if index + 1 == binding.ports.len() {
            ""
        } else {
            ","
        };
        let connected = dut_port_expr
            .get(&port.sv_name)
            .cloned()
            .unwrap_or_else(|| format!("p_{}", port.sv_name));
        writeln!(sv, "        .{}({connected}){comma}", port.sv_name).unwrap();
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
    if has_uart {
        writeln!(
            sv,
            "    integer uart_cpb = {};",
            crate::interactive::DEFAULT_UART_CYCLES_PER_BIT
        )
        .unwrap();
    }
    if uart_rx.is_some() {
        writeln!(sv, "    reg [7:0] uart_rx_fifo[0:1023];").unwrap();
        writeln!(sv, "    integer uart_rx_head = 0;").unwrap();
        writeln!(sv, "    integer uart_rx_tail = 0;").unwrap();
        writeln!(sv, "    integer uart_rx_count = 0;").unwrap();
        writeln!(sv, "    reg uart_rx_active = 1'b0;").unwrap();
        writeln!(sv, "    reg [9:0] uart_rx_shift = 10'h3ff;").unwrap();
        writeln!(sv, "    integer uart_rx_bit = 0;").unwrap();
        writeln!(sv, "    integer uart_rx_ctr = 0;").unwrap();
    }
    if uart_tx.is_some() {
        writeln!(sv, "    integer uart_tx_state = 0;").unwrap();
        writeln!(sv, "    integer uart_tx_ctr = 0;").unwrap();
        writeln!(sv, "    integer uart_tx_bit = 0;").unwrap();
        writeln!(sv, "    reg [7:0] uart_tx_byte = 8'd0;").unwrap();
    }
    writeln!(sv, "    string line;").unwrap();
    writeln!(sv, "    string vcd_path;").unwrap();
    writeln!(sv, "    integer vcd_fd = 0;").unwrap();
    writeln!(sv, "    longint unsigned vcd_t = 0;").unwrap();
    writeln!(sv, "    reg vcd_recording = 1'b0;").unwrap();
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
    if let Some(rx_ref) = uart_rx {
        let rx_expr = bit_expr(rx_ref, binding);
        writeln!(sv, "        {rx_expr} = 1'b1;").unwrap();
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

    // Command `U <cycles_per_bit>`: configure virtual UART cycles per bit.
    if has_uart {
        writeln!(sv, "            end else if (cmd == \"U\") begin").unwrap();
        writeln!(
            sv,
            "                rc = $sscanf(line, \"%c %d\", cmd, arg1);"
        )
        .unwrap();
        writeln!(sv, "                if (arg1 >= 1) uart_cpb = arg1;").unwrap();
    }

    // Command `T <hex_byte>`: enqueue a byte for host -> FPGA transmission on `usb_rx`.
    if uart_rx.is_some() {
        writeln!(sv, "            end else if (cmd == \"T\") begin").unwrap();
        writeln!(
            sv,
            "                rc = $sscanf(line, \"%c %h\", cmd, hval);"
        )
        .unwrap();
        writeln!(sv, "                if (uart_rx_count < 1024) begin").unwrap();
        writeln!(
            sv,
            "                    uart_rx_fifo[uart_rx_tail] = hval[7:0];"
        )
        .unwrap();
        writeln!(
            sv,
            "                    uart_rx_tail = (uart_rx_tail + 1) & 1023;"
        )
        .unwrap();
        writeln!(sv, "                    uart_rx_count = uart_rx_count + 1;").unwrap();
        writeln!(sv, "                end").unwrap();
    }

    // Command `R <cycles>`: advance N clock cycles, accumulating outputs and recording VCD deltas if active.
    writeln!(sv, "            end else if (cmd == \"R\") begin").unwrap();
    writeln!(
        sv,
        "                rc = $sscanf(line, \"%c %d\", cmd, arg1);"
    )
    .unwrap();
    writeln!(sv, "                if (vcd_recording) begin").unwrap();
    writeln!(
        sv,
        "                    for (i = 0; i < arg1; i = i + 1) begin"
    )
    .unwrap();
    emit_cycle_body(&mut sv, binding, uart_rx, uart_tx, true);
    writeln!(sv, "                    end").unwrap();
    writeln!(sv, "                end else begin").unwrap();
    writeln!(
        sv,
        "                    for (i = 0; i < arg1; i = i + 1) begin"
    )
    .unwrap();
    emit_cycle_body(&mut sv, binding, uart_rx, uart_tx, false);
    writeln!(sv, "                    end").unwrap();
    writeln!(sv, "                end").unwrap();

    // Command `W <vcd_filename>`: start streaming VCD capture from current state; subsequent `R` batches append deltas.
    writeln!(sv, "            end else if (cmd == \"W\") begin").unwrap();
    writeln!(
        sv,
        "                rc = $sscanf(line, \"%c %s\", cmd, vcd_path);"
    )
    .unwrap();
    writeln!(sv, "                if (vcd_recording) begin").unwrap();
    writeln!(sv, "                    $fclose(vcd_fd);").unwrap();
    writeln!(sv, "                    vcd_fd = 0;").unwrap();
    writeln!(sv, "                    vcd_recording = 1'b0;").unwrap();
    writeln!(sv, "                end").unwrap();
    writeln!(sv, "                vcd_fd = $fopen(vcd_path, \"w\");").unwrap();
    writeln!(sv, "                if (vcd_fd == 0) begin").unwrap();
    writeln!(sv, "                    $display(\"W ERR\");").unwrap();
    writeln!(sv, "                    $fflush(32'h8000_0001);").unwrap();
    writeln!(sv, "                end else begin").unwrap();
    writeln!(
        sv,
        "                    $fwrite(vcd_fd, \"$timescale 1ns $end\\n\");"
    )
    .unwrap();
    writeln!(
        sv,
        "                    $fwrite(vcd_fd, \"$scope module TOP $end\\n\");"
    )
    .unwrap();
    writeln!(
        sv,
        "                    $fwrite(vcd_fd, \"$scope module {} $end\\n\");",
        binding.sv_top_module
    )
    .unwrap();
    for (idx, port) in binding.ports.iter().enumerate() {
        let bits = port.bits.max(1);
        let id = vcd_id(idx);
        writeln!(
            sv,
            "                    $fwrite(vcd_fd, \"$var wire {bits} {id} {} $end\\n\");",
            port.sv_name
        )
        .unwrap();
    }
    writeln!(
        sv,
        "                    $fwrite(vcd_fd, \"$upscope $end\\n\");"
    )
    .unwrap();
    writeln!(
        sv,
        "                    $fwrite(vcd_fd, \"$upscope $end\\n\");"
    )
    .unwrap();
    writeln!(
        sv,
        "                    $fwrite(vcd_fd, \"$enddefinitions $end\\n\");"
    )
    .unwrap();
    writeln!(sv, "                    vcd_t = 0;").unwrap();
    writeln!(sv, "                    $fwrite(vcd_fd, \"#0\\n\");").unwrap();
    for (idx, port) in binding.ports.iter().enumerate() {
        let id = vcd_id(idx);
        let name = &port.sv_name;
        if port.bits <= 1 {
            writeln!(
                sv,
                "                    $fwrite(vcd_fd, \"%b{id}\\n\", p_{name});"
            )
            .unwrap();
        } else {
            writeln!(
                sv,
                "                    $fwrite(vcd_fd, \"b%b {id}\\n\", p_{name});"
            )
            .unwrap();
        }
        writeln!(sv, "                    prev_p_{name} = p_{name};").unwrap();
    }
    writeln!(sv, "                    vcd_recording = 1'b1;").unwrap();
    writeln!(sv, "                    $display(\"W OK\");").unwrap();
    writeln!(sv, "                    $fflush(32'h8000_0001);").unwrap();
    writeln!(sv, "                end").unwrap();

    // Command `E`: end streaming VCD capture and flush/close the file.
    writeln!(sv, "            end else if (cmd == \"E\") begin").unwrap();
    writeln!(sv, "                if (vcd_recording) begin").unwrap();
    writeln!(sv, "                    $fclose(vcd_fd);").unwrap();
    writeln!(sv, "                    vcd_fd = 0;").unwrap();
    writeln!(sv, "                    vcd_recording = 1'b0;").unwrap();
    writeln!(sv, "                end").unwrap();
    writeln!(sv, "                $display(\"E OK\");").unwrap();
    writeln!(sv, "                $fflush(32'h8000_0001);").unwrap();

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
    writeln!(sv, "                if (vcd_recording) begin").unwrap();
    writeln!(sv, "                    $fclose(vcd_fd);").unwrap();
    writeln!(sv, "                    vcd_fd = 0;").unwrap();
    writeln!(sv, "                    vcd_recording = 1'b0;").unwrap();
    writeln!(sv, "                end").unwrap();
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

fn emit_cycle_body(
    sv: &mut String,
    binding: &BoardBinding,
    uart_rx: Option<&BitRef>,
    uart_tx: Option<&BitRef>,
    record_vcd: bool,
) {
    let ind = "                        ";

    // Drive virtual UART RX line (host -> FPGA) prior to rising clock edge.
    if let Some(rx_ref) = uart_rx {
        let rx_expr = bit_expr(rx_ref, binding);
        writeln!(sv, "{ind}if (!uart_rx_active) begin").unwrap();
        writeln!(sv, "{ind}    if (uart_rx_count > 0) begin").unwrap();
        writeln!(
            sv,
            "{ind}        uart_rx_shift = {{1'b1, uart_rx_fifo[uart_rx_head], 1'b0}};"
        )
        .unwrap();
        writeln!(sv, "{ind}        uart_rx_head = (uart_rx_head + 1) & 1023;").unwrap();
        writeln!(sv, "{ind}        uart_rx_count = uart_rx_count - 1;").unwrap();
        writeln!(sv, "{ind}        uart_rx_active = 1'b1;").unwrap();
        writeln!(sv, "{ind}        uart_rx_bit = 0;").unwrap();
        writeln!(sv, "{ind}        uart_rx_ctr = 0;").unwrap();
        writeln!(sv, "{ind}        {rx_expr} = uart_rx_shift[0];").unwrap();
        writeln!(sv, "{ind}    end else begin").unwrap();
        writeln!(sv, "{ind}        {rx_expr} = 1'b1;").unwrap();
        writeln!(sv, "{ind}    end").unwrap();
        writeln!(sv, "{ind}end else begin").unwrap();
        writeln!(sv, "{ind}    {rx_expr} = uart_rx_shift[0];").unwrap();
        writeln!(sv, "{ind}end").unwrap();
    }

    writeln!(sv, "{ind}p_{} = 1'b1;", binding.clock).unwrap();
    writeln!(sv, "{ind}#5;").unwrap();

    if record_vcd {
        writeln!(sv, "{ind}vcd_t = vcd_t + 5;").unwrap();
        writeln!(sv, "{ind}$fwrite(vcd_fd, \"#%0d\\n\", vcd_t);").unwrap();
        emit_vcd_deltas(sv, binding, ind);
    }

    for (led_idx, bit_ref) in binding.leds.iter().enumerate() {
        if let Some(bit_ref) = bit_ref {
            let expr = bit_expr(bit_ref, binding);
            writeln!(
                sv,
                "{ind}if ({expr} === 1'b1) cnt_led[{led_idx}] = cnt_led[{led_idx}] + 1;"
            )
            .unwrap();
            writeln!(
                sv,
                "{ind}else if ({expr} === 1'bx) x_led[{led_idx}] = 1'b1;"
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
                        "{ind}if ({expr} === 1'b1) cnt_io_led[{flat}] = cnt_io_led[{flat}] + 1;"
                    )
                    .unwrap();
                    writeln!(
                        sv,
                        "{ind}else if ({expr} === 1'bx) x_io_led[{flat}] = 1'b1;"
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
            writeln!(sv, "{ind}if ({sel_expr} === 1'b0) begin").unwrap();
            for (seg, seg_slot) in io.segments.iter().enumerate() {
                if let Some(seg_ref) = seg_slot {
                    let flat = digit * 8 + seg;
                    let seg_expr = bit_expr(seg_ref, binding);
                    writeln!(
                        sv,
                        "{ind}    if ({seg_expr} === 1'b0) cnt_io_seg[{flat}] = cnt_io_seg[{flat}] + 1;"
                    )
                    .unwrap();
                    writeln!(
                        sv,
                        "{ind}    else if ({seg_expr} === 1'bx) x_io_seg[{flat}] = 1'b1;"
                    )
                    .unwrap();
                }
            }
            writeln!(sv, "{ind}end else if ({sel_expr} === 1'bx) begin").unwrap();
            for (seg, seg_slot) in io.segments.iter().enumerate() {
                if seg_slot.is_some() {
                    let flat = digit * 8 + seg;
                    writeln!(sv, "{ind}    x_io_seg[{flat}] = 1'b1;").unwrap();
                }
            }
            writeln!(sv, "{ind}end").unwrap();
        }
    }

    // Sample virtual UART TX line (FPGA -> host) on each clock cycle.
    if let Some(tx_ref) = uart_tx {
        let tx_expr = bit_expr(tx_ref, binding);
        writeln!(sv, "{ind}if (uart_tx_state == 0) begin").unwrap();
        writeln!(sv, "{ind}    if ({tx_expr} === 1'b0) begin").unwrap();
        writeln!(sv, "{ind}        if (uart_cpb <= 1) begin").unwrap();
        writeln!(sv, "{ind}            uart_tx_state = 2;").unwrap();
        writeln!(sv, "{ind}            uart_tx_ctr = 0;").unwrap();
        writeln!(sv, "{ind}            uart_tx_bit = 0;").unwrap();
        writeln!(sv, "{ind}            uart_tx_byte = 8'd0;").unwrap();
        writeln!(sv, "{ind}        end else begin").unwrap();
        writeln!(sv, "{ind}            uart_tx_state = 1;").unwrap();
        writeln!(sv, "{ind}            uart_tx_ctr = 1;").unwrap();
        writeln!(sv, "{ind}        end").unwrap();
        writeln!(sv, "{ind}    end").unwrap();
        writeln!(sv, "{ind}end else if (uart_tx_state == 1) begin").unwrap();
        writeln!(sv, "{ind}    if (uart_tx_ctr >= (uart_cpb / 2)) begin").unwrap();
        writeln!(sv, "{ind}        if ({tx_expr} === 1'b0) begin").unwrap();
        writeln!(sv, "{ind}            uart_tx_state = 2;").unwrap();
        writeln!(sv, "{ind}            uart_tx_ctr = 0;").unwrap();
        writeln!(sv, "{ind}            uart_tx_bit = 0;").unwrap();
        writeln!(sv, "{ind}            uart_tx_byte = 8'd0;").unwrap();
        writeln!(sv, "{ind}        end else begin").unwrap();
        writeln!(sv, "{ind}            uart_tx_state = 0;").unwrap();
        writeln!(sv, "{ind}        end").unwrap();
        writeln!(sv, "{ind}    end else begin").unwrap();
        writeln!(sv, "{ind}        uart_tx_ctr = uart_tx_ctr + 1;").unwrap();
        writeln!(sv, "{ind}    end").unwrap();
        writeln!(sv, "{ind}end else if (uart_tx_state == 2) begin").unwrap();
        writeln!(sv, "{ind}    uart_tx_ctr = uart_tx_ctr + 1;").unwrap();
        writeln!(sv, "{ind}    if (uart_tx_ctr >= uart_cpb) begin").unwrap();
        writeln!(sv, "{ind}        uart_tx_ctr = 0;").unwrap();
        writeln!(
            sv,
            "{ind}        uart_tx_byte[uart_tx_bit] = ({tx_expr} === 1'b1) ? 1'b1 : 1'b0;"
        )
        .unwrap();
        writeln!(sv, "{ind}        uart_tx_bit = uart_tx_bit + 1;").unwrap();
        writeln!(sv, "{ind}        if (uart_tx_bit >= 8) uart_tx_state = 3;").unwrap();
        writeln!(sv, "{ind}    end").unwrap();
        writeln!(sv, "{ind}end else if (uart_tx_state == 3) begin").unwrap();
        writeln!(sv, "{ind}    uart_tx_ctr = uart_tx_ctr + 1;").unwrap();
        writeln!(sv, "{ind}    if (uart_tx_ctr >= uart_cpb) begin").unwrap();
        writeln!(
            sv,
            "{ind}        if ({tx_expr} === 1'b1) $display(\"U %02x\", uart_tx_byte);"
        )
        .unwrap();
        writeln!(sv, "{ind}        uart_tx_state = 0;").unwrap();
        writeln!(sv, "{ind}    end").unwrap();
        writeln!(sv, "{ind}end").unwrap();
    }

    // Advance virtual UART RX shift register after clock rising edge.
    if uart_rx.is_some() {
        writeln!(sv, "{ind}if (uart_rx_active) begin").unwrap();
        writeln!(sv, "{ind}    uart_rx_ctr = uart_rx_ctr + 1;").unwrap();
        writeln!(sv, "{ind}    if (uart_rx_ctr >= uart_cpb) begin").unwrap();
        writeln!(sv, "{ind}        uart_rx_ctr = 0;").unwrap();
        writeln!(sv, "{ind}        uart_rx_bit = uart_rx_bit + 1;").unwrap();
        writeln!(
            sv,
            "{ind}        uart_rx_shift = {{1'b1, uart_rx_shift[9:1]}};"
        )
        .unwrap();
        // Hold high for one extra idle/stop bit (11 bit times total) so back-to-back
        // queued bytes give receivers/echo paths like Alchitry's uart_tx (10*cpb + 1 cycles)
        // enough margin to return to idle without dropping alternating bytes.
        writeln!(
            sv,
            "{ind}        if (uart_rx_bit >= 11) uart_rx_active = 1'b0;"
        )
        .unwrap();
        writeln!(sv, "{ind}    end").unwrap();
        writeln!(sv, "{ind}end").unwrap();
    }

    writeln!(sv, "{ind}p_{} = 1'b0;", binding.clock).unwrap();
    writeln!(sv, "{ind}#5;").unwrap();

    if record_vcd {
        writeln!(sv, "{ind}vcd_t = vcd_t + 5;").unwrap();
        writeln!(sv, "{ind}$fwrite(vcd_fd, \"#%0d\\n\", vcd_t);").unwrap();
        emit_vcd_deltas(sv, binding, ind);
    }

    writeln!(sv, "{ind}total_cycles = total_cycles + 1;").unwrap();
    writeln!(sv, "{ind}batch_cycles = batch_cycles + 1;").unwrap();
}

fn emit_vcd_deltas(sv: &mut String, binding: &BoardBinding, ind: &str) {
    for (idx, port) in binding.ports.iter().enumerate() {
        let id = vcd_id(idx);
        let name = &port.sv_name;
        if port.bits <= 1 {
            writeln!(
                sv,
                "{ind}if (p_{name} !== prev_p_{name}) begin $fwrite(vcd_fd, \"%b{id}\\n\", p_{name}); prev_p_{name} = p_{name}; end"
            )
            .unwrap();
        } else {
            writeln!(
                sv,
                "{ind}if (p_{name} !== prev_p_{name}) begin $fwrite(vcd_fd, \"b%b {id}\\n\", p_{name}); prev_p_{name} = p_{name}; end"
            )
            .unwrap();
        }
    }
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

struct UnpackedPortShape {
    unpacked_dims: Vec<(i64, i64)>,
    packed_dims: Vec<(i64, i64)>,
    elem_bits: u64,
}

fn split_unpacked_sv_dims(shape: &NativePortType, expected_bits: u64) -> Option<UnpackedPortShape> {
    let mut unpacked_dims = Vec::new();
    let mut total_elems = 1u64;
    let mut current = shape;
    while let NativePortType::Array {
        left,
        right,
        packed: false,
        element,
    } = current
    {
        let len = left.abs_diff(*right).checked_add(1)?;
        total_elems = total_elems.checked_mul(len)?;
        unpacked_dims.push((*left, *right));
        current = element;
    }
    if unpacked_dims.is_empty() || current.has_unpacked() {
        return None;
    }
    let elem_bits = current.bit_count()?;
    if elem_bits == 0 || total_elems.checked_mul(elem_bits)? != expected_bits {
        return None;
    }

    let mut packed_dims = Vec::new();
    let mut elem = current;
    loop {
        match elem {
            NativePortType::Array {
                left,
                right,
                packed: true,
                element,
            } => {
                packed_dims.push((*left, *right));
                elem = element;
            }
            NativePortType::Bits {
                range: Some((left, right)),
                ..
            } => {
                packed_dims.push((*left, *right));
                break;
            }
            NativePortType::Bits { width, range: None } => {
                if *width > 1 {
                    packed_dims.push((i64::from(*width) - 1, 0));
                }
                break;
            }
            NativePortType::Struct(_) => {
                let struct_bits = elem.bit_count()?;
                if struct_bits > 1 {
                    packed_dims.push((i64::try_from(struct_bits - 1).ok()?, 0));
                }
                break;
            }
            NativePortType::Array { packed: false, .. } | NativePortType::Unknown => {
                return None;
            }
        }
    }

    Some(UnpackedPortShape {
        unpacked_dims,
        packed_dims,
        elem_bits,
    })
}

fn emit_unpacked_port_bridge(
    sv: &mut String,
    port: &crate::interactive::PortDecl,
    clock_port: &str,
    shape: &UnpackedPortShape,
) {
    let dim_count = shape.unpacked_dims.len();
    for k in 0..dim_count {
        writeln!(sv, "    genvar _g_{}_{k};", port.sv_name).unwrap();
    }

    let mut strides = vec![0u64; dim_count];
    let mut stride = shape.elem_bits;
    for (k, (left, right)) in shape.unpacked_dims.iter().enumerate().rev() {
        strides[k] = stride;
        stride = stride.saturating_mul(left.abs_diff(*right).saturating_add(1));
    }

    writeln!(sv, "    generate").unwrap();
    for (k, (left, right)) in shape.unpacked_dims.iter().enumerate() {
        let len = left.abs_diff(*right) + 1;
        let g = format!("_g_{}_{k}", port.sv_name);
        let ind = "    ".repeat(k + 2);
        writeln!(
            sv,
            "{ind}for ({g} = 0; {g} < {len}; {g} = {g} + 1) begin : g_{}_{k}",
            port.sv_name
        )
        .unwrap();
    }

    let mut dut_indices = String::new();
    for (k, &(left, right)) in shape.unpacked_dims.iter().enumerate() {
        let g = format!("_g_{}_{k}", port.sv_name);
        if left >= right {
            if right == 0 {
                write!(dut_indices, "[{g}]").unwrap();
            } else if right > 0 {
                write!(dut_indices, "[{right} + {g}]").unwrap();
            } else {
                write!(dut_indices, "[({right}) + {g}]").unwrap();
            }
        } else if right >= 0 {
            write!(dut_indices, "[{right} - {g}]").unwrap();
        } else {
            write!(dut_indices, "[({right}) - {g}]").unwrap();
        }
    }
    let dut_expr = format!("dut_{}{dut_indices}", port.sv_name);

    let offset_terms: Vec<String> = strides
        .iter()
        .enumerate()
        .map(|(k, &s)| {
            let g = format!("_g_{}_{k}", port.sv_name);
            if s == 1 { g } else { format!("({g} * {s})") }
        })
        .collect();
    let bit_offset = offset_terms.join(" + ");
    let flat_expr = if port.bits <= 1 {
        format!("p_{}", port.sv_name)
    } else if shape.elem_bits == 1 {
        format!("p_{}[{bit_offset}]", port.sv_name)
    } else if offset_terms.len() == 1 {
        format!("p_{}[{bit_offset} +: {}]", port.sv_name, shape.elem_bits)
    } else {
        format!("p_{}[({bit_offset}) +: {}]", port.sv_name, shape.elem_bits)
    };

    let body_ind = "    ".repeat(dim_count + 2);
    let is_tb_driven = port.sv_name == clock_port || port.direction == PortDirection::Input;
    if is_tb_driven {
        writeln!(sv, "{body_ind}assign {dut_expr} = {flat_expr};").unwrap();
    } else {
        writeln!(sv, "{body_ind}assign {flat_expr} = {dut_expr};").unwrap();
    }

    for k in (0..dim_count).rev() {
        let ind = "    ".repeat(k + 2);
        writeln!(sv, "{ind}end").unwrap();
    }
    writeln!(sv, "    endgenerate").unwrap();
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
    let hash = harness_hash(
        &staged.sources,
        &staged.includes,
        &staged.defines,
        &harness_sv,
        simulator,
    );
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
    let has_uart_rx = binding.uart.as_ref().is_some_and(|u| u.rx.is_some());
    let has_uart_tx = binding.uart.as_ref().is_some_and(|u| u.tx.is_some());
    if artifact.is_file()
        && stamp.is_file()
        && fs::read_to_string(&stamp).ok().as_deref() == Some(&hash)
    {
        return Ok(BuiltHarness {
            simulator,
            artifact,
            work_dir: cache_dir,
            input_ports,
            has_io: binding.io.is_some(),
            has_uart_rx,
            has_uart_tx,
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
            build_dir: cache_dir.clone(),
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
        defines: &staged.defines,
        backend,
    };
    let cancelled = AtomicBool::new(false);
    let compiled = compile_sim(&config, &cancelled)
        .map_err(|error| compile_error_to_sim_error(simulator, error))?;

    fs::write(&stamp, &hash)?;
    Ok(BuiltHarness {
        simulator,
        artifact: compiled.artifact,
        work_dir: cache_dir,
        input_ports,
        has_io: binding.io.is_some(),
        has_uart_rx,
        has_uart_tx,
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
    defines: &[(String, String)],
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
    for (k, v) in defines {
        hash.update(k.as_bytes());
        hash.update(b"=");
        hash.update(v.as_bytes());
        hash.update([0]);
    }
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
    use alchitry_waveform::{Layout, PortShape, ScopeStyle, WaveformLoadOptions, load_waveform};
    use lucid_sv::{NameMap, Translation};

    use crate::{
        BitRef, BoardBinding, IoBinding, PortDecl, Simulator, StagedDesign, UartBinding,
        test_toolchain,
    };

    use super::{
        bit_expr, build_harness, format_vcd_header, generate_harness_sv, harness_hash, vcd_id,
    };

    fn sample_binding(reset: Option<(String, bool)>, with_io: bool) -> BoardBinding {
        let mut ports = vec![
            PortDecl {
                lucid_name: "clk".to_owned(),
                sv_name: "clk".to_owned(),
                direction: PortDirection::Input,
                bits: 1,
                sv_shape: None,
            },
            PortDecl {
                lucid_name: "en".to_owned(),
                sv_name: "en".to_owned(),
                direction: PortDirection::Input,
                bits: 1,
                sv_shape: None,
            },
            PortDecl {
                lucid_name: "bus".to_owned(),
                sv_name: "bus".to_owned(),
                direction: PortDirection::Input,
                bits: 8,
                sv_shape: None,
            },
            PortDecl {
                lucid_name: "wide".to_owned(),
                sv_name: "wide".to_owned(),
                direction: PortDirection::Input,
                bits: 80,
                sv_shape: None,
            },
            PortDecl {
                lucid_name: "led".to_owned(),
                sv_name: "led".to_owned(),
                direction: PortDirection::Output,
                bits: 8,
                sv_shape: None,
            },
            PortDecl {
                lucid_name: "single_out".to_owned(),
                sv_name: "single_out".to_owned(),
                direction: PortDirection::Output,
                bits: 1,
                sv_shape: None,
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
                    sv_shape: None,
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
            uart: None,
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
        assert!(!sv.contains("uart_rx_fifo"));
        assert!(!sv.contains("uart_tx_state"));
        assert!(sv.contains("reg vcd_recording = 1'b0;"));
        assert!(sv.contains("if (vcd_recording) begin"));
        assert!(sv.contains("else if (cmd == \"W\") begin"));
        assert!(sv.contains("rc = $sscanf(line, \"%c %s\", cmd, vcd_path);"));
        assert!(sv.contains("vcd_recording = 1'b1;"));
        assert!(sv.contains("$display(\"W OK\");"));
        assert!(sv.contains("else if (cmd == \"E\") begin"));
        assert!(sv.contains("$display(\"E OK\");"));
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
    fn generate_harness_sv_emits_virtual_uart_logic_and_idle_high_rx() {
        let mut binding = sample_binding(Some(("rst_n".to_owned(), true)), false);
        binding.ports.push(PortDecl {
            lucid_name: "usb_rx".to_owned(),
            sv_name: "usb_rx".to_owned(),
            direction: PortDirection::Input,
            bits: 1,
            sv_shape: None,
        });
        binding.ports.push(PortDecl {
            lucid_name: "usb_tx".to_owned(),
            sv_name: "usb_tx".to_owned(),
            direction: PortDirection::Output,
            bits: 1,
            sv_shape: None,
        });
        binding.uart = Some(UartBinding {
            rx: Some(BitRef {
                port: "usb_rx".to_owned(),
                bit: 0,
            }),
            tx: Some(BitRef {
                port: "usb_tx".to_owned(),
                bit: 0,
            }),
        });

        let (sv, _) = generate_harness_sv(&binding);
        assert!(sv.contains("logic p_usb_rx = 1'b1;"), "{sv}");
        assert!(sv.contains("p_usb_rx = 1'b1;"), "{sv}");
        assert!(sv.contains("else if (cmd == \"U\") begin"), "{sv}");
        assert!(sv.contains("else if (cmd == \"T\") begin"), "{sv}");
        assert!(sv.contains("uart_rx_fifo[0:1023]"), "{sv}");
        assert!(
            sv.contains("if (uart_rx_bit >= 11) uart_rx_active = 1'b0;"),
            "{sv}"
        );
        assert!(sv.contains("uart_tx_state"), "{sv}");
        assert!(sv.contains("$display(\"U %02x\", uart_tx_byte)"), "{sv}");
    }

    #[test]
    fn generate_harness_sv_bridges_unpacked_and_inout_native_sv_ports() {
        use alchitry_constraints::NativePortType;

        let binding = BoardBinding {
            board: None,
            top_module: "sv_top".to_owned(),
            sv_top_module: "sv_top".to_owned(),
            ports: vec![
                PortDecl {
                    lucid_name: "clk".to_owned(),
                    sv_name: "clk".to_owned(),
                    direction: PortDirection::Input,
                    bits: 1,
                    sv_shape: Some(NativePortType::Bits {
                        width: 1,
                        range: None,
                    }),
                },
                PortDecl {
                    lucid_name: "io_dip".to_owned(),
                    sv_name: "io_dip".to_owned(),
                    direction: PortDirection::Input,
                    bits: 24,
                    sv_shape: Some(NativePortType::Array {
                        left: 0,
                        right: 2,
                        packed: false,
                        element: Box::new(NativePortType::Bits {
                            width: 8,
                            range: Some((7, 0)),
                        }),
                    }),
                },
                PortDecl {
                    lucid_name: "io_led".to_owned(),
                    sv_name: "io_led".to_owned(),
                    direction: PortDirection::Output,
                    bits: 24,
                    sv_shape: Some(NativePortType::Array {
                        left: 0,
                        right: 2,
                        packed: false,
                        element: Box::new(NativePortType::Bits {
                            width: 8,
                            range: Some((7, 0)),
                        }),
                    }),
                },
                PortDecl {
                    lucid_name: "mat".to_owned(),
                    sv_name: "mat".to_owned(),
                    direction: PortDirection::Output,
                    bits: 16,
                    sv_shape: Some(NativePortType::Array {
                        left: 1,
                        right: 0,
                        packed: false,
                        element: Box::new(NativePortType::Array {
                            left: 7,
                            right: 4,
                            packed: false,
                            element: Box::new(NativePortType::Bits {
                                width: 2,
                                range: Some((1, 0)),
                            }),
                        }),
                    }),
                },
                PortDecl {
                    lucid_name: "packed2d".to_owned(),
                    sv_name: "packed2d".to_owned(),
                    direction: PortDirection::Output,
                    bits: 16,
                    sv_shape: Some(NativePortType::Array {
                        left: 1,
                        right: 0,
                        packed: true,
                        element: Box::new(NativePortType::Bits {
                            width: 8,
                            range: Some((7, 0)),
                        }),
                    }),
                },
                PortDecl {
                    lucid_name: "pkts".to_owned(),
                    sv_name: "pkts".to_owned(),
                    direction: PortDirection::Output,
                    bits: 48,
                    sv_shape: Some(NativePortType::Array {
                        left: 0,
                        right: 2,
                        packed: false,
                        element: Box::new(NativePortType::Array {
                            left: 1,
                            right: 0,
                            packed: true,
                            element: Box::new(NativePortType::Struct(vec![
                                (
                                    "hi".to_owned(),
                                    NativePortType::Bits {
                                        width: 4,
                                        range: Some((3, 0)),
                                    },
                                ),
                                (
                                    "lo".to_owned(),
                                    NativePortType::Bits {
                                        width: 4,
                                        range: Some((3, 0)),
                                    },
                                ),
                            ])),
                        }),
                    }),
                },
                PortDecl {
                    lucid_name: "flags".to_owned(),
                    sv_name: "flags".to_owned(),
                    direction: PortDirection::Output,
                    bits: 6,
                    sv_shape: Some(NativePortType::Array {
                        left: 0,
                        right: 2,
                        packed: false,
                        element: Box::new(NativePortType::Array {
                            left: 1,
                            right: 0,
                            packed: true,
                            element: Box::new(NativePortType::Struct(vec![(
                                "en".to_owned(),
                                NativePortType::Bits {
                                    width: 1,
                                    range: None,
                                },
                            )])),
                        }),
                    }),
                },
                PortDecl {
                    lucid_name: "gpio".to_owned(),
                    sv_name: "gpio".to_owned(),
                    direction: PortDirection::InOut,
                    bits: 4,
                    sv_shape: Some(NativePortType::Bits {
                        width: 4,
                        range: Some((7, 4)),
                    }),
                },
            ],
            clock: "clk".to_owned(),
            reset: None,
            leds: Default::default(),
            io: None,
            uart: None,
        };

        let (sv, inputs) = generate_harness_sv(&binding);
        assert!(inputs.contains_key("io_dip"), "{inputs:?}");
        // Unpacked input keeps flat `logic p_io_dip` and drives `dut_io_dip`.
        assert!(sv.contains("logic [23:0] p_io_dip = '0;"), "{sv}");
        assert!(sv.contains("wire [7:0] dut_io_dip [0:2];"), "{sv}");
        assert!(
            sv.contains("assign dut_io_dip[2 - _g_io_dip_0] = p_io_dip[(_g_io_dip_0 * 8) +: 8];"),
            "{sv}"
        );
        assert!(sv.contains(".io_dip(dut_io_dip)"), "{sv}");

        // Unpacked output uses `wire p_io_led` driven from `dut_io_led`.
        assert!(sv.contains("wire [23:0] p_io_led;"), "{sv}");
        assert!(sv.contains("wire [7:0] dut_io_led [0:2];"), "{sv}");
        assert!(
            sv.contains("assign p_io_led[(_g_io_led_0 * 8) +: 8] = dut_io_led[2 - _g_io_led_0];"),
            "{sv}"
        );
        assert!(sv.contains(".io_led(dut_io_led)"), "{sv}");

        // 2D unpacked with offset bounds [1:0][7:4] uses nested generate loops.
        assert!(sv.contains("wire [1:0] dut_mat [1:0][7:4];"), "{sv}");
        assert!(
            sv.contains("assign p_mat[((_g_mat_0 * 8) + (_g_mat_1 * 2)) +: 2] = dut_mat[_g_mat_0][4 + _g_mat_1];"),
            "{sv}"
        );

        // 2D packed stays directly connected to `p_packed2d` without bridge wire.
        assert!(sv.contains("logic [15:0] p_packed2d;"), "{sv}");
        assert!(sv.contains(".packed2d(p_packed2d)"), "{sv}");
        assert!(!sv.contains("dut_packed2d"), "{sv}");

        // Unpacked array of packed array of packed structs uses each struct's own bit width.
        assert!(sv.contains("wire [47:0] p_pkts;"), "{sv}");
        assert!(sv.contains("wire [1:0][7:0] dut_pkts [0:2];"), "{sv}");
        assert!(
            sv.contains("assign p_pkts[(_g_pkts_0 * 16) +: 16] = dut_pkts[2 - _g_pkts_0];"),
            "{sv}"
        );
        assert!(sv.contains("wire [5:0] p_flags;"), "{sv}");
        assert!(sv.contains("wire [1:0] dut_flags [0:2];"), "{sv}");
        assert!(
            sv.contains("assign p_flags[(_g_flags_0 * 2) +: 2] = dut_flags[2 - _g_flags_0];"),
            "{sv}"
        );

        // InOut port uses `wire`.
        assert!(sv.contains("wire [3:0] p_gpio;"), "{sv}");
        assert!(sv.contains(".gpio(p_gpio)"), "{sv}");
    }

    #[test]
    fn vcd_id_and_header_produce_waveform_loadable_by_wellen() {
        assert_eq!(vcd_id(0), "a");
        assert_eq!(vcd_id(25), "z");
        assert_eq!(vcd_id(26), "A");
        assert_eq!(vcd_id(51), "Z");
        assert_eq!(vcd_id(52), "aa");
        assert_eq!(vcd_id(53), "ab");

        let binding = sample_binding(Some(("rst_n".to_owned(), true)), false);
        let mut vcd = format_vcd_header(&binding);
        // Simulate 2 cycles of output matching the SV harness's `W` command format.
        vcd.push_str("#0\n0a\n1b\n0c\nb00000000 d\nb0 e\nb00000001 f\n0g\n");
        vcd.push_str("#5\n1a\nb00000010 f\n");
        vcd.push_str("#10\n0a\n");
        vcd.push_str("#15\n1a\nb00000100 f\n");
        vcd.push_str("#20\n0a\n");

        let vcd_path = std::env::temp_dir().join(format!(
            "alchitry-interactive-vcd-test-{}.vcd",
            std::process::id()
        ));
        fs::write(&vcd_path, &vcd).unwrap();

        let ports: Vec<PortShape> = binding
            .ports
            .iter()
            .map(|p| PortShape {
                lucid_name: p.lucid_name.clone(),
                sv_name: p.sv_name.clone(),
                direction: match p.direction {
                    PortDirection::Input => "input".to_owned(),
                    PortDirection::Output => "output".to_owned(),
                    PortDirection::InOut => "inout".to_owned(),
                },
                signed: false,
                bits: p.bits,
                layout: Layout::Bits,
            })
            .collect();

        let loaded = load_waveform(
            &vcd_path,
            &WaveformLoadOptions {
                style: ScopeStyle::Dut,
                target_module: Some(&binding.top_module),
                ports: &ports,
                name_map: None,
                sim_time_ps_hint: 20_000,
            },
        )
        .expect("VCD generated in interactive harness format must load cleanly");

        let _ = fs::remove_file(&vcd_path);
        assert_eq!(loaded.end_time_ps, 20_000);
        let names: Vec<&str> = loaded
            .groups
            .iter()
            .flat_map(|g| g.signals.iter().map(|s| s.name.as_str()))
            .collect();
        assert!(names.contains(&"clk"), "missing clk in {names:?}");
        assert!(names.contains(&"led"), "missing led in {names:?}");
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
            defines: Vec::new(),
            extra_toplevels: Vec::new(),
            translation: Translation {
                files: Vec::new(),
                diagnostics: Vec::new(),
                name_map: NameMap::default(),
                hls_reports: Vec::new(),
            },
        };

        let hash = harness_hash(
            &staged.sources,
            &staged.includes,
            &staged.defines,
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
        assert_eq!(hit.work_dir, cache_dir);
        assert_eq!(hit.input_ports, expected_inputs);
        assert!(!hit.has_io);
        assert!(!hit.has_uart_rx);
        assert!(!hit.has_uart_tx);

        // Changing source content alters the hash and invalidates the cache (attempting rebuild).
        fs::write(&src_file, "module top; wire x; endmodule\n").unwrap();
        let new_hash = harness_hash(
            &staged.sources,
            &staged.includes,
            &staged.defines,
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
