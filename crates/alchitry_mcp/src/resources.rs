use alchitry_boards::{
    BOARDS, Board, BoardSide, ConverterVersion, FpgaFamily, IO_V1_PINOUT, IO_V2_PINOUT, IoPinout,
    Toolchain,
};
use alchitry_build::{BitstreamStatus, bitstream_status, board_bin_path, read_build_reports};
use alchitry_library::{ComponentLibrary, list_templates};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    protocol::{
        ResourceContent, ResourceDefinition, ResourceTemplateDefinition, RpcError, ToolAnnotations,
        ToolDefinition, ToolOutcome,
    },
    state::ServerState,
};

pub fn list_resources() -> Vec<ResourceDefinition> {
    vec![
        ResourceDefinition {
            uri: "alchitry://boards".to_owned(),
            name: "Alchitry Boards".to_owned(),
            description: "Catalog of all supported Alchitry FPGA boards, FPGA parts, toolchains, and pin converter headers.".to_owned(),
            mime_type: "application/json".to_owned(),
        },
        ResourceDefinition {
            uri: "alchitry://components".to_owned(),
            name: "Component Library".to_owned(),
            description: "Catalog of built-in and configured user Lucid, SystemVerilog/Verilog, and constraint components, categories, supported boards, and transitive dependencies.".to_owned(),
            mime_type: "application/json".to_owned(),
        },
        ResourceDefinition {
            uri: "alchitry://templates".to_owned(),
            name: "Project Templates".to_owned(),
            description: "Starter Lucid and SystemVerilog project templates available for creating new Alchitry Labs projects.".to_owned(),
            mime_type: "application/json".to_owned(),
        },
        ResourceDefinition {
            uri: "alchitry://docs/lucid-v2".to_owned(),
            name: "Lucid V2, ACF & Testbench Reference".to_owned(),
            description: "Concise reference covering Lucid V2 syntax, ACF pin/clock constraints, and Alchitry cocotb Python testbenches.".to_owned(),
            mime_type: "text/markdown".to_owned(),
        },
        ResourceDefinition {
            uri: "alchitry://docs/lucid-hls".to_owned(),
            name: "Lucid HLS Reference".to_owned(),
            description: "Reference for Lucid High-Level Synthesis (`hls module`, `hls pipeline`, `pipeline for`, `mem`, fixed-point & floating-point types, scheduling/timing attributes, synthesized ports, and cocotb testing).".to_owned(),
            mime_type: "text/markdown".to_owned(),
        },
        ResourceDefinition {
            uri: "alchitry://docs/systemverilog".to_owned(),
            name: "SystemVerilog on Alchitry Reference".to_owned(),
            description: "Reference for authoring synthesizable SystemVerilog (.sv/.svh) on Alchitry boards: ANSI modules, Io V2 2D packed ports, ACF/XDC/SDC constraints, CDC attributes, linting, register_interface_sv, and SV/cocotb testbenches.".to_owned(),
            mime_type: "text/markdown".to_owned(),
        },
        ResourceDefinition {
            uri: "alchitry://docs/mixed-hdl".to_owned(),
            name: "Mixed Lucid & SystemVerilog Interop Reference".to_owned(),
            description: "Reference for combining Lucid V2/HLS and SystemVerilog in the same Alchitry project: cross-language instantiation, auto-generated Lucid wrappers, lucid_globals.sv packed structs, package ordering, and unified timing/waveforms.".to_owned(),
            mime_type: "text/markdown".to_owned(),
        },
        ResourceDefinition {
            uri: "alchitry://project/summary".to_owned(),
            name: "Active Project Summary".to_owned(),
            description: "Summary of the active or default Alchitry .alp project, including files, board, top module, bitstream freshness, and cached build reports.".to_owned(),
            mime_type: "application/json".to_owned(),
        },
    ]
}

pub fn list_resource_templates() -> Vec<ResourceTemplateDefinition> {
    vec![
        ResourceTemplateDefinition {
            uri_template: "alchitry://boards/{board}".to_owned(),
            name: "Board Pinout & IO Standards".to_owned(),
            description: "Full pinout, bank voltages, IO standards, and Alchitry Io element pin mapping for a specific board (e.g., alchitry://boards/AuV2-35T or alchitry://boards/CuV2).".to_owned(),
            mime_type: "application/json".to_owned(),
        },
        ResourceTemplateDefinition {
            uri_template: "alchitry://components/{path}".to_owned(),
            name: "Library Component Source".to_owned(),
            description: "Metadata, dependencies, and full source text of a built-in or user component (e.g., alchitry://components/Pulses/edge_detector.luc or alchitry://components/Interfaces/register_interface_sv.sv).".to_owned(),
            mime_type: "application/json".to_owned(),
        },
    ]
}

pub fn get_docs_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "get_docs",
        description: "Read Alchitry documentation and reference catalogs: Lucid V2 syntax/ACF/cocotb ('lucid-v2'), Lucid HLS ('lucid-hls'), SystemVerilog on Alchitry ('systemverilog'), mixed Lucid/SystemVerilog interop ('mixed-hdl'), Alchitry FPGA board pinouts ('boards'), built-in component library ('components'), and project templates ('templates').",
        input_schema: json!({
            "type": "object",
            "properties": {
                "topic": {
                    "type": "string",
                    "enum": ["lucid-v2", "lucid-hls", "systemverilog", "mixed-hdl", "boards", "components", "templates"],
                    "description": "Documentation topic to retrieve: 'lucid-v2' for Lucid V2/ACF/cocotb, 'lucid-hls' for Lucid HLS, 'systemverilog' for SystemVerilog modules/constraints/CDC/testbenches, 'mixed-hdl' for mixing Lucid and SystemVerilog, 'boards' for board pinouts, 'components' for built-in library components, or 'templates' for starter templates. Omit to list all available topics."
                },
                "board": {
                    "type": "string",
                    "description": "Optional board name (e.g., 'AuV2-35T', 'CuV2', 'Au', 'Cu', 'PtV2-100T') to retrieve full pinout, bank voltages, IO standards, and Io element pin mapping."
                },
                "component": {
                    "type": "string",
                    "description": "Optional component path or name (e.g., 'Pulses/edge_detector.luc' or 'Interfaces/register_interface_sv.sv') to retrieve metadata, dependencies, and full source text."
                }
            }
        }),
        annotations: ToolAnnotations::read_only(),
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetDocsArgs {
    #[serde(default)]
    topic: Option<String>,
    #[serde(default)]
    board: Option<String>,
    #[serde(default)]
    component: Option<String>,
}

pub fn call_get_docs_tool(state: &ServerState, args: Value) -> ToolOutcome {
    call_get_docs_with_library(|| state.component_library(&[]), args)
}

pub fn call_get_docs_tool_stateless(args: Value) -> ToolOutcome {
    call_get_docs_with_library(|| ComponentLibrary::new(Vec::new()), args)
}

fn call_get_docs_with_library(
    load_library: impl FnOnce() -> ComponentLibrary,
    args: Value,
) -> ToolOutcome {
    let args = if args.is_null() { json!({}) } else { args };
    let args: GetDocsArgs = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
    };

    let board = args
        .board
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let component = args
        .component
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let topic = args
        .topic
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if topic.is_none() && board.is_some() && component.is_some() {
        return ToolOutcome::error(
            "specify either 'board' or 'component', or set 'topic' explicitly",
        );
    }

    let effective_topic = match topic {
        Some(t) => Some(t),
        None if board.is_some() => Some("boards"),
        None if component.is_some() => Some("components"),
        None => None,
    };

    match effective_topic {
        None => ToolOutcome::ok(json!({
            "topics": [
                {
                    "topic": "lucid-v2",
                    "uri": "alchitry://docs/lucid-v2",
                    "description": "Lucid V2 syntax, ACF pin/clock constraints, and Alchitry cocotb Python testbenches."
                },
                {
                    "topic": "lucid-hls",
                    "uri": "alchitry://docs/lucid-hls",
                    "description": "Lucid High-Level Synthesis (`hls module`, `hls pipeline`, `pipeline for`, `mem`, `fixed<I, F>`, `float32`/`float16`/`bfloat16`, scheduling/timing attributes, synthesized ports, and cocotb testing)."
                },
                {
                    "topic": "systemverilog",
                    "uri": "alchitry://docs/systemverilog",
                    "description": "Synthesizable SystemVerilog (.sv/.svh) on Alchitry boards: ANSI ports, Io V2 2D packed arrays, ACF/XDC/SDC constraints, CDC attributes, linting, register_interface_sv, and SV/cocotb testbenches."
                },
                {
                    "topic": "mixed-hdl",
                    "uri": "alchitry://docs/mixed-hdl",
                    "description": "Mixing Lucid V2/HLS and SystemVerilog in one project: cross-language instantiation, auto-generated wrappers, lucid_globals.sv packed structs, package ordering, and unified timing/waveforms."
                },
                {
                    "topic": "boards",
                    "uri": "alchitry://boards",
                    "description": "Catalog of all supported Alchitry FPGA boards; pass `board` for full pinout and IO standards."
                },
                {
                    "topic": "components",
                    "uri": "alchitry://components",
                    "description": "Catalog of built-in Lucid, SystemVerilog/Verilog, and constraint components; pass `component` for full source and dependencies."
                },
                {
                    "topic": "templates",
                    "uri": "alchitry://templates",
                    "description": "Starter Lucid and SystemVerilog project templates available for creating new Alchitry Labs projects."
                }
            ]
        })),
        Some("lucid-v2") => ToolOutcome::ok(json!({
            "topic": "lucid-v2",
            "uri": "alchitry://docs/lucid-v2",
            "mimeType": "text/markdown",
            "content": LUCID_V2_REFERENCE,
        })),
        Some("lucid-hls") => ToolOutcome::ok(json!({
            "topic": "lucid-hls",
            "uri": "alchitry://docs/lucid-hls",
            "mimeType": "text/markdown",
            "content": LUCID_HLS_REFERENCE,
        })),
        Some("systemverilog") => ToolOutcome::ok(json!({
            "topic": "systemverilog",
            "uri": "alchitry://docs/systemverilog",
            "mimeType": "text/markdown",
            "content": SYSTEMVERILOG_REFERENCE,
        })),
        Some("mixed-hdl") => ToolOutcome::ok(json!({
            "topic": "mixed-hdl",
            "uri": "alchitry://docs/mixed-hdl",
            "mimeType": "text/markdown",
            "content": MIXED_HDL_REFERENCE,
        })),
        Some("boards") => {
            if let Some(board_name) = board {
                match Board::from_name(board_name) {
                    Some(parsed) => ToolOutcome::ok(board_detail_json(parsed)),
                    None => ToolOutcome::error(format!("unknown board '{board_name}'")),
                }
            } else {
                ToolOutcome::ok(boards_catalog_json())
            }
        }
        Some("components") => {
            let library = load_library();
            if let Some(comp_path) = component {
                match component_detail_json(&library, comp_path) {
                    Ok(payload) => ToolOutcome::ok(payload),
                    Err(error) => ToolOutcome::error(error),
                }
            } else {
                ToolOutcome::ok(components_catalog_json(&library))
            }
        }
        Some("templates") => match templates_catalog_json() {
            Ok(payload) => ToolOutcome::ok(payload),
            Err(error) => ToolOutcome::error(error),
        },
        Some(other) => ToolOutcome::error(format!(
            "unknown docs topic '{other}'; expected one of: lucid-v2, lucid-hls, systemverilog, mixed-hdl, boards, components, templates"
        )),
    }
}

pub fn read_resource(state: &mut ServerState, uri: &str) -> Result<ResourceContent, RpcError> {
    if uri == "alchitry://boards" {
        let payload = boards_catalog_json();
        return Ok(json_resource(uri, payload));
    }
    if let Some(board_name) = uri.strip_prefix("alchitry://boards/") {
        let decoded = percent_decode(board_name);
        let board = Board::from_name(&decoded)
            .ok_or_else(|| RpcError::invalid_params(format!("unknown board '{decoded}'")))?;
        return Ok(json_resource(uri, board_detail_json(board)));
    }
    if uri == "alchitry://components" {
        let library = state.component_library(&[]);
        return Ok(json_resource(uri, components_catalog_json(&library)));
    }
    if let Some(component_path) = uri.strip_prefix("alchitry://components/") {
        let decoded = percent_decode(component_path);
        let library = state.component_library(&[]);
        let payload =
            component_detail_json(&library, &decoded).map_err(RpcError::invalid_params)?;
        return Ok(json_resource(uri, payload));
    }
    if uri == "alchitry://templates" {
        let payload = templates_catalog_json().map_err(RpcError::internal)?;
        return Ok(json_resource(uri, payload));
    }
    if uri == "alchitry://docs/lucid-v2" {
        return Ok(ResourceContent {
            uri: uri.to_owned(),
            mime_type: "text/markdown".to_owned(),
            text: LUCID_V2_REFERENCE.to_owned(),
        });
    }
    if uri == "alchitry://docs/lucid-hls" {
        return Ok(ResourceContent {
            uri: uri.to_owned(),
            mime_type: "text/markdown".to_owned(),
            text: LUCID_HLS_REFERENCE.to_owned(),
        });
    }
    if uri == "alchitry://docs/systemverilog" {
        return Ok(ResourceContent {
            uri: uri.to_owned(),
            mime_type: "text/markdown".to_owned(),
            text: SYSTEMVERILOG_REFERENCE.to_owned(),
        });
    }
    if uri == "alchitry://docs/mixed-hdl" {
        return Ok(ResourceContent {
            uri: uri.to_owned(),
            mime_type: "text/markdown".to_owned(),
            text: MIXED_HDL_REFERENCE.to_owned(),
        });
    }
    if uri == "alchitry://project/summary" {
        let project_path = state
            .resolve_project_path(None)
            .map_err(RpcError::invalid_params)?;
        let info = state
            .load_project(&project_path, &[])
            .map_err(RpcError::invalid_params)?;
        return Ok(json_resource(uri, project_info_summary_json(&info)));
    }

    Err(RpcError::invalid_params(format!(
        "unknown resource URI: {uri}"
    )))
}

fn components_catalog_json(library: &ComponentLibrary) -> Value {
    let items: Vec<Value> = library
        .catalog()
        .into_iter()
        .map(|entry| {
            json!({
                "path": entry.file,
                "name": entry.component.name,
                "description": entry.component.description,
                "categories": entry.categories,
                "supportedBoards": entry.component.supported_boards,
                "dependencies": entry.dependencies,
                "isUser": entry.is_user(),
            })
        })
        .collect();
    json!({ "components": items })
}

fn component_detail_json(library: &ComponentLibrary, decoded: &str) -> Result<Value, String> {
    let catalog = library.catalog();
    if let Some(entry) = catalog.into_iter().find(|entry| entry.file == decoded) {
        return Ok(json!({
            "path": entry.file,
            "name": entry.component.name,
            "description": entry.component.description,
            "categories": entry.categories,
            "supportedBoards": entry.component.supported_boards,
            "dependencies": entry.dependencies,
            "isUser": entry.is_user(),
            "source": entry.component.text,
        }));
    }
    if let Some(component) = library.find(decoded) {
        return Ok(json!({
            "path": decoded,
            "name": component.name,
            "description": component.description,
            "supportedBoards": component.supported_boards,
            "source": component.text,
        }));
    }
    Err(format!("component not found: '{decoded}'"))
}

fn templates_catalog_json() -> Result<Value, String> {
    let templates =
        list_templates().map_err(|error| format!("failed to list templates: {error}"))?;
    let items: Vec<Value> = templates
        .into_iter()
        .map(|template| {
            json!({
                "id": template.id,
                "name": template.name,
                "language": template.language.as_str(),
                "description": template.description,
                "compatibleBoards": template
                    .compatible_boards
                    .iter()
                    .map(|board| board.name())
                    .collect::<Vec<_>>(),
                "requiresMig": template.requires_mig,
            })
        })
        .collect();
    Ok(json!({ "templates": items }))
}

fn json_resource(uri: &str, value: Value) -> ResourceContent {
    ResourceContent {
        uri: uri.to_owned(),
        mime_type: "application/json".to_owned(),
        text: serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()),
    }
}

fn boards_catalog_json() -> Value {
    let boards: Vec<Value> = BOARDS
        .iter()
        .map(|&board| {
            json!({
                "name": board.name(),
                "aliases": board.aliases(),
                "fpgaPart": board.fpga_part(),
                "family": family_str(board.family()),
                "toolchain": toolchain_str(board.toolchain()),
                "spiBusWidth": board.spi_bus_width(),
                "converters": board.converters().iter().map(|c| {
                    json!({
                        "name": c.name,
                        "side": side_str(c.side),
                        "version": c.version.as_str(),
                        "pinCount": c.pins.len(),
                    })
                }).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({ "boards": boards })
}

fn board_detail_json(board: Board) -> Value {
    let converters: Vec<Value> = board
        .converters()
        .iter()
        .map(|converter| {
            json!({
                "name": converter.name,
                "side": side_str(converter.side),
                "version": converter.version.as_str(),
                "bankVoltages": converter.bank_vcco.iter().map(|bank| {
                    json!({
                        "bank": bank.bank,
                        "vcco": bank.vcco,
                    })
                }).collect::<Vec<_>>(),
                "ioStandards": converter.standards.iter().map(|standard| {
                    json!({
                        "name": standard.name,
                        "vcco": standard.vcco,
                        "inputAnyVcco": standard.input_any_vcco,
                        "drive": standard.drive,
                        "slew": standard.slew.map(|slews| slews.iter().map(|s| format!("{s:?}")).collect::<Vec<_>>()),
                        "directions": standard.directions.iter().map(|d| format!("{d:?}")).collect::<Vec<_>>(),
                        "diffTerm": standard.diff_term,
                        "vref": standard.vref,
                    })
                }).collect::<Vec<_>>(),
                "pins": converter.pins.iter().map(|pin| {
                    json!({
                        "name": pin.name,
                        "fpgaPin": pin.fpga_pin,
                        "bank": pin.bank,
                    })
                }).collect::<Vec<_>>(),
            })
        })
        .collect();

    let io_pinout = board
        .converters()
        .iter()
        .find_map(|converter| match converter.version {
            ConverterVersion::V1 => Some(io_pinout_json(&IO_V1_PINOUT)),
            ConverterVersion::V2 => Some(io_pinout_json(&IO_V2_PINOUT)),
            ConverterVersion::PtAlpha => None,
        });

    json!({
        "name": board.name(),
        "aliases": board.aliases(),
        "fpgaPart": board.fpga_part(),
        "family": family_str(board.family()),
        "toolchain": toolchain_str(board.toolchain()),
        "iceDevice": board.ice_device(),
        "icePackage": board.ice_package(),
        "spiBusWidth": board.spi_bus_width(),
        "converters": converters,
        "ioElementPinout": io_pinout,
    })
}

fn io_pinout_json(pinout: &IoPinout) -> Value {
    json!({
        "version": pinout.version.as_str(),
        "leds": pinout.leds,
        "dips": pinout.dips,
        "buttons": pinout.buttons,
        "selects": pinout.selects,
        "segments": pinout.segments,
    })
}

pub fn project_info_summary_json(info: &alchitry_project::ProjectInfo) -> Value {
    let build_dir = info
        .path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("build");
    let freshness = match bitstream_status(info, &build_dir) {
        BitstreamStatus::Missing => "missing",
        BitstreamStatus::Fresh => "fresh",
        BitstreamStatus::Stale => "stale",
    };
    let bitstream_path = info.board.and_then(|board| {
        let candidate = board_bin_path(&build_dir, board);
        candidate
            .is_file()
            .then_some(candidate.display().to_string())
    });
    let reports = info
        .board
        .map(|board| read_build_reports(&build_dir, board, None));
    let timing = reports
        .as_ref()
        .and_then(|r| r.timing.as_ref())
        .map(timing_to_json);
    let utilization = reports
        .as_ref()
        .and_then(|r| r.utilization.as_ref())
        .map(utilization_to_json);

    json!({
        "name": info.name,
        "path": info.path.display().to_string(),
        "board": info.board.map(|b| b.name()),
        "top": info.top,
        "files": info.files.iter().map(|file| {
            json!({
                "path": file.path.display().to_string(),
                "role": format!("{:?}", file.role),
                "language": format!("{:?}", file.language),
                "isTop": info.top_file == Some(file.id),
                "isComponent": file.role == alchitry_project::FileRole::Library,
            })
        }).collect::<Vec<_>>(),
        "ipCores": info.ip_cores.iter().map(|core| {
            json!({
                "name": core.name,
                "files": core.files.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            })
        }).collect::<Vec<_>>(),
        "bitstream": {
            "status": freshness,
            "path": bitstream_path,
        },
        "latestBuildReports": {
            "timing": timing,
            "utilization": utilization,
        }
    })
}

pub fn timing_to_json(timing: &alchitry_build::TimingSummary) -> Value {
    timing_to_json_filtered(timing, 25, false, true, None)
}

pub fn timing_to_json_filtered(
    timing: &alchitry_build::TimingSummary,
    max_paths: usize,
    failing_only: bool,
    include_hops: bool,
    module_filter: Option<&str>,
) -> Value {
    let module_needle = module_filter.map(|m| m.to_ascii_lowercase());
    let loc_matches = |loc: &alchitry_build::ResolvedLucidLocation, needle: &str| {
        loc.display.to_ascii_lowercase().contains(needle)
            || loc
                .module
                .as_deref()
                .is_some_and(|m| m.to_ascii_lowercase().contains(needle))
            || loc
                .file
                .as_deref()
                .is_some_and(|f| f.to_ascii_lowercase().contains(needle))
            || loc
                .instance_path
                .iter()
                .any(|inst| inst.to_ascii_lowercase().contains(needle))
    };
    let paths: Vec<Value> = timing
        .paths
        .iter()
        .filter(|path| !failing_only || path.is_failing())
        .filter(|path| {
            let Some(needle) = module_needle.as_deref() else {
                return true;
            };
            path.display_source().to_ascii_lowercase().contains(needle)
                || path
                    .display_destination()
                    .to_ascii_lowercase()
                    .contains(needle)
                || path.source.to_ascii_lowercase().contains(needle)
                || path.destination.to_ascii_lowercase().contains(needle)
                || path
                    .source_lucid
                    .as_ref()
                    .is_some_and(|loc| loc_matches(loc, needle))
                || path
                    .destination_lucid
                    .as_ref()
                    .is_some_and(|loc| loc_matches(loc, needle))
                || path
                    .hops
                    .iter()
                    .filter_map(|hop| hop.lucid.as_ref())
                    .any(|loc| loc_matches(loc, needle))
        })
        .take(max_paths)
        .map(|path| timing_path_to_json(path, include_hops))
        .collect();

    let metrics_json = |m: &alchitry_build::TimingCheckMetrics| {
        json!({
            "worstSlackNs": m.worst_slack_ns,
            "totalNegativeSlackNs": m.total_negative_slack_ns,
            "failingEndpoints": m.failing_endpoints,
            "totalEndpoints": m.total_endpoints,
        })
    };

    json!({
        "status": timing.status.as_str(),
        "constraintsMet": timing.constraints_met,
        "toolchain": timing.toolchain.label(),
        "reportStage": timing.report_stage.label(),
        "marginalWarning": timing.marginal_warning,
        "postRoutePhysOpt": timing.post_route_phys_opt.as_ref().map(|p| json!({
            "ran": p.ran,
            "preWnsNs": p.pre_wns_ns,
            "preWhsNs": p.pre_whs_ns,
            "postWnsNs": p.post_wns_ns,
            "postWhsNs": p.post_whs_ns,
            "closedTiming": p.closed_timing,
        })),
        "wnsNs": timing.wns_ns,
        "tnsNs": timing.tns_ns,
        "whsNs": timing.whs_ns(),
        "wpwsNs": timing.wpws_ns(),
        "periodNs": timing.period_ns,
        "fmaxMhz": timing.estimated_fmax_mhz(),
        "failingEndpoints": timing.total_failing_endpoints(),
        "setup": timing.setup.as_ref().map(metrics_json),
        "hold": timing.hold.as_ref().map(metrics_json),
        "pulseWidth": timing.pulse_width.as_ref().map(metrics_json),
        "clocks": timing.clocks.iter().map(|clock| {
            json!({
                "name": clock.name,
                "periodNs": clock.period_ns,
                "targetMhz": clock.target_mhz(),
                "achievedMhz": clock.estimated_fmax_mhz(),
                "wnsNs": clock.wns_ns,
                "tnsNs": clock.tns_ns,
                "whsNs": clock.whs_ns,
                "thsNs": clock.ths_ns,
                "failingEndpoints": clock.failing_endpoints,
                "totalEndpoints": clock.total_endpoints,
                "constraintsMet": clock.constraints_met,
            })
        }).collect::<Vec<_>>(),
        "clockInteractions": timing.clock_interactions.iter().map(|ci| {
            json!({
                "fromClock": ci.from_clock,
                "toClock": ci.to_clock,
                "wnsNs": ci.wns_ns,
                "tnsNs": ci.tns_ns,
                "failingEndpoints": ci.failing_endpoints,
                "totalEndpoints": ci.total_endpoints,
                "pathRequirementNs": ci.path_requirement_ns,
                "interClockConstraints": ci.inter_clock_constraints,
                "unsafeCdc": ci.unsafe_cdc,
            })
        }).collect::<Vec<_>>(),
        "checkWarnings": timing.check_warnings.iter().map(|w| {
            json!({
                "kind": w.kind,
                "count": w.count,
                "severity": w.severity,
                "summary": w.summary,
            })
        }).collect::<Vec<_>>(),
        "moduleHotspots": timing.module_hotspots.iter().map(|h| {
            json!({
                "instancePath": h.instance_path,
                "moduleName": h.module_name,
                "file": h.file,
                "failingPaths": h.failing_paths,
                "totalPaths": h.total_paths,
                "worstSlackNs": h.worst_slack_ns,
            })
        }).collect::<Vec<_>>(),
        "paths": paths,
        "rawReportPaths": timing.raw_report_paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "checkpointPath": timing.checkpoint_path.as_ref().map(|p| p.display().to_string()),
    })
}

fn timing_path_to_json(path: &alchitry_build::TimingPath, include_hops: bool) -> Value {
    let loc_json = |loc: &alchitry_build::ResolvedLucidLocation| {
        json!({
            "display": loc.display,
            "module": loc.module,
            "instancePath": loc.instance_path,
            "signal": loc.signal,
            "bitIndex": loc.bit_index,
            "file": loc.file,
            "start": loc.start,
            "end": loc.end,
            "confidence": loc.confidence,
        })
    };
    let mut obj = json!({
        "index": path.index,
        "checkType": path.check_type.label(),
        "slackNs": path.slack_ns,
        "requirementNs": path.requirement_ns,
        "launchClock": path.launch_clock,
        "captureClock": path.capture_clock,
        "clockSkewNs": path.clock_skew_ns,
        "clockUncertaintyNs": path.clock_uncertainty_ns,
        "dataPathDelayNs": path.data_path_delay_ns,
        "logicDelayNs": path.logic_delay_ns,
        "routeDelayNs": path.route_delay_ns,
        "logicPercent": path.logic_percent(),
        "routePercent": path.route_percent(),
        "logicLevels": path.logic_levels,
        "maxFanout": path.max_fanout,
        "source": path.source,
        "destination": path.destination,
        "sourceLucid": path.source_lucid.as_ref().map(loc_json),
        "destinationLucid": path.destination_lucid.as_ref().map(loc_json),
        "diagnoses": path.diagnoses.iter().map(|d| json!({
            "kind": d.kind,
            "badge": d.badge,
            "message": d.message,
            "suggestion": d.suggestion,
        })).collect::<Vec<_>>(),
    });
    if include_hops && let Some(map) = obj.as_object_mut() {
        map.insert(
            "hops".to_owned(),
            Value::Array(
                path.hops
                    .iter()
                    .map(|hop| {
                        json!({
                            "kind": hop.kind.label(),
                            "cellType": hop.cell_type,
                            "resource": hop.resource,
                            "location": hop.location,
                            "fanout": hop.fanout,
                            "incrDelayNs": hop.incr_delay_ns,
                            "cumulativeNs": hop.cumulative_ns,
                            "lucid": hop.lucid.as_ref().map(loc_json),
                        })
                    })
                    .collect(),
            ),
        );
    }
    obj
}

pub fn utilization_to_json(utilization: &alchitry_build::UtilizationSummary) -> Value {
    json!({
        "resources": utilization.resources.iter().map(|res| {
            json!({
                "name": res.name,
                "used": res.used,
                "available": res.available,
                "percent": res.percent(),
            })
        }).collect::<Vec<_>>(),
    })
}

fn family_str(family: FpgaFamily) -> &'static str {
    match family {
        FpgaFamily::Artix7 => "Artix7",
        FpgaFamily::Ice40 => "Ice40",
    }
}

fn toolchain_str(toolchain: Toolchain) -> &'static str {
    match toolchain {
        Toolchain::Vivado => "Vivado",
        Toolchain::IceCube2 => "IceCube2",
    }
}

fn side_str(side: BoardSide) -> &'static str {
    match side {
        BoardSide::Top => "Top",
        BoardSide::Bottom => "Bottom",
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

const LUCID_V2_REFERENCE: &str = r#"# Lucid V2, ACF & Alchitry Testbench Reference

## Lucid V2 Quick Reference
- **No semicolons required** at the end of statements in Lucid V2 (unlike Lucid V1).
- **Module declaration:**
  ```lucid
  module counter #(
      WIDTH = 8 : WIDTH > 0
  )(
      input clk,
      input rst,
      output count[WIDTH]
  ) {
      dff ctr[WIDTH](.clk(clk), .rst(rst), #INIT(0))
      sig next_val[WIDTH]

      always {
          next_val = ctr.q + 1
          ctr.d = next_val
          count = ctr.q
      }
  }
  ```
- **Clock/reset groups (`.clk(clk)` blocks):**
  ```lucid
  .clk(clk) {
      edge_detector rise(#RISE(1), #FALL(0))
      .rst(rst) {
          dff state[4]
      }
  }
  ```
- **Signals & registers:**
  - `sig name[W]` — combinational wire (must be driven on every path in `always`).
  - `dff name[W]` — flip-flop; read `name.q`, write `name.d` (retains `name.q` if unassigned).
  - `signed` keyword precedes name/width: `sig signed val[16]`.
  - Constants & enums: `const MAX = 100`, `enum States { IDLE, RUN, DONE }` (used via `States.IDLE`).
  - Structs: `struct Packet { valid, data[8] }`.
- **Loops:** Use `repeat(i, COUNT)` (Lucid V2) instead of `for` loops.
- **Bit sizing & literals:** `8hFF`, `4b1010`, `16d1000`, `8x{1b0}` (replication), `c{a, b}` (concatenation), `$clog2(N)`, `$width(sig)`, `$signed(x)`, `$unsigned(x)`.
- **Arrays:** Multidimensional `[OUTER][INNER]`, slice with `[hi:lo]` or `[start+:width]` / `[start-:width]`.

## Lucid HLS (High-Level Synthesis)
- Lucid supports vendor-agnostic imperative HLS via `hls module` (call-and-wait: auto `clk`, `rst`, `start`, `done`, `busy`) and `hls pipeline` (streaming: auto `clk`, `rst`, `in_valid`, `out_valid`, plus optional `#[backpressure]` for `in_ready`/`out_ready`), compiling through Calyx to synthesizable SystemVerilog for Alchitry Cu (iCE40) and Au / Pt (Artix-7).
- Call `get_docs` with `topic: "lucid-hls"` (or read `alchitry://docs/lucid-hls`) for full HLS syntax, `mem` ports, `pipeline for`, `par`, fixed-point (`fixed<I, F>`), floating-point (`float32`, `float16`, `bfloat16`), scheduling/timing attributes, and cocotb testing patterns.

## ACF (Alchitry Constraints Format)
- Always check `get_docs` with `topic: "boards"` and `board` (or `alchitry://boards/{board}`) for valid pin names, banks, and IO standards.
- Basic pin & clock syntax:
  ```acf
  STANDARD(LVCMOS33), SIDE(TOP) {
      pin clk CLOCK FREQUENCY(100MHz)
      pin rst_n RESET
      pin led[0] LED0
      pin button[0] A24 PULLDOWN
  }
  ```

## Alchitry Python Testbenches (cocotb)
- Place test files under `tests/` and register them in the `.alp` project (or use `manage_project` with `action: "scaffold_testbench"`).
- Use `@alchitry.target("<module_name>", PARAM=val)` + `@cocotb.test()`, and wrap `dut` with `io = alchitry.lucid(dut)` for Lucid modules:
  ```python
  import cocotb
  from cocotb.triggers import ClockCycles, ReadOnly
  import alchitry

  @alchitry.target("counter", WIDTH=8)
  @cocotb.test()
  async def test_counter(dut):
      io = alchitry.lucid(dut)
      alchitry.clock(io.clk, "100MHz")
      await alchitry.reset(io.rst, cycles=2, active_low=False, clock=io.clk)
      await ClockCycles(io.clk, 5)
      await ReadOnly()
      assert int(io.count.value) == 5
  ```
"#;

const LUCID_HLS_REFERENCE: &str = r#"# Lucid HLS Reference

Lucid HLS lets you write imperative, cycle-scheduled hardware algorithms directly inside `.luc` files. Modules compile through Calyx to vendor-agnostic, synthesizable SystemVerilog targeting both **Alchitry Cu (iCE40 / Yosys + nextpnr)** and **Alchitry Au / Pt (Artix-7 / Vivado & Yosys)**—no vendor HLS toolchain required.

## Module Forms & Synthesized Control Interfaces

Do **not** manually declare `clk`, `rst`, or handshake ports on HLS modules; the compiler synthesizes them automatically.

### 1. Call-and-Wait (`hls module`)
Best for iterative algorithms (`while`, `for`, `pipeline for`, memories, sub-HLS calls).
- **Auto-synthesized ports:** `input clk`, `input rst`, `input start`, `output done`, `output busy`.
- **Protocol:** Assert `start = 1` for 1 cycle while `busy == 0`; execution runs until `done` pulses `1` for 1 cycle and outputs hold their result. Input ports are read in program order rather than auto-latched on `start`, so capture them into `var`s up front (as below) or hold them stable until consumed.
  ```lucid
  hls module gcd #(
      WIDTH = 16 : WIDTH >= 4
  )(
      input a_in[WIDTH],
      input b_in[WIDTH],
      output res[WIDTH]
  ) {
      var a[WIDTH]
      var b[WIDTH]

      a = a_in
      b = b_in
      while (b != 0) {
          if (a > b) {
              a = a - b
          } else {
              b = b - a
          }
      }
      res = a
  }
  ```

### 2. Streaming Pipeline (`hls pipeline`)
Best for feedforward or streaming dataflow blocks. Pure feedforward pipelines schedule at `II = 1` with automatic SDC stage cutting; stateful/Calyx-backed pipelines (containing loops, memories, `/`, `$sqrt`, or sub-HLS instances) latch inputs on handshake and serialize requests until the internal core finishes.
- **Auto-synthesized ports:** `input clk`, `input rst`, `input in_valid`, `output out_valid`.
- **With `#[backpressure]`:** Also synthesizes `output in_ready` and `input out_ready` using a 2-entry output skid buffer to break combinational ready chains cleanly.
- Data ports may optionally be marked `stream input` / `stream output` (e.g., `float32 stream input x`, `stream output y[16]`); they share the pipeline's `in_valid`/`out_valid` (and optional `in_ready`/`out_ready`) handshake.
  ```lucid
  #[backpressure]
  #[target_freq("100MHz")]
  hls pipeline mac_pipe (
      float32 stream input a,
      float32 stream input b,
      float32 stream input c,
      float32 stream output y
  ) {
      y = a * b + c
  }
  ```

## Declarations & Memories

- **`var` (sequential register):** `var acc[32] = 0`, `signed var x[16]`, `fixed<8, 8> var v`, `float32 var sum`, arrays (`var buf[4][16]`), and structs. Updated imperatively in program order across FSM/pipeline states.
- **`sig` (local storage):** Inside an HLS body, `sig` lowers identically to `var` (synthesized as a sequential register, not a combinational wire); prefer `var` for clarity.
- **`mem` (external memory port):** Declared in the port list as `mem a[DEPTH][WIDTH]`, `signed fixed<8, 8> mem samples[TAPS]`, or `float32 mem vec[N]`. Expands on the module interface into synchronous 1-cycle-read BRAM ports:
  - `output {name}_addr[max($clog2(DEPTH), 1)]`
  - `input {name}_rdata[WIDTH]`
  - `output {name}_wdata[WIDTH]`
  - `output {name}_we`
  - `output {name}_ce`
- **`mem` (local memory):** Declared inside the body (`mem scratch[N][16]`) to synthesize an internal synchronous BRAM/memory.
- **`const`, `enum`, `struct`:** Standard Lucid V2 declarations work inside and alongside HLS modules.

## Control Flow, Loop Pipelining & Parallelism

- **Sequential statements:** No semicolons required; statements execute in order.
- **Branching:** `if (cond) { ... } else { ... }` and `case (expr) { ... }`.
- **Loops:**
  - `while (cond) { ... }` (dynamic trip count).
  - `for (count) { ... }` or `for (i, count [, start [, step]]) { ... }` (note argument order matches Lucid `repeat`: variable, count, optional start, optional step).
  - `repeat (i, count) { ... }` (compile-time unrolled).
  - `pipeline for (i, count [, start [, step]]) { ... }` — modulo-pipelined loop inside `hls module`; schedules overlapping iterations at `II = max(ResMII, RecMII)` (often `II = 1` for BRAM MAC/FIR loops):
    ```lucid
    hls module dot_product #(
        WIDTH = 16 : WIDTH >= 4,
        LEN = 16 : LEN >= 1
    )(
        mem a[LEN][WIDTH],
        mem b[LEN][WIDTH],
        output acc_out[WIDTH * 2]
    ) {
        var acc[WIDTH * 2] = 0
        pipeline for (i, LEN) {
            acc = acc + a[i] * b[i]
        }
        acc_out = acc
    }
    ```
- **Explicit parallelism (`par`):** Run independent statements or sub-calls concurrently in the same schedule region:
  ```lucid
  sq s1 (#W(8))
  sq s2 (#W(8))
  par {
      sx = s1(x)
      sy = s2(y)
  }
  ```
- **Sub-HLS calls:** Instantiate another `hls module` inside an HLS body and invoke it as `res = sub(arg1, ...)` (for single-output modules) or `sub(arg1, ...)` as a statement.

## Fixed-Point & Floating-Point Arithmetic

### Fixed-Point (`fixed<INT, FRAC>`)
- Unsigned `fixed<INT, FRAC>` or signed `signed fixed<INT, FRAC>` (total bit width = `INT + FRAC`).
- Supports real literals (`0.0`, `1.25`, `-0.5`) and automatic binary-point alignment across `+`, `-`, `*`, comparisons, and assignments.
- Compile-time constant helpers: `$fixed_point(val, total_width, frac_bits)`, `$c_fixed_point(...)` (ceil), `$f_fixed_point(...)` (floor).

### Floating-Point (`float32`, `float16`, `bfloat16`)
- IEEE-754 single (`float32`, 32-bit E8M23), half (`float16`, 16-bit E5M10), and brain float (`bfloat16`, 16-bit E8M7).
- Supported operations: `+`, `-`, `*`, `/`, unary `-`, comparisons (`==`, `!=`, `<`, `<=`, `>`, `>=`), and `$sqrt(x)`.
- **Explicit casts required** (no implicit integer↔float or cross-precision float mixing; real literals adopt the peer float type):
  - To float: `$to_float(x)` (`float32`), `$to_float16(x)` (`float16`), `$to_bfloat(x)` (`bfloat16`).
  - From float: `$to_int(x)` / `$to_int(x, WIDTH)` (unsigned, default 32-bit), `$to_signed(x)` / `$to_signed(x, WIDTH)` (signed, default 32-bit), `$to_fixed(x, INT, FRAC)` (signed fixed-point).

## Scheduling & Timing Attributes

Stack attributes (`#[...]`) immediately above `hls module`, `hls pipeline`, or `pipeline for` / `for` loops:

| Attribute | Applies To | Purpose & Values |
| :--- | :--- | :--- |
| `#[backpressure]` | `hls pipeline` | Synthesizes `in_ready`/`out_ready` with a 2-entry output skid buffer. Takes no arguments. |
| `#[ii(N)]` | `pipeline for`, `hls module` | Requests target initiation interval `N >= 1` for modulo-pipelined `pipeline for` loops (inherited from an enclosing `hls module`; defaults to `max(ResMII, RecMII)`). Accepted by the analyzer on `hls pipeline` and plain `for` loops, where feedforward pipelines always target `II = 1`. |
| `#[pipeline(ii = N, depth = M)]` | `pipeline for`, `hls module` | Sets `ii >= 1` (same enforcement as `#[ii(N)]`); `depth >= 1` is currently parsed and validated by the analyzer only. |
| `#[target_freq("125MHz")]` | `hls module`, `hls pipeline` | Overrides `.acf` clock period (default `100MHz` / `10.0 ns`) for timing-driven SDC stage cutting. Accepts Hz integer (e.g., `125_000_000`) or string (`Hz`/`kHz`/`MHz`/`GHz`). |
| `#[clock_margin(0.25)]` | `hls module`, `hls pipeline` | Overrides the default `0.20` (20%) routing-delay margin subtracted from clock period (`0.0 < f < 1.0`). |
| `#[share(true\|false)]` | `hls module`, `hls pipeline` | Enables/disables Calyx hardware resource sharing (`cell-share`) at the root module scope; accepts `true`/`false` or `1`/`0`. (Loop-level `#[share]` and `while` attributes are currently validated by the analyzer only.) |

## Instantiation from RTL & Testing in cocotb

- **From Lucid RTL:** Connect `.clk` and `.rst` via standard connection blocks; HLS modules are monomorphized automatically for each parameter specialization (and SystemVerilog callers receive zero-modification dispatch wrappers).
  ```lucid
  .clk(clk) {
      .rst(rst) {
          gcd u_gcd(#WIDTH(8))
      }
  }
  ```
- **Clock budget:** The project's `.acf` `FREQUENCY(...)` constraint (defaulting to `100MHz` when omitted) and selected board (`Cu` iCE40 vs `Au`/`Pt` Artix-7) automatically drive multiplier selection (shift-add vs DSP) and SDC pipeline stage insertion.
- **Testing `hls module` in cocotb:**
  ```python
  import cocotb
  from cocotb.triggers import RisingEdge, ReadOnly
  import alchitry

  @alchitry.target("gcd", WIDTH=8)
  @cocotb.test()
  async def test_gcd(dut):
      io = alchitry.lucid(dut)
      alchitry.clock(io.clk, "100MHz")
      io.start.value = 0
      await alchitry.reset(io.rst, cycles=2, active_low=False, clock=io.clk)

      io.a_in.value = 108
      io.b_in.value = 72
      io.start.value = 1
      await RisingEdge(io.clk)
      io.start.value = 0

      for _ in range(200):
          await RisingEdge(io.clk)
          await ReadOnly()
          if int(io.done.value) == 1:
              assert int(io.res.value) == 36
              return
      raise AssertionError("timed out waiting for done")
  ```
- **Testing `hls pipeline` in cocotb:** Drive `io.in_valid.value = 1` with input operands (honoring `io.in_ready` and driving `io.out_ready` when `#[backpressure]` is set) and sample outputs on cycles where `io.out_valid.value == 1`.
"#;

const SYSTEMVERILOG_REFERENCE: &str = r#"# SystemVerilog on Alchitry Reference

Alchitry Labs V2 provides first-class IEEE 1800-2017 SystemVerilog (`.sv`, `.v`) and header (`.svh`, `.vh`) support across editing, formatting, `astli` semantic analysis & linting, ACF/XDC/SDC constraints, Vivado/IceCube2/OSS builds, hardware debugging, and simulation.

## Synthesizable Module Conventions
- Prefer ANSI-style parameter and port lists with `logic`, `always_ff`, and `always_comb`:
  ```systemverilog
  module counter #(
      parameter int WIDTH = 8
  ) (
      input  logic             clk,
      input  logic             rst,
      output logic [WIDTH-1:0] count
  );
      always_ff @(posedge clk) begin
          if (rst) begin
              count <= '0;
          end else begin
              count <= count + 1'b1;
          end
      end
  endmodule
  ```
- **Packages & headers:** Register `.sv` packages and `.svh`/`.vh` header files in `sourceFiles` (or create headers with `manage_project` using `kind: "sv_header"`). Alchitry Labs automatically orders packages before consumers across synthesis and simulation and passes include search paths (`-I` / `-include_path`) for `` `include `` directives.
- **Built-in SV components:** Use `Interfaces/register_interface_sv.sv` for flat-port UART register access (`reg_new_cmd`, `reg_write`, `reg_address[31:0]`, `reg_data[31:0]`, `reg_read_data[31:0]`, `reg_drdy`) compatible with Alchitry's Register Interface panel and `register_read`/`register_write` MCP tools without hand-packing Lucid structs.

## Board Ports, Io V2 2D Arrays & Constraints
- **ACF works directly on SystemVerilog tops:** Pin declarations in `.acf` bind directly to top-level SV ports, including multi-dimensional packed and unpacked ports.
- **Alchitry Io V2 2D packed ports:** Standard `Constraints/io_v2.acf` binds `io_led[bank][bit]` and `io_dip[bank][bit]` cleanly to 2D packed SV ports:
  ```systemverilog
  module alchitry_top (
      input  logic            clk,
      input  logic            rst_n,
      output logic [7:0]      led,
      input  logic            usb_rx,
      output logic            usb_tx,
      output logic [2:0][7:0] io_led,
      output logic [7:0]      io_segment,
      output logic [3:0]      io_select,
      input  logic [4:0]      io_button,
      input  logic [2:0][7:0] io_dip
  );
  ```
- **Native `.xdc` / `.sdc` / `.pcf` constraints:** Also supported directly; `create_clock -period <ns>` in native XDC/SDC files automatically feeds clock frequency metadata when no `.acf` clock is present.

## Clock-Domain Crossing (CDC) & Lint Attributes
- Place standard SV attributes immediately above modules, ports, or register declarations:
  - `(* ASYNC_REG = "TRUE" *)` — marks synchronizer flip-flops for Vivado placement and emits scoped XDC properties.
  - `(* alchitry_cdc_max_delay = "src_reg -> sync_ff, 5ns" *)` — emits scoped `set_max_delay -datapath_only` (Vivado `-ref` XDC / Synplify SDC). Supports multiple semicolon-separated rules (`from=..., to=...`).
  - `(* alchitry_false_path = "rst_n -> sync_ff" *)` or bare `(* alchitry_false_path *)` on a signal/port — emits scoped `set_false_path`.
  - `(* astli_allow = "<lint-code>" *)` — suppresses a targeted `astli` lint warning on the annotated item.

## Simulation & Testbenches
- **SystemVerilog testbenches (`tests/*_tb.sv`):** Run natively under Icarus Verilog or Verilator with SHA-256 build caching, parallel execution, automatic waveform capture, enum/FSM decoding, signed signal defaults, and source-mapped assertion failure locations. Call `$finish(0)` on pass and `$fatal(1, "...")` on failure.
- **Python cocotb testbenches (`tests/test_*.py`):** Target SV modules directly with `@alchitry.target("<sv_module>", PARAM=val)` and access DUT ports via `dut.<port>` (or `alchitry.clock` / `alchitry.reset`).
- **Interactive Board Sim:** Works directly on SystemVerilog top modules (plain, parameterized, packed 2D, and unpacked ports).
"#;

const MIXED_HDL_REFERENCE: &str = r#"# Mixed Lucid & SystemVerilog Interop Reference

Alchitry Labs V2 lets Lucid V2, Lucid HLS (`hls module` / `hls pipeline`), and SystemVerilog (`.sv` / `.v`) modules freely instantiate each other in the same `.alp` project—regardless of whether the top module is Lucid or SystemVerilog.

## 1. SystemVerilog Instantiating Lucid Modules & Components
- SystemVerilog modules can directly instantiate any Lucid V2 module, Lucid HLS module, or built-in `.luc` component (such as `reset_conditioner`, `edge_detector`, `uart_rx`, `uart_tx`, `bin_to_dec`, or `multi_seven_seg`) using its normal module name, parameters, and port names:
  ```systemverilog
  reset_conditioner #(.STAGES(4)) u_rst (
      .clk(clk),
      .in (~rst_n),
      .out(rst)
  );

  uart_tx #(.CLK_FREQ(100_000_000), .BAUD(1_000_000)) u_tx (
      .clk     (clk),
      .rst     (rst),
      .tx      (usb_tx),
      .busy    (tx_busy),
      .data    (tx_data),
      .new_data(new_tx_data)
  );
  ```
- **Auto-generated dispatch wrappers:** Because Lucid monomorphizes parameterized modules (e.g., `uart_tx_1`), Alchitry Labs automatically synthesizes a parameterized SystemVerilog wrapper module (`uart_tx`) whenever a SystemVerilog file instantiates a Lucid module—requiring zero manual suffixing or wrapper code.
- **Flat-port convenience:** For Lucid components whose ports use Lucid global structs (such as `register_interface`), prefer the flat-port SV component `Interfaces/register_interface_sv.sv`, or import `lucid_globals` as shown below.

## 2. Sharing Lucid Globals & Structs (`lucid_globals.sv`)
- Lucid `global` blocks containing constants, enums, and structs are automatically translated into a SystemVerilog package `lucid_globals` (`lucid_globals.sv`), which is always ordered first during compilation, simulation, and synthesis.
- Packed Lucid structs are emitted in `lucid_globals` as `typedef struct packed { ... } T_<GlobalName>_<struct_name>;` (e.g., `lucid_globals::T_Register_request` and `lucid_globals::T_Register_response`).

## 3. Lucid Instantiating SystemVerilog Modules
- Lucid modules can directly instantiate `.sv` / `.v` modules declared in project `sourceFiles`, user/library components, or IP core stubs (`*_stub.v` / `*_stub.sv`):
  ```lucid
  sv_alu u_alu (#WIDTH(16))
  always {
      u_alu.a = op_a
      u_alu.b = op_b
      result = u_alu.sum
  }
  ```
- Alchitry's SV adapter elaborates parameterized SV port widths (including `typedef`, `pkg::type`, packed structs, signedness, and unpacked/packed dimensions) via `astli` so Lucid type/width checking, autocompletion, and hover see accurate resolved widths.
- **Bit ordering note:** Standard `[N-1:0]` SV vectors map 1:1 to Lucid `[N]`; multi-dimensional packed arrays `[M-1:0][N-1:0]` map to Lucid `[M][N]`.

## 4. Top Module, Compilation Order, Timing & Waveforms
- **Switching top module:** Use `manage_project` with `action: "set_top"` (accepting a project-relative path or declared Lucid/SV module name).
- **Package ordering:** User SV packages, `lucid_globals.sv`, and dependent modules are topologically sorted automatically for Vivado, IceCube2/Synplify, Yosys/nextpnr, Icarus Verilog, and Verilator.
- **Unified hierarchy, timing & waveforms:**
  - `get_hierarchy` elaborates both Lucid and SystemVerilog instances together and reports resolved parameter-context signal widths across arbitrary `Lucid <-> SV` nesting.
  - `get_timing_report` maps failing paths back to both Lucid `dff`/declarations (via `name_map.json`) and native `.sv` files, providing language-appropriate diagnoses.
  - Waveforms and the Hardware Debugger support mixed hierarchies seamlessly across `Lucid <-> SV` boundaries.
"#;
