use std::{
    fs,
    io::Cursor,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

use alchitry_mcp::{McpConfig, McpServer, run_io};
use serde_json::{Value, json};

static DIR_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let id = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "alchitry-mcp-test-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rpc(server: &mut McpServer, id: u64, method: &str, params: Value) -> Value {
    let req = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    });
    let resp = server
        .handle_line(&req.to_string())
        .expect("request must produce a response");
    serde_json::to_value(resp).unwrap()
}

fn call_tool(server: &mut McpServer, id: u64, name: &str, arguments: Value) -> Value {
    let resp = rpc(
        server,
        id,
        "tools/call",
        json!({
            "name": name,
            "arguments": arguments,
        }),
    );
    assert!(resp.get("error").is_none(), "unexpected RPC error: {resp}");
    resp["result"].clone()
}

#[test]
fn stdio_protocol_lifecycle_framing_and_errors() {
    let input = [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "test", "version": "1.0" } }
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "ping"
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "nonexistent/method"
        })
        .to_string(),
        "{not valid json".to_owned(),
    ]
    .join("\n")
        + "\n";

    let mut output = Vec::new();
    run_io(Cursor::new(input), &mut output, McpConfig::default()).unwrap();

    let lines: Vec<Value> = String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();

    // Notification must not produce a response: 4 responses for 5 messages.
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0]["id"], 1);
    assert_eq!(lines[0]["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "alchitry-mcp");
    assert!(lines[0]["result"]["capabilities"]["tools"].is_object());
    assert!(lines[0]["result"]["capabilities"]["resources"].is_object());
    assert!(lines[0]["result"]["capabilities"]["prompts"].is_object());

    assert_eq!(lines[1]["id"], 2);
    assert_eq!(lines[1]["result"], json!({}));

    assert_eq!(lines[2]["id"], 3);
    assert_eq!(lines[2]["error"]["code"], -32601);

    assert_eq!(lines[3]["error"]["code"], -32700);
}

#[test]
fn tools_list_gates_mutating_hardware_tools_by_default() {
    let mut safe_server = McpServer::new(McpConfig::default());
    let safe_tools = rpc(&mut safe_server, 1, "tools/list", json!({}))["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert!(safe_tools.contains(&"get_docs".to_owned()));
    assert!(safe_tools.contains(&"check_project".to_owned()));
    assert!(safe_tools.contains(&"waveform_query".to_owned()));
    assert!(safe_tools.contains(&"hardware_boards".to_owned()));
    assert!(!safe_tools.contains(&"hardware_load".to_owned()));
    assert!(!safe_tools.contains(&"register_write".to_owned()));

    // Calling a gated hardware tool directly must still fail cleanly.
    let blocked = call_tool(
        &mut safe_server,
        2,
        "register_write",
        json!({ "address": 0, "value": 42 }),
    );
    assert_eq!(blocked["isError"], true);
    assert!(
        blocked["structuredContent"]["error"]
            .as_str()
            .unwrap()
            .contains("--allow-hardware")
    );

    let mut hw_server = McpServer::new(McpConfig {
        allow_hardware: true,
        ..McpConfig::default()
    });
    let hw_tools = rpc(&mut hw_server, 1, "tools/list", json!({}))["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert!(hw_tools.contains(&"hardware_load".to_owned()));
    assert!(hw_tools.contains(&"register_read".to_owned()));
    assert!(hw_tools.contains(&"register_write".to_owned()));
}

#[test]
fn resources_and_prompts_expose_boards_components_templates_and_docs() {
    let mut server = McpServer::new(McpConfig::default());

    let listed = rpc(&mut server, 1, "resources/list", json!({}))["result"]["resources"].clone();
    assert!(listed.as_array().unwrap().len() >= 5);

    let templates =
        rpc(&mut server, 2, "resources/templates/list", json!({}))["result"]["resourceTemplates"]
            .clone();
    assert_eq!(templates.as_array().unwrap().len(), 2);

    // Boards catalog + specific board pinout
    let boards_res = rpc(
        &mut server,
        3,
        "resources/read",
        json!({ "uri": "alchitry://boards" }),
    );
    let boards_json: Value = serde_json::from_str(
        boards_res["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(boards_json["boards"].as_array().unwrap().len() >= 8);

    let au_v2 = rpc(
        &mut server,
        4,
        "resources/read",
        json!({ "uri": "alchitry://boards/AuV2-35T" }),
    );
    let au_v2_json: Value =
        serde_json::from_str(au_v2["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(au_v2_json["name"], "Alchitry Au V2 35T");
    assert!(!au_v2_json["converters"].as_array().unwrap().is_empty());
    assert!(au_v2_json["ioElementPinout"].is_object());

    // Component catalog + component source
    let comps = rpc(
        &mut server,
        5,
        "resources/read",
        json!({ "uri": "alchitry://components" }),
    );
    let comps_json: Value =
        serde_json::from_str(comps["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    let comp_list = comps_json["components"].as_array().unwrap();
    assert!(!comp_list.is_empty());
    let edge = rpc(
        &mut server,
        6,
        "resources/read",
        json!({ "uri": "alchitry://components/Pulses/edge_detector.luc" }),
    );
    let edge_json: Value =
        serde_json::from_str(edge["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert!(
        edge_json["source"]
            .as_str()
            .unwrap()
            .contains("module edge_detector")
    );

    // Templates + Lucid V2 docs
    let tpl_res = rpc(
        &mut server,
        7,
        "resources/read",
        json!({ "uri": "alchitry://templates" }),
    );
    let tpl_json: Value =
        serde_json::from_str(tpl_res["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert!(!tpl_json["templates"].as_array().unwrap().is_empty());

    let docs = rpc(
        &mut server,
        8,
        "resources/read",
        json!({ "uri": "alchitry://docs/lucid-v2" }),
    );
    let docs_text = docs["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(docs_text.contains("alchitry.lucid(dut)"));
    assert!(docs_text.contains("alchitry://docs/lucid-hls"));

    let hls_docs = rpc(
        &mut server,
        12,
        "resources/read",
        json!({ "uri": "alchitry://docs/lucid-hls" }),
    );
    let hls_text = hls_docs["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(hls_text.contains("hls module"));
    assert!(hls_text.contains("hls pipeline"));
    assert!(hls_text.contains("#[backpressure]"));
    assert!(hls_text.contains("pipeline for"));
    assert!(hls_text.contains("bfloat16"));

    let sv_docs = rpc(
        &mut server,
        13,
        "resources/read",
        json!({ "uri": "alchitry://docs/systemverilog" }),
    );
    let sv_text = sv_docs["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(sv_text.contains("register_interface_sv"));
    assert!(sv_text.contains("alchitry_cdc_max_delay"));

    let mixed_docs = rpc(
        &mut server,
        14,
        "resources/read",
        json!({ "uri": "alchitry://docs/mixed-hdl" }),
    );
    let mixed_text = mixed_docs["result"]["contents"][0]["text"]
        .as_str()
        .unwrap();
    assert!(mixed_text.contains("lucid_globals"));
    assert!(mixed_text.contains("set_top"));

    // Templates expose language ("lucid" and "systemverilog")
    let templates_arr = tpl_json["templates"].as_array().unwrap();
    assert!(templates_arr.iter().any(|t| t["language"] == "lucid"));
    assert!(
        templates_arr
            .iter()
            .any(|t| t["language"] == "systemverilog")
    );

    // Prompts
    let prompts = rpc(&mut server, 9, "prompts/list", json!({}))["result"]["prompts"].clone();
    assert_eq!(prompts.as_array().unwrap().len(), 6);

    let prompt = rpc(
        &mut server,
        10,
        "prompts/get",
        json!({ "name": "write-testbench", "arguments": { "module": "counter" } }),
    );
    assert!(
        prompt["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("counter")
    );

    let sv_prompt = rpc(
        &mut server,
        15,
        "prompts/get",
        json!({ "name": "write-sv-module", "arguments": { "module": "pwm_gen", "board": "AuV2-35T" } }),
    );
    assert!(
        sv_prompt["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("pwm_gen")
    );

    let mixed_prompt = rpc(
        &mut server,
        16,
        "prompts/get",
        json!({ "name": "mix-lucid-and-sv", "arguments": {} }),
    );
    assert!(
        mixed_prompt["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("mixed-hdl")
    );

    let missing_arg = rpc(
        &mut server,
        11,
        "prompts/get",
        json!({ "name": "write-testbench", "arguments": {} }),
    );
    assert_eq!(missing_arg["error"]["code"], -32602);
}

#[test]
fn end_to_end_project_create_check_hierarchy_translate_and_manage() {
    let dir = TempDir::new("project-e2e");
    let mut server = McpServer::new(McpConfig::default());

    // Discover a valid template ID first.
    let tpl_res = rpc(
        &mut server,
        1,
        "resources/read",
        json!({ "uri": "alchitry://templates" }),
    );
    let tpl_json: Value =
        serde_json::from_str(tpl_res["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    let template = tpl_json["templates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| {
            t["compatibleBoards"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b == "Alchitry Au V2 35T")
                && t["requiresMig"] == false
        })
        .expect("expected a non-MIG template compatible with Au V2 35T");
    let template_id = template["id"].as_str().unwrap();

    // 1. Create project from template
    let project_dir = dir.0.join("blink_demo");
    let created = call_tool(
        &mut server,
        2,
        "manage_project",
        json!({
            "action": "create_project",
            "template": template_id,
            "name": "blink_demo",
            "board": "AuV2-35T",
            "destination": project_dir.display().to_string(),
        }),
    );
    assert_eq!(created["isError"], false, "{created}");
    let alp_path = created["structuredContent"]["projectPath"]
        .as_str()
        .unwrap()
        .to_owned();

    // 2. Check project cleanly (and read active project summary resource)
    let checked = call_tool(
        &mut server,
        3,
        "check_project",
        json!({ "project": alp_path }),
    );
    assert_eq!(checked["isError"], false);
    assert_eq!(checked["structuredContent"]["ok"], true, "{checked}");

    let summary_res = rpc(
        &mut server,
        4,
        "resources/read",
        json!({ "uri": "alchitry://project/summary" }),
    );
    let summary_json: Value = serde_json::from_str(
        summary_res["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(summary_json["board"], "Alchitry Au V2 35T");

    // 3. Hierarchy + module declarations
    let hierarchy = call_tool(&mut server, 5, "get_hierarchy", json!({}));
    assert_eq!(hierarchy["isError"], false);
    let top_name = hierarchy["structuredContent"]["topModule"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        hierarchy["structuredContent"]["modules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == top_name)
    );

    // 4. Translate Lucid -> SystemVerilog with name map
    let translated = call_tool(
        &mut server,
        6,
        "translate_to_sv",
        json!({ "includeNameMap": true }),
    );
    assert_eq!(translated["isError"], false, "{translated}");
    assert!(
        !translated["structuredContent"]["files"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(translated["structuredContent"]["nameMap"]["modules"].is_array());

    // 5. Add a built-in component + create a new Lucid module + scaffold testbench
    let added = call_tool(
        &mut server,
        7,
        "manage_project",
        json!({
            "action": "add_component",
            "components": ["Pulses/edge_detector.luc"],
        }),
    );
    assert_eq!(added["isError"], false, "{added}");

    let new_mod = call_tool(
        &mut server,
        8,
        "manage_project",
        json!({
            "action": "create_file",
            "path": "source/adder.luc",
            "kind": "lucid",
            "contents": "module adder (\ninput a[8],\ninput b[8],\noutput sum[8]\n) {\nalways {\nsum = a + b\n}\n}\n",
        }),
    );
    assert_eq!(new_mod["isError"], false, "{new_mod}");

    // Format the newly created file
    let formatted = call_tool(
        &mut server,
        9,
        "manage_project",
        json!({
            "action": "format_file",
            "path": "source/adder.luc",
            "write": true,
        }),
    );
    assert_eq!(formatted["isError"], false, "{formatted}");

    // Scaffold a Python testbench for `adder`
    let tb = call_tool(
        &mut server,
        10,
        "manage_project",
        json!({
            "action": "scaffold_testbench",
            "module": "adder",
            "language": "python",
            "write": true,
        }),
    );
    assert_eq!(tb["isError"], false, "{tb}");
    assert!(
        tb["structuredContent"]["contents"]
            .as_str()
            .unwrap()
            .contains("@alchitry.target(\"adder\")")
    );

    // Introduce an intentional error and confirm structured diagnostics report line/column
    let broken_file = project_dir.join("source/adder.luc");
    fs::write(
        &broken_file,
        "module adder (input a[8], output sum[8]) {\n    always {\n        sum = missing_signal\n    }\n}\n",
    )
    .unwrap();
    let bad_check = call_tool(&mut server, 11, "check_project", json!({}));
    assert_eq!(bad_check["isError"], false);
    assert_eq!(bad_check["structuredContent"]["ok"], false);
    let diags = bad_check["structuredContent"]["diagnostics"]
        .as_array()
        .unwrap();
    assert!(diags.iter().any(|d| {
        d["severity"] == "error"
            && d["line"].as_u64().unwrap_or(0) == 3
            && d["message"]
                .as_str()
                .unwrap_or_default()
                .contains("missing_signal")
    }));
}

#[test]
fn waveform_signals_and_query_parse_vcd_transitions_samples_and_x_detection() {
    let dir = TempDir::new("waveform");
    let vcd_path = dir.0.join("demo.vcd");
    let vcd = "\
$timescale 1ns $end
$scope module top $end
$var wire 1 ! clk $end
$var wire 8 \" count [7:0] $end
$upscope $end
$enddefinitions $end
#0
0!
b00000000 \"
#5
1!
b00000001 \"
#10
0!
#15
1!
b00001010 \"
#20
0!
bxxxxxxxx \"
#25
1!
";
    fs::write(&vcd_path, vcd).unwrap();

    let mut server = McpServer::new(McpConfig::default());
    let sigs = call_tool(
        &mut server,
        1,
        "waveform_signals",
        json!({ "trace": vcd_path.display().to_string() }),
    );
    assert_eq!(sigs["isError"], false, "{sigs}");
    let sig_list = sigs["structuredContent"]["signals"].as_array().unwrap();
    assert!(sig_list.iter().any(|s| s["name"] == "clk"));
    assert!(sig_list.iter().any(|s| s["name"] == "count"));

    let query = call_tool(
        &mut server,
        2,
        "waveform_query",
        json!({
            "trace": vcd_path.display().to_string(),
            "signals": ["count", "missing_sig"],
            "startPs": 0,
            "endPs": 25_000,
            "sampleTimesPs": [5_000, 15_000],
            "radix": "dec",
            "findXOrZ": true,
        }),
    );
    assert_eq!(query["isError"], false, "{query}");
    assert_eq!(
        query["structuredContent"]["notFound"],
        json!(["missing_sig"])
    );
    let count_res = &query["structuredContent"]["signals"][0];
    assert_eq!(count_res["name"], "count");
    assert_eq!(count_res["samples"][0]["value"], "1");
    assert_eq!(count_res["samples"][1]["value"], "10");
    assert_eq!(count_res["firstXPs"], 20_000);
}

#[test]
fn build_status_board_sim_list_and_toolchain_status_work_without_hardware() {
    let mut server = McpServer::new(McpConfig::default());

    let tc = call_tool(&mut server, 1, "toolchain_status", json!({}));
    assert_eq!(tc["isError"], false, "{tc}");
    assert!(tc["structuredContent"]["platform"].is_string());

    let builds = call_tool(&mut server, 2, "build_status", json!({}));
    assert_eq!(builds["isError"], false);
    assert_eq!(builds["structuredContent"]["builds"], json!([]));

    let missing_build = call_tool(
        &mut server,
        3,
        "build_cancel",
        json!({ "buildId": "build-999" }),
    );
    assert_eq!(missing_build["isError"], true);

    let sims = call_tool(&mut server, 4, "board_sim", json!({ "action": "list" }));
    assert_eq!(sims["isError"], false);
    assert_eq!(sims["structuredContent"]["sessions"], json!([]));
}

#[test]
fn get_timing_report_returns_structured_timing_summary_and_filters_paths() {
    let dir = TempDir::new("timing-report");
    let src_dir = dir.0.join("source");
    let build_dir = dir.0.join("build");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&build_dir).unwrap();
    fs::write(src_dir.join("top.luc"), "module top () {}\n").unwrap();
    let project_path = dir.0.join("project.alp");
    fs::write(
        &project_path,
        r#"{"project":{"type":"V1.3","projectName":"Timing MCP","board":"Alchitry Au","sourceFiles":[{"file":{"type":"DiskFile","path":"source/top.luc"},"top":true}]}}"#,
    )
    .unwrap();
    fs::write(
        build_dir.join("timing_summary_routed.rpt"),
        "WNS(ns): 0.12 TNS(ns): 0.0 WHS(ns): 0.04 THS(ns): 0.0",
    )
    .unwrap();
    fs::write(
        build_dir.join("alchitry_timing_meta.json"),
        r#"{"post_route_phys_opt_ran":true,"pre_wns_ns":-0.20,"pre_whs_ns":0.05,"post_wns_ns":0.12,"post_whs_ns":0.04,"closed_timing":true}"#,
    )
    .unwrap();

    let mut server = McpServer::new(McpConfig {
        default_project: Some(project_path),
        ..McpConfig::default()
    });
    let tools = rpc(&mut server, 1, "tools/list", json!({}))["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert!(tools.contains(&"get_timing_report".to_owned()));

    let res = call_tool(
        &mut server,
        2,
        "get_timing_report",
        json!({ "maxPaths": 5, "failingOnly": false }),
    );
    assert_eq!(res["isError"], false, "{res}");
    let sc = &res["structuredContent"];
    assert_eq!(sc["board"], "Alchitry Au");
    assert_eq!(sc["timing"]["status"], "met_with_warning");
    assert_eq!(sc["timing"]["constraintsMet"], true);
    assert!(sc["timing"]["marginalWarning"].is_string());

    // Now test name_map demangling when a leaf module precedes `top` in `name_map.json`
    // and `module` filter queries by Lucid module name (`top` and `alu_core`).
    let build_src_dir = build_dir.join("source");
    fs::create_dir_all(&build_src_dir).unwrap();
    fs::write(
        build_src_dir.join("name_map.json"),
        serde_json::to_string(&json!({
            "modules": [
                {
                    "lucid_module": "alu_core",
                    "lucid_file": "source/alu_core.luc",
                    "sv_module": "alu_core",
                    "sv_file": "alu_core.sv",
                    "signals": [
                        {"lucid_name": "acc.q", "sv_name": "D_acc_q", "kind": "DffQ", "start": 10, "end": 15}
                    ],
                    "instances": []
                },
                {
                    "lucid_module": "top",
                    "lucid_file": "source/top.luc",
                    "sv_module": "top",
                    "sv_file": "top.sv",
                    "signals": [
                        {"lucid_name": "cnt.q", "sv_name": "D_cnt_q", "kind": "DffQ", "start": 20, "end": 25}
                    ],
                    "instances": [
                        {"lucid_name": "u0", "sv_name": "u0", "lucid_module": "alu_core", "sv_module": "alu_core", "array_dims": 0, "start": 40, "end": 42}
                    ]
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        build_dir.join("timing_summary_routed.rpt"),
        "\
WNS(ns): -0.50 TNS(ns): -0.80 WHS(ns): 0.05 THS(ns): 0.0

Slack (VIOLATED) : -0.500ns (required time - arrival time)
  Source: D_cnt_q_reg[0]/C
  Destination: D_cnt_q_reg[7]/D
  Path Type: Setup (Max at Slow Process Corner)
  Data Path Delay: 10.500ns (logic 4.000ns (38.1%) route 6.500ns (61.9%))

Slack (VIOLATED) : -0.300ns (required time - arrival time)
  Source: u0/D_acc_q_reg[0]/C
  Destination: u0/D_acc_q_reg[3]/D
  Path Type: Setup (Max at Slow Process Corner)
  Data Path Delay: 10.300ns (logic 3.500ns (34.0%) route 6.800ns (66.0%))
",
    )
    .unwrap();
    let _ = fs::remove_file(build_dir.join("alchitry_timing_meta.json"));

    let by_top = call_tool(
        &mut server,
        3,
        "get_timing_report",
        json!({ "module": "top" }),
    );
    assert_eq!(by_top["isError"], false, "{by_top}");
    let top_paths = by_top["structuredContent"]["timing"]["paths"]
        .as_array()
        .unwrap();
    assert_eq!(
        top_paths.len(),
        1,
        "expected top module path: {top_paths:?}"
    );
    assert_eq!(top_paths[0]["sourceLucid"]["display"], "cnt.q[0]");

    let by_submod = call_tool(
        &mut server,
        4,
        "get_timing_report",
        json!({ "module": "alu_core" }),
    );
    assert_eq!(by_submod["isError"], false, "{by_submod}");
    let sub_paths = by_submod["structuredContent"]["timing"]["paths"]
        .as_array()
        .unwrap();
    assert_eq!(
        sub_paths.len(),
        1,
        "expected alu_core module path when instance is named u0: {sub_paths:?}"
    );
    assert_eq!(sub_paths[0]["sourceLucid"]["display"], "u0.acc.q[0]");
}

#[test]
fn get_docs_tool_exposes_lucid_hls_and_catalogs() {
    let mut server = McpServer::new(McpConfig::default());

    let topics = call_tool(&mut server, 1, "get_docs", json!({}));
    assert_eq!(topics["isError"], false, "{topics}");
    assert_eq!(
        topics["structuredContent"]["topics"]
            .as_array()
            .unwrap()
            .len(),
        7
    );

    let hls = call_tool(&mut server, 2, "get_docs", json!({ "topic": "lucid-hls" }));
    assert_eq!(hls["isError"], false, "{hls}");
    let hls_text = hls["structuredContent"]["content"].as_str().unwrap();
    assert!(hls_text.contains("hls module"));
    assert!(hls_text.contains("hls pipeline"));

    let sv_doc = call_tool(
        &mut server,
        7,
        "get_docs",
        json!({ "topic": "systemverilog" }),
    );
    assert_eq!(sv_doc["isError"], false, "{sv_doc}");
    assert!(
        sv_doc["structuredContent"]["content"]
            .as_str()
            .unwrap()
            .contains("register_interface_sv")
    );

    let mixed_doc = call_tool(&mut server, 8, "get_docs", json!({ "topic": "mixed-hdl" }));
    assert_eq!(mixed_doc["isError"], false, "{mixed_doc}");
    assert!(
        mixed_doc["structuredContent"]["content"]
            .as_str()
            .unwrap()
            .contains("lucid_globals")
    );

    let board = call_tool(
        &mut server,
        3,
        "get_docs",
        json!({ "topic": "boards", "board": "AuV2-35T" }),
    );
    assert_eq!(board["isError"], false, "{board}");
    assert_eq!(board["structuredContent"]["name"], "Alchitry Au V2 35T");

    let comp = call_tool(
        &mut server,
        4,
        "get_docs",
        json!({ "topic": "components", "component": "Pulses/edge_detector.luc" }),
    );
    assert_eq!(comp["isError"], false, "{comp}");
    assert!(
        comp["structuredContent"]["source"]
            .as_str()
            .unwrap()
            .contains("module edge_detector")
    );

    let templates = call_tool(&mut server, 5, "get_docs", json!({ "topic": "templates" }));
    assert_eq!(templates["isError"], false, "{templates}");
    assert!(
        !templates["structuredContent"]["templates"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let invalid = call_tool(&mut server, 6, "get_docs", json!({ "topic": "nope" }));
    assert_eq!(invalid["isError"], true);
}

#[test]
fn sv_project_header_format_set_top_and_resolved_hierarchy_widths() {
    let dir = TempDir::new("sv-mcp-e2e");
    let mut server = McpServer::new(McpConfig::default());

    // Find the SystemVerilog Base Project template.
    let templates = call_tool(&mut server, 1, "get_docs", json!({ "topic": "templates" }));
    assert_eq!(templates["isError"], false, "{templates}");
    let sv_template = templates["structuredContent"]["templates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["language"] == "systemverilog" && t["name"] == "Base Project")
        .expect("expected SystemVerilog Base Project template");
    let template_id = sv_template["id"].as_str().unwrap().to_owned();

    // Create a SystemVerilog project from template.
    let project_dir = dir.0.join("sv_demo");
    let created = call_tool(
        &mut server,
        2,
        "manage_project",
        json!({
            "action": "create_project",
            "template": template_id,
            "name": "sv_demo",
            "board": "AuV2-35T",
            "destination": project_dir.display().to_string(),
        }),
    );
    assert_eq!(created["isError"], false, "{created}");

    // Create a .svh header file using kind="sv_header".
    let header = call_tool(
        &mut server,
        3,
        "manage_project",
        json!({
            "action": "create_file",
            "path": "source/defs.svh",
            "kind": "sv_header",
            "contents": "`ifndef DEFS_SVH\n`define DEFS_SVH\n`define SUB_W 12\n`endif\n",
        }),
    );
    assert_eq!(header["isError"], false, "{header}");
    assert!(project_dir.join("source/defs.svh").is_file());

    // Setting a header as top must fail cleanly.
    let bad_top = call_tool(
        &mut server,
        4,
        "manage_project",
        json!({
            "action": "set_top",
            "path": "source/defs.svh",
        }),
    );
    assert_eq!(bad_top["isError"], true);

    // Create a parameterized SV submodule and an alternate SV top instantiating it.
    let sub = call_tool(
        &mut server,
        5,
        "manage_project",
        json!({
            "action": "create_file",
            "path": "source/param_reg.sv",
            "kind": "sv",
            "contents": "module param_reg #(parameter int W = 4) (input logic clk, input logic [W-1:0] d, output logic [W-1:0] q);\nalways_ff @(posedge clk) q <= d;\nendmodule\n",
        }),
    );
    assert_eq!(sub["isError"], false, "{sub}");

    // Format the SV file via manage_project(action="format_file").
    let formatted = call_tool(
        &mut server,
        6,
        "manage_project",
        json!({
            "action": "format_file",
            "path": "source/param_reg.sv",
            "write": true,
        }),
    );
    assert_eq!(formatted["isError"], false, "{formatted}");

    let alt_top = call_tool(
        &mut server,
        7,
        "manage_project",
        json!({
            "action": "create_file",
            "path": "source/alt_top.sv",
            "kind": "sv",
            "contents": "\
`include \"defs.svh\"
module alt_top (
    input  logic       clk,
    input  logic       rst_n,
    output logic [7:0] led,
    input  logic       usb_rx,
    output logic       usb_tx
);
    logic [`SUB_W-1:0] wide_q;
    param_reg #(.W(`SUB_W)) u_reg (
        .clk(clk),
        .d  ({`SUB_W{rst_n}}),
        .q  (wide_q)
    );
    assign led = wide_q[7:0];
    assign usb_tx = usb_rx;
endmodule
",
        }),
    );
    assert_eq!(alt_top["isError"], false, "{alt_top}");

    // Switch top module to `alt_top` via manage_project(action="set_top").
    let switched = call_tool(
        &mut server,
        8,
        "manage_project",
        json!({
            "action": "set_top",
            "module": "alt_top",
        }),
    );
    assert_eq!(switched["isError"], false, "{switched}");
    assert_eq!(
        switched["structuredContent"]["topFile"],
        "source/alt_top.sv"
    );
    assert_eq!(switched["structuredContent"]["topModule"], "alt_top");

    // Verify clean project check and elaborated resolvedWidths in get_hierarchy.
    let checked = call_tool(&mut server, 9, "check_project", json!({}));
    assert_eq!(checked["isError"], false, "{checked}");
    assert_eq!(checked["structuredContent"]["ok"], true, "{checked}");

    let hierarchy = call_tool(&mut server, 10, "get_hierarchy", json!({}));
    assert_eq!(hierarchy["isError"], false, "{hierarchy}");
    assert_eq!(hierarchy["structuredContent"]["topModule"], "alt_top");
    let root = &hierarchy["structuredContent"]["root"];
    assert_eq!(root["resolvedWidths"]["wide_q"], "[12]");
    let u_reg = root["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["instance"] == "u_reg")
        .expect("expected u_reg child in elaborated SV hierarchy");
    assert_eq!(u_reg["module"], "param_reg");
    assert_eq!(u_reg["resolvedWidths"]["q"], "[12]");
}
