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
            description: "Run failing simulation tests, inspect Lucid-mapped waveform transitions around the failure, and diagnose root cause.",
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
            description: "Analyze build timing reports and map failing paths back to Lucid source via translation name maps.",
            arguments: vec![PromptArgument {
                name: "project",
                description: "Optional path to the .alp project file.",
                required: false,
            }],
        },
        PromptDefinition {
            name: "generate-constraints",
            description: "Generate or validate ACF pin and clock constraints for the top module using the exact board pinout.",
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
                     1. Call `get_docs` (or read `alchitry://docs/lucid-v2`) if needed for Alchitry cocotb / Lucid conventions (and `topic: \"lucid-hls\"` / `alchitry://docs/lucid-hls` if `{module}` is an `hls module` or `hls pipeline`).\n\
                     2. Call `get_hierarchy` to inspect `{module}`'s exact ports, widths, and parameters.\n\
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
                     1. Call `check_project` first to confirm there are no syntax, width, or semantic errors.\n\
                     2. Call `run_sim` with tracing enabled (`trace: \"fst\"`) to capture the failure message, traceback, and waveform path.\n\
                     3. Call `waveform_signals` on the generated trace to locate relevant Lucid ports and internal `dff` signals.\n\
                     4. Call `waveform_query` around the failing timestamp (and check for `first_x` if unexpected X values appear).\n\
                     5. Explain the root cause in the Lucid/SV source and verify the fix by re-running `run_sim`."
                ),
            )
        }
        "fix-timing" => (
            "Analyze and resolve FPGA timing violations".to_owned(),
            format!(
                "Investigate timing violations{project_note}.\n\
                 1. Call `project_summary` to inspect the latest build's `timing` and `utilization` summaries (or start a build with `build_start` if stale/missing).\n\
                 2. Call `translate_to_sv` with `include_name_map: true` to map SystemVerilog signal/module names from timing reports back to Lucid declarations.\n\
                 3. Identify long combinational paths, missing pipeline stages, or misconfigured clock constraints in `.acf` (for HLS modules, call `get_docs` with `topic: \"lucid-hls\"` or read `alchitry://docs/lucid-hls` for `#[target_freq]`, `#[clock_margin]`, `#[ii]`, and `#[share]` attributes).\n\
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
                     1. Call `project_summary` and `get_hierarchy` to inspect the top module's ports and active board.\n\
                     2. Call `get_docs` with `topic: \"boards\"` and `board` (or read `alchitry://boards/<board>`) to get exact pin names, bank voltages, IO standards, and Io element pin mappings.\n\
                     3. Call `get_docs` with `topic: \"components\"` (or read `alchitry://components`) for standard board constraint files (e.g., `Constraints/alchitry.acf`, `Constraints/io_v2.acf`).\n\
                     4. Add or edit the `.acf` constraint file and run `check_project` to confirm zero constraint or bank-voltage errors."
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
