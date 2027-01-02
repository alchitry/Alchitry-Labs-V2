use std::collections::HashMap;

use serde_json::{Value, json};

use crate::protocol::{PromptArgument, PromptDefinition, PromptMessage, RpcError};

pub fn list_prompts() -> Vec<PromptDefinition> {
    vec![
        PromptDefinition {
            name: "write-testbench",
            description: "Inspect a Lucid or SystemVerilog module's ports/parameters and scaffold + run a thorough testbench.",
            arguments: vec![
                PromptArgument {
                    name: "module",
                    description: "Target module name to test.",
                    required: true,
                },
                PromptArgument {
                    name: "project",
                    description: "Optional path to the .alp project file.",
                    required: false,
                },
                PromptArgument {
                    name: "language",
                    description: "Testbench language: 'python' (default) or 'sv'.",
                    required: false,
                },
            ],
        },
        PromptDefinition {
            name: "debug-sim-failure",
            description: "Run failing simulation tests, inspect Lucid/SystemVerilog-mapped waveform transitions around the failure, and diagnose root cause.",
            arguments: vec![
                PromptArgument {
                    name: "project",
                    description: "Optional path to the .alp project file.",
                    required: false,
                },
                PromptArgument {
                    name: "filter",
                    description: "Optional test name/file filter.",
                    required: false,
                },
            ],
        },
        PromptDefinition {
            name: "fix-timing",
            description: "Analyze build timing reports and map failing paths back to Lucid or SystemVerilog source declarations.",
            arguments: vec![PromptArgument {
                name: "project",
                description: "Optional path to the .alp project file.",
                required: false,
            }],
        },
        PromptDefinition {
            name: "generate-constraints",
            description: "Generate or validate ACF pin and clock constraints for a Lucid or SystemVerilog top module using the exact board pinout.",
            arguments: vec![
                PromptArgument {
                    name: "project",
                    description: "Optional path to the .alp project file.",
                    required: false,
                },
                PromptArgument {
                    name: "board",
                    description: "Optional board name override (e.g., AuV2-35T, CuV2).",
                    required: false,
                },
            ],
        },
        PromptDefinition {
            name: "write-sv-module",
            description: "Author, lint, format, and simulate a synthesizable SystemVerilog module, package, or interface for an Alchitry project.",
            arguments: vec![
                PromptArgument {
                    name: "module",
                    description: "Name of the SystemVerilog module, package, or interface to create or update.",
                    required: true,
                },
                PromptArgument {
                    name: "project",
                    description: "Optional path to the .alp project file.",
                    required: false,
                },
                PromptArgument {
                    name: "board",
                    description: "Optional target Alchitry board (e.g., AuV2-35T, CuV2).",
                    required: false,
                },
            ],
        },
        PromptDefinition {
            name: "mix-lucid-and-sv",
            description: "Integrate Lucid V2/HLS and SystemVerilog modules cleanly in a mixed-HDL Alchitry project.",
            arguments: vec![
                PromptArgument {
                    name: "project",
                    description: "Optional path to the .alp project file.",
                    required: false,
                },
                PromptArgument {
                    name: "top",
                    description: "Optional top module name or language ('lucid' or 'sv').",
                    required: false,
                },
            ],
        },
    ]
}

pub fn get_prompt(name: &str, args: &HashMap<String, String>) -> Result<Value, RpcError> {
    let project_note = args
        .get("project")
        .map(|p| format!(" in project `{p}`"))
        .unwrap_or_default();

    let (description, prompt_text) = match name {
        "write-testbench" => {
            let module = args.get("module").ok_or_else(|| {
                RpcError::invalid_params("prompt 'write-testbench' requires argument 'module'")
            })?;
            let language = args.get("language").map(String::as_str).unwrap_or("python");
            (
                format!("Write a {language} testbench for module `{module}`"),
                format!(
                    "Write a comprehensive {language} testbench for module `{module}`{project_note}.\n\
                     1. Call `get_docs` for relevant conventions (`topic: \"systemverilog\"` for SV DUTs/testbenches, `topic: \"lucid-v2\"` for Lucid V2/cocotb, or `topic: \"lucid-hls\"` if `{module}` is an `hls module` or `hls pipeline`).\n\
                     2. Call `get_hierarchy` to inspect `{module}`'s exact ports, resolved widths, and parameters.\n\
                     3. Call `manage_project` with `action: \"scaffold_testbench\"` to generate a starter testbench (or create a registered test file).\n\
                     4. Add meaningful test cases covering reset, nominal operation, and edge cases.\n\
                     5. Call `check_project` and `run_sim` to verify all tests pass, and inspect waveforms with `waveform_query` if anything fails."
                ),
            )
        }
        "debug-sim-failure" => {
            let filter_note = args
                .get("filter")
                .map(|f| format!(" (filter: `{f}`)"))
                .unwrap_or_default();
            (
                "Debug a failing Alchitry simulation".to_owned(),
                format!(
                    "Diagnose and fix the failing simulation{project_note}{filter_note}.\n\
                     1. Call `check_project` first to confirm there are no syntax, width, lint, or semantic errors.\n\
                     2. Call `run_sim` with tracing enabled (`trace: \"fst\"`) to capture the failure message, source location/traceback, and waveform path.\n\
                     3. Call `waveform_signals` on the generated trace to locate relevant ports and internal registers/signals (Lucid `dff`s or SystemVerilog `logic`/enum signals).\n\
                     4. Call `waveform_query` around the failing timestamp (and check `findXOrZ: true` if unexpected X/Z values appear).\n\
                     5. Explain the root cause in the Lucid/SystemVerilog source and verify the fix by re-running `run_sim`."
                ),
            )
        }
        "fix-timing" => (
            "Analyze and resolve FPGA timing violations".to_owned(),
            format!(
                "Investigate timing violations{project_note}.\n\
                 1. Call `get_timing_report` (or `project_summary`) to inspect failing paths, clock interactions, module hotspots, and language-aware diagnoses (or start a build with `build_start` if stale/missing).\n\
                 2. For Lucid or mixed-HDL projects, call `translate_to_sv` with `includeNameMap: true` if you need raw translated signal/module correspondences; SystemVerilog instances map directly to their `.sv` source declarations.\n\
                 3. Identify long combinational paths, missing pipeline registers (`dff` in Lucid, `always_ff` in SystemVerilog), missing CDC attributes (`(* ASYNC_REG = \"TRUE\" *)` / `(* alchitry_cdc_max_delay = \"...\" *)`), or misconfigured `.acf`/`.xdc`/`.sdc` clock constraints (for HLS modules, read `topic: \"lucid-hls\"` for `#[target_freq]`, `#[clock_margin]`, `#[ii]`, and `#[share]`).\n\
                 4. Propose targeted RTL/HLS pipelining or constraint fixes and verify with `check_project` and `run_sim`."
            ),
        ),
        "generate-constraints" => {
            let board_note = args
                .get("board")
                .map(|b| format!(" for board `{b}`"))
                .unwrap_or_default();
            (
                "Generate and verify ACF pin constraints".to_owned(),
                format!(
                    "Generate or update ACF constraints{project_note}{board_note}.\n\
                     1. Call `project_summary` and `get_hierarchy` to inspect the top module's ports (whether Lucid or SystemVerilog) and active board.\n\
                     2. Call `get_docs` with `topic: \"boards\"` and `board` (or read `alchitry://boards/<board>`) to get exact pin names, bank voltages, IO standards, and Io element pin mappings.\n\
                     3. Call `get_docs` with `topic: \"components\"` (or read `alchitry://components`) for standard board constraint files (e.g., `Constraints/alchitry.acf`, `Constraints/io_v2.acf`).\n\
                     4. Add or edit the `.acf` constraint file and run `check_project` to confirm zero constraint or bank-voltage errors."
                ),
            )
        }
        "write-sv-module" => {
            let module = args.get("module").ok_or_else(|| {
                RpcError::invalid_params("prompt 'write-sv-module' requires argument 'module'")
            })?;
            let board_note = args
                .get("board")
                .map(|b| format!(" targeting board `{b}`"))
                .unwrap_or_default();
            (
                format!("Write and verify SystemVerilog module `{module}`"),
                format!(
                    "Author and verify synthesizable SystemVerilog module `{module}`{project_note}{board_note}.\n\
                     1. Call `get_docs` with `topic: \"systemverilog\"` (and `topic: \"boards\"` / `topic: \"components\"` if using board pins or built-in components such as `Interfaces/register_interface_sv.sv`).\n\
                     2. Create or update the `.sv` (and optional `.svh` header via `manage_project` with `action: \"create_file\"`, `kind: \"sv\"` or `\"sv_header\"`) using ANSI-style ports, `logic`, `always_ff`, and `always_comb`.\n\
                     3. Run `check_project` with `lint: true` and resolve all syntax, semantic, width, and `astli` lint diagnostics.\n\
                     4. Format the file with `manage_project` (`action: \"format_file\"`) and verify behavior with a SystemVerilog or cocotb testbench via `run_sim`."
                ),
            )
        }
        "mix-lucid-and-sv" => {
            let top_note = args
                .get("top")
                .map(|t| format!(" with top `{t}`"))
                .unwrap_or_default();
            (
                "Integrate Lucid and SystemVerilog modules".to_owned(),
                format!(
                    "Integrate Lucid and SystemVerilog modules cleanly{project_note}{top_note}.\n\
                     1. Call `get_docs` with `topic: \"mixed-hdl\"` (and `topic: \"systemverilog\"` / `topic: \"lucid-v2\"` as needed) to review cross-language instantiation, parameter passing, auto-generated Lucid wrappers, and `lucid_globals.sv` struct types.\n\
                     2. Call `project_summary` and `get_hierarchy` to inspect existing modules, ports, and resolved widths across the Lucid/SV boundary.\n\
                     3. If changing the top module, call `manage_project` with `action: \"set_top\"`.\n\
                     4. Run `check_project`, confirm `translate_to_sv` succeeds cleanly, and verify end-to-end behavior with `run_sim`."
                ),
            )
        }
        _ => {
            return Err(RpcError::invalid_params(format!(
                "unknown prompt: '{name}'"
            )));
        }
    };

    Ok(json!({
        "description": description,
        "messages": [PromptMessage::user(prompt_text)],
    }))
}
