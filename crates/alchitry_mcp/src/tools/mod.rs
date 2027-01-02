pub mod build;
pub mod hardware;
pub mod project;
pub mod sim;

use serde_json::{Value, json};

use crate::{
    protocol::{ToolAnnotations, ToolDefinition, ToolOutcome},
    resources,
    state::ServerState,
};

pub fn list_tools(allow_hardware: bool) -> Vec<ToolDefinition> {
    let mut tools = vec![
        resources::get_docs_tool_definition(),
        ToolDefinition {
            name: "project_summary",
            description: "Inspect an Alchitry .alp project: selected board, top module, registered files, IP cores, bitstream freshness, and cached timing/utilization reports.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "project": {
                        "type": "string",
                        "description": "Path to a .alp project file or directory containing one. Defaults to the configured or discovered project."
                    },
                    "components": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional extra user component directories."
                    }
                }
            }),
            annotations: ToolAnnotations::read_only(),
        },
        ToolDefinition {
            name: "check_project",
            description: "Run Lucid V2, Lucid HLS (`hls module` / `hls pipeline`), SystemVerilog, ACF constraint, and Python testbench analysis and return structured diagnostics with file/line/column locations.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "project": {
                        "type": "string",
                        "description": "Path to a .alp project file or directory."
                    },
                    "paths": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional standalone source/constraint files or directories to check instead of a .alp project."
                    },
                    "board": {
                        "type": "string",
                        "description": "Optional board override (e.g., 'AuV2-35T', 'CuV2')."
                    },
                    "top": {
                        "type": "string",
                        "description": "Optional top module override."
                    },
                    "components": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional extra component directories."
                    },
                    "lint": {
                        "type": "boolean",
                        "default": true,
                        "description": "Include lint warnings (default: true)."
                    }
                }
            }),
            annotations: ToolAnnotations::read_only(),
        },
        ToolDefinition {
            name: "get_hierarchy",
            description: "Return the elaborated design instantiation hierarchy tree (with resolved parameter-context signal widths in `resolvedWidths`) and declared module ports/parameters (including synthesized Lucid HLS handshake ports) for an Alchitry project.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "project": {
                        "type": "string",
                        "description": "Path to a .alp project file or directory."
                    },
                    "module": {
                        "type": "string",
                        "description": "Optional module name filter to return port/parameter details for a single module."
                    }
                }
            }),
            annotations: ToolAnnotations::read_only(),
        },
        ToolDefinition {
            name: "translate_to_sv",
            description: "Translate Lucid V2 and Lucid HLS (`hls module` / `hls pipeline`) sources in a project to SystemVerilog and optionally return the Lucid-to-SV signal/module name map.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "project": {
                        "type": "string",
                        "description": "Path to a .alp project file or directory."
                    },
                    "simulation": {
                        "type": "boolean",
                        "default": false,
                        "description": "Generate simulation-mode SystemVerilog."
                    },
                    "module": {
                        "type": "string",
                        "description": "Optional Lucid module name or SV filename filter."
                    },
                    "includeNameMap": {
                        "type": "boolean",
                        "default": true,
                        "description": "Include the Lucid-to-SV NameMap in the response."
                    }
                }
            }),
            annotations: ToolAnnotations::read_only(),
        },
        ToolDefinition {
            name: "manage_project",
            description: "Safely mutate an Alchitry project: create a new project from a Lucid or SystemVerilog template, add library components (with dependencies), create and register new source/header/constraint/test files, change target board or top module, format a Lucid/SystemVerilog/ACF file, or scaffold a Python/SV testbench.",
            input_schema: json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "create_project",
                            "add_component",
                            "create_file",
                            "set_board",
                            "set_top",
                            "format_file",
                            "scaffold_testbench"
                        ],
                        "description": "Project operation to perform."
                    },
                    "project": {
                        "type": "string",
                        "description": "Path to a .alp project file or directory (all actions except create_project)."
                    },
                    "template": {
                        "type": "string",
                        "description": "Template ID from alchitry://templates (for create_project)."
                    },
                    "name": {
                        "type": "string",
                        "description": "New project name (for create_project)."
                    },
                    "destination": {
                        "type": "string",
                        "description": "Target directory for new project (for create_project)."
                    },
                    "board": {
                        "type": "string",
                        "description": "Target board name or alias (for create_project, set_board)."
                    },
                    "components": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Component library paths or names to add (for add_component)."
                    },
                    "includeDependencies": {
                        "type": "boolean",
                        "default": true,
                        "description": "Automatically add transitive component dependencies (for add_component)."
                    },
                    "path": {
                        "type": "string",
                        "description": "Relative path within project (for create_file, set_top, format_file, scaffold_testbench)."
                    },
                    "kind": {
                        "type": "string",
                        "enum": ["lucid", "sv", "sv_header", "acf", "xdc", "pcf", "sdc", "python_test", "sv_test"],
                        "description": "File kind (for create_file)."
                    },
                    "contents": {
                        "type": "string",
                        "description": "Initial file contents (for create_file)."
                    },
                    "module": {
                        "type": "string",
                        "description": "Target module name (for set_top or scaffold_testbench)."
                    },
                    "language": {
                        "type": "string",
                        "enum": ["python", "sv"],
                        "default": "python",
                        "description": "Testbench language (for scaffold_testbench)."
                    },
                    "write": {
                        "type": "boolean",
                        "default": true,
                        "description": "Write formatted output or scaffolded testbench to disk (if false, returns preview only)."
                    }
                }
            }),
            annotations: ToolAnnotations::mutating(false, false),
        },
        ToolDefinition {
            name: "run_sim",
            description: "Run Python (cocotb) and/or SystemVerilog testbenches using Icarus Verilog or Verilator, returning pass/fail reports, assertion messages, tracebacks, and generated FST/VCD waveform paths.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "project": {
                        "type": "string",
                        "description": "Path to a .alp project file or directory."
                    },
                    "tests": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional specific test file paths to run (defaults to all project test files)."
                    },
                    "filter": {
                        "type": "string",
                        "description": "Optional substring filter matching test names or files."
                    },
                    "simulator": {
                        "type": "string",
                        "enum": ["icarus", "verilator"],
                        "description": "Optional simulator backend override."
                    },
                    "trace": {
                        "type": "string",
                        "enum": ["fst", "vcd", "none"],
                        "default": "fst",
                        "description": "Waveform trace format to capture (default: fst)."
                    },
                    "outDir": {
                        "type": "string",
                        "description": "Optional simulation build/output directory."
                    },
                    "jobs": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Parallel build/test jobs."
                    }
                }
            }),
            annotations: ToolAnnotations::mutating(false, true),
        },
        ToolDefinition {
            name: "waveform_signals",
            description: "List Lucid- and SystemVerilog-mapped signals, groups, bit widths, roles, clock period, and transition counts in an FST or VCD simulation waveform.",
            input_schema: json!({
                "type": "object",
                "required": ["trace"],
                "properties": {
                    "trace": {
                        "type": "string",
                        "description": "Path to a .fst or .vcd waveform file (typically returned by run_sim)."
                    },
                    "filter": {
                        "type": "string",
                        "description": "Optional case-insensitive substring filter on signal name, full path, or group."
                    },
                    "targetModule": {
                        "type": "string",
                        "description": "Optional root DUT module name override."
                    },
                    "nameMap": {
                        "type": "string",
                        "description": "Optional path to name_map.json for Lucid/SV name resolution."
                    },
                    "includeChildren": {
                        "type": "boolean",
                        "default": true,
                        "description": "Include expanded struct fields, array elements, and DFF q/d children."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 5000,
                        "default": 500,
                        "description": "Maximum number of signals to return."
                    }
                }
            }),
            annotations: ToolAnnotations::read_only(),
        },
        ToolDefinition {
            name: "waveform_query",
            description: "Inspect signal values and transitions in an FST or VCD waveform: query transitions in a picosecond window, sample exact timestamps, or detect the first X/Z occurrence.",
            input_schema: json!({
                "type": "object",
                "required": ["trace", "signals"],
                "properties": {
                    "trace": {
                        "type": "string",
                        "description": "Path to a .fst or .vcd waveform file."
                    },
                    "signals": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Signal names or full Lucid/SystemVerilog paths to inspect."
                    },
                    "startPs": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Start of transition window in picoseconds (default: 0)."
                    },
                    "endPs": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "End of transition window in picoseconds (default: waveform duration)."
                    },
                    "sampleTimesPs": {
                        "type": "array",
                        "items": { "type": "integer", "minimum": 0 },
                        "description": "Specific timestamps (in ps) at which to sample each signal and its adjacent edges."
                    },
                    "radix": {
                        "type": "string",
                        "enum": ["hex", "dec", "signed", "bin", "ascii", "analog"],
                        "description": "Display radix override (defaults to each signal's default radix)."
                    },
                    "maxTransitions": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 2000,
                        "default": 100,
                        "description": "Maximum transitions returned per signal in the window."
                    },
                    "findXOrZ": {
                        "type": "boolean",
                        "default": false,
                        "description": "Also scan each signal's full timeline for the first X or Z timestamp."
                    },
                    "targetModule": {
                        "type": "string",
                        "description": "Optional root DUT module name override."
                    },
                    "nameMap": {
                        "type": "string",
                        "description": "Optional path to name_map.json."
                    }
                }
            }),
            annotations: ToolAnnotations::read_only(),
        },
        ToolDefinition {
            name: "board_sim",
            description: "Control an interactive virtual Alchitry board (+ Io element) simulation: start, send reset/button/DIP/pause/rate commands, read LED and 7-segment snapshots, restart, or stop.",
            input_schema: json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["start", "command", "snapshot", "restart", "stop", "list"],
                        "description": "Interactive simulation action."
                    },
                    "sessionId": {
                        "type": "string",
                        "description": "Session ID returned by action='start'."
                    },
                    "project": {
                        "type": "string",
                        "description": "Path to a .alp project file or directory (for action='start')."
                    },
                    "simulator": {
                        "type": "string",
                        "enum": ["icarus", "verilator"],
                        "description": "Optional simulator backend override (for action='start')."
                    },
                    "rateHz": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Simulated clock rate in Hz."
                    },
                    "reset": {
                        "type": "boolean",
                        "description": "Assert or release board reset (for action='command')."
                    },
                    "button": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 4,
                        "description": "Io element button index 0..4 (for action='command')."
                    },
                    "dipBank": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 2,
                        "description": "Io element DIP bank 0..2 (for action='command')."
                    },
                    "dipIndex": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 7,
                        "description": "Io element DIP switch index 0..7 (for action='command')."
                    },
                    "pressed": {
                        "type": "boolean",
                        "description": "Button/DIP state (true = pressed/on)."
                    },
                    "paused": {
                        "type": "boolean",
                        "description": "Pause or resume the simulation clock."
                    },
                    "waitMs": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 5000,
                        "description": "Milliseconds to wait before capturing snapshot."
                    }
                }
            }),
            annotations: ToolAnnotations::mutating(false, false),
        },
        ToolDefinition {
            name: "build_start",
            description: "Start an asynchronous FPGA synthesis and place-and-route build (Vivado, IceCube2, or open-source Yosys/nextpnr/openXC7). Returns a buildId to poll with build_status.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "project": {
                        "type": "string",
                        "description": "Path to a .alp project file or directory."
                    },
                    "oss": {
                        "type": "boolean",
                        "default": false,
                        "description": "Use the open-source synthesis/P&R backend."
                    },
                    "vivadoPath": {
                        "type": "string",
                        "description": "Optional Vivado installation directory override."
                    },
                    "icecubePath": {
                        "type": "string",
                        "description": "Optional Lattice iCEcube2 installation directory override."
                    },
                    "icecubeLicense": {
                        "type": "string",
                        "description": "Optional iCEcube2 license file path override."
                    },
                    "jobs": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Parallel build jobs."
                    },
                    "strategy": {
                        "type": "string",
                        "enum": ["default", "high_effort"],
                        "default": "default",
                        "description": "Timing optimization strategy ('default' or 'high_effort')."
                    },
                    "saveDcp": {
                        "type": "boolean",
                        "default": false,
                        "description": "Always save Vivado routed.dcp checkpoint even when timing passes (always saved on failure)."
                    },
                    "seed": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Optional placement seed for nextpnr open-source builds."
                    }
                }
            }),
            annotations: ToolAnnotations::mutating(false, false),
        },
        ToolDefinition {
            name: "build_status",
            description: "Poll an asynchronous build's status, paginated log lines, output bitstream path, and parsed timing/utilization summaries (or omit buildId to list all builds).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "buildId": {
                        "type": "string",
                        "description": "Build ID returned by build_start. Omit to list all tracked builds."
                    },
                    "logOffset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Starting log line offset for incremental log polling."
                    },
                    "maxLines": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 2000,
                        "default": 200,
                        "description": "Maximum log lines to return."
                    }
                }
            }),
            annotations: ToolAnnotations::read_only(),
        },
        ToolDefinition {
            name: "build_cancel",
            description: "Request cancellation of a running asynchronous FPGA build.",
            input_schema: json!({
                "type": "object",
                "required": ["buildId"],
                "properties": {
                    "buildId": {
                        "type": "string",
                        "description": "Build ID to cancel."
                    }
                }
            }),
            annotations: ToolAnnotations::mutating(false, true),
        },
        ToolDefinition {
            name: "get_timing_report",
            description: "Inspect the latest build's structured, Lucid- and SystemVerilog-mapped timing report across Vivado, nextpnr-ice40, nextpnr-xilinx, and iCEcube2, including setup/hold/pulse-width metrics, marginal phys_opt warnings, clocks, top failing paths with hop breakdowns, language-aware root-cause diagnoses, module hotspots, and run-to-run timing history.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "project": {
                        "type": "string",
                        "description": "Path to a .alp project file or directory."
                    },
                    "maxPaths": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 200,
                        "default": 25,
                        "description": "Maximum timing paths to return."
                    },
                    "failingOnly": {
                        "type": "boolean",
                        "default": false,
                        "description": "Return only failing paths (slack < 0)."
                    },
                    "includeHops": {
                        "type": "boolean",
                        "default": true,
                        "description": "Include hop-by-hop cell/net breakdowns."
                    },
                    "module": {
                        "type": "string",
                        "description": "Optional substring filter matching Lucid, SystemVerilog, or raw netlist module/signal names."
                    }
                }
            }),
            annotations: ToolAnnotations::read_only(),
        },
        ToolDefinition {
            name: "toolchain_status",
            description: "Inspect installed simulation and FPGA synthesis toolchains (OSS CAD Suite, openXC7, Verilator C++ compiler, ty Python checker, Vivado, and iCEcube2).",
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
            annotations: ToolAnnotations::read_only(),
        },
        ToolDefinition {
            name: "hardware_boards",
            description: "Enumerate Alchitry FPGA boards currently connected over USB.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "backend": {
                        "type": "string",
                        "enum": ["d2xx", "libusb"],
                        "description": "Optional USB backend override."
                    }
                }
            }),
            annotations: ToolAnnotations::hardware(true, false),
        },
    ];

    if allow_hardware {
        tools.push(ToolDefinition {
            name: "hardware_load",
            description: "Program a connected Alchitry FPGA board with a project or .bin bitstream (loads to volatile RAM by default; set flash=true to write SPI flash).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "project": {
                        "type": "string",
                        "description": "Path to a .alp project whose built bitstream should be loaded."
                    },
                    "bitstream": {
                        "type": "string",
                        "description": "Explicit path to a .bin bitstream file."
                    },
                    "board": {
                        "type": "string",
                        "description": "Target board name override."
                    },
                    "index": {
                        "type": "integer",
                        "minimum": 0,
                        "default": 0,
                        "description": "Zero-based index if multiple boards of the same type are attached."
                    },
                    "flash": {
                        "type": "boolean",
                        "default": false,
                        "description": "Write to non-volatile SPI flash instead of RAM (required for iCE40 Cu boards)."
                    },
                    "backend": {
                        "type": "string",
                        "enum": ["d2xx", "libusb"],
                        "description": "Optional USB backend override."
                    }
                }
            }),
            annotations: ToolAnnotations::hardware(false, true),
        });
        tools.push(ToolDefinition {
            name: "register_read",
            description: "Read one or more contiguous 32-bit registers from a connected FPGA running Alchitry's UART Register Interface.",
            input_schema: json!({
                "type": "object",
                "required": ["address"],
                "properties": {
                    "address": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Starting 32-bit register address."
                    },
                    "count": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 256,
                        "default": 1,
                        "description": "Number of contiguous registers to read."
                    },
                    "board": {
                        "type": "string",
                        "description": "Target board name (auto-detected if omitted)."
                    },
                    "index": {
                        "type": "integer",
                        "minimum": 0,
                        "default": 0,
                        "description": "Board index."
                    },
                    "baud": {
                        "type": "integer",
                        "minimum": 1,
                        "default": 1000000,
                        "description": "UART baud rate (default: 1000000)."
                    },
                    "backend": {
                        "type": "string",
                        "enum": ["d2xx", "libusb"],
                        "description": "Optional USB backend override."
                    }
                }
            }),
            annotations: ToolAnnotations::hardware(true, false),
        });
        tools.push(ToolDefinition {
            name: "register_write",
            description: "Write a 32-bit register value to a connected FPGA running Alchitry's UART Register Interface.",
            input_schema: json!({
                "type": "object",
                "required": ["address", "value"],
                "properties": {
                    "address": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "32-bit register address."
                    },
                    "value": {
                        "type": "integer",
                        "description": "32-bit integer value (signed or unsigned)."
                    },
                    "board": {
                        "type": "string",
                        "description": "Target board name (auto-detected if omitted)."
                    },
                    "index": {
                        "type": "integer",
                        "minimum": 0,
                        "default": 0,
                        "description": "Board index."
                    },
                    "baud": {
                        "type": "integer",
                        "minimum": 1,
                        "default": 1000000,
                        "description": "UART baud rate (default: 1000000)."
                    },
                    "backend": {
                        "type": "string",
                        "enum": ["d2xx", "libusb"],
                        "description": "Optional USB backend override."
                    }
                }
            }),
            annotations: ToolAnnotations::hardware(false, true),
        });
    }

    tools
}

pub fn call_tool(state: &mut ServerState, name: &str, args: Value) -> ToolOutcome {
    let args = if args.is_null() { json!({}) } else { args };
    match name {
        "get_docs" => resources::call_get_docs_tool(state, args),
        "project_summary" => project::project_summary(state, args),
        "check_project" => project::check_project(state, args),
        "get_hierarchy" => project::get_hierarchy(state, args),
        "translate_to_sv" => project::translate_to_sv(state, args),
        "manage_project" => project::manage_project(state, args),
        "run_sim" => sim::run_sim(state, args),
        "waveform_signals" => sim::waveform_signals(state, args),
        "waveform_query" => sim::waveform_query(state, args),
        "board_sim" => sim::board_sim(state, args),
        "build_start" => build::build_start(state, args),
        "build_status" => build::build_status(state, args),
        "build_cancel" => build::build_cancel(state, args),
        "get_timing_report" => build::get_timing_report(state, args),
        "toolchain_status" => build::toolchain_status(state, args),
        "hardware_boards" => hardware::hardware_boards(state, args),
        "hardware_load" => hardware::hardware_load(state, args),
        "register_read" => hardware::register_read(state, args),
        "register_write" => hardware::register_write(state, args),
        other => ToolOutcome::error(format!("unknown tool: '{other}'")),
    }
}
