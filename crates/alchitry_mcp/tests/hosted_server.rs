use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    thread,
    time::Duration,
};

use alchitry_mcp::{HostedLimits, HostedMcpServer, handle_http_request, run_hosted_http};
use serde_json::{Value, json};

fn post_mcp(server: &HostedMcpServer, payload: Value) -> (u16, Value) {
    let body = serde_json::to_vec(&payload).unwrap();
    let resp = handle_http_request(server, "POST", "/mcp", &body);
    let json = if resp.body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&resp.body).unwrap()
    };
    (resp.status, json)
}

fn call_hosted_tool(server: &HostedMcpServer, id: u64, name: &str, arguments: Value) -> Value {
    let (status, resp) = post_mcp(
        server,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments },
        }),
    );
    assert_eq!(status, 200);
    assert!(resp.get("error").is_none(), "unexpected RPC error: {resp}");
    resp["result"].clone()
}

#[test]
fn hosted_http_routes_and_jsonrpc_lifecycle() {
    let server = HostedMcpServer::default();

    let health = handle_http_request(&server, "GET", "/healthz", b"");
    assert_eq!(health.status, 200);
    let health_json: Value = serde_json::from_slice(&health.body).unwrap();
    assert_eq!(health_json["status"], "ok");
    assert_eq!(health_json["mcpEndpoint"], "/mcp");

    let preflight = handle_http_request(&server, "OPTIONS", "/mcp", b"");
    assert_eq!(preflight.status, 204);

    let sse_get = handle_http_request(&server, "GET", "/mcp", b"");
    assert_eq!(sse_get.status, 405);

    let delete = handle_http_request(&server, "DELETE", "/mcp", b"");
    assert_eq!(delete.status, 204);

    let missing = handle_http_request(&server, "GET", "/nope", b"");
    assert_eq!(missing.status, 404);

    // Initialize
    let (status, init) = post_mcp(
        &server,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-03-26" }
        }),
    );
    assert_eq!(status, 200);
    assert_eq!(init["result"]["serverInfo"]["name"], "alchitry-lucid-mcp");

    // Notification returns 202 Accepted with empty body
    let (notif_status, notif_body) = post_mcp(
        &server,
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
    );
    assert_eq!(notif_status, 202);
    assert_eq!(notif_body, Value::Null);

    // Batch request
    let (batch_status, batch) = post_mcp(
        &server,
        json!([
            { "jsonrpc": "2.0", "id": 10, "method": "ping" },
            { "jsonrpc": "2.0", "method": "notifications/initialized" },
            { "jsonrpc": "2.0", "id": 11, "method": "tools/list", "params": {} }
        ]),
    );
    assert_eq!(batch_status, 200);
    let arr = batch.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["id"], 10);
    assert_eq!(arr[1]["id"], 11);
    let tool_names: Vec<&str> = arr[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        tool_names,
        vec![
            "check_code",
            "format_code",
            "translate_code",
            "inspect_code"
        ]
    );
}

#[test]
fn hosted_check_format_translate_and_inspect_inline_lucid_and_acf() {
    let server = HostedMcpServer::default();

    let top_luc = "\
module alchitry_top (
    input clk,
    input rst_n,
    output led[8]
) {
    sig rst
    .clk(clk) {
        reset_conditioner reset_cond
        edge_detector rise(#RISE(1), #FALL(0))
        .rst(rst) {
            dff ctr[8]
        }
    }

    always {
        reset_cond.in = ~rst_n
        rst = reset_cond.out
        rise.in = ctr.q[0]
        ctr.d = ctr.q + 1
        led = c{ctr.q[7:1], rise.out}
    }
}
";
    let pins_acf = "\
STANDARD(LVCMOS33), SIDE(TOP) {
    pin clk CLOCK FREQUENCY(100MHz)
    pin rst_n RESET
    pin led[0] LED0
    pin led[1] LED1
    pin led[2] LED2
    pin led[3] LED3
    pin led[4] LED4
    pin led[5] LED5
    pin led[6] LED6
    pin led[7] LED7
}
";

    // 1. Clean check with built-in components + board pinout validation
    let check_ok = call_hosted_tool(
        &server,
        1,
        "check_code",
        json!({
            "board": "AuV2-35T",
            "top": "alchitry_top",
            "components": [
                "Conditioning/reset_conditioner.luc",
                "Pulses/edge_detector.luc"
            ],
            "files": [
                { "name": "alchitry_top.luc", "text": top_luc },
                { "name": "pins.acf", "text": pins_acf }
            ]
        }),
    );
    assert_eq!(check_ok["isError"], false, "{check_ok}");
    assert_eq!(check_ok["structuredContent"]["ok"], true, "{check_ok}");

    // 2. Catch Lucid semantic error + invalid ACF pin
    let check_bad = call_hosted_tool(
        &server,
        2,
        "check_code",
        json!({
            "board": "AuV2-35T",
            "top": "broken",
            "files": [
                {
                    "name": "broken.luc",
                    "text": "module broken (input clk, output y) {\n    always {\n        y = nonexistent_sig\n    }\n}\n"
                },
                {
                    "name": "bad.acf",
                    "text": "STANDARD(LVCMOS33) {\n    pin clk NOT_A_REAL_PIN\n}\n"
                }
            ]
        }),
    );
    assert_eq!(check_bad["isError"], false);
    assert_eq!(check_bad["structuredContent"]["ok"], false);
    let diags = check_bad["structuredContent"]["diagnostics"]
        .as_array()
        .unwrap();
    assert!(diags.iter().any(|d| {
        d["severity"] == "error"
            && d["message"]
                .as_str()
                .unwrap_or_default()
                .contains("nonexistent_sig")
    }));

    // 3. Format inline Lucid
    let formatted = call_hosted_tool(
        &server,
        3,
        "format_code",
        json!({
            "filename": "adder.luc",
            "text": "module adder (input a[8], input b[8], output sum[8]) {\nalways {\nsum = a + b\n}\n}\n"
        }),
    );
    assert_eq!(formatted["isError"], false, "{formatted}");
    assert_eq!(formatted["structuredContent"]["changed"], true);
    assert!(
        formatted["structuredContent"]["formatted"]
            .as_str()
            .unwrap()
            .contains("    always {")
    );

    // 4. Translate inline Lucid -> SV + NameMap
    let translated = call_hosted_tool(
        &server,
        4,
        "translate_code",
        json!({
            "files": [
                {
                    "name": "adder.luc",
                    "text": "module adder (input a[8], input b[8], output sum[8]) {\n    always {\n        sum = a + b\n    }\n}\n"
                }
            ]
        }),
    );
    assert_eq!(translated["isError"], false, "{translated}");
    assert!(
        translated["structuredContent"]["files"][0]["text"]
            .as_str()
            .unwrap()
            .contains("module adder")
    );
    assert!(translated["structuredContent"]["nameMap"]["modules"].is_array());

    // 5. Inspect hierarchy + scaffold cocotb Python testbench
    let inspected = call_hosted_tool(
        &server,
        5,
        "inspect_code",
        json!({
            "files": [
                {
                    "name": "adder.luc",
                    "text": "module adder (input a[8], input b[8], output sum[8]) {\n    always {\n        sum = a + b\n    }\n}\n"
                }
            ],
            "scaffoldTestbench": "python"
        }),
    );
    assert_eq!(inspected["isError"], false, "{inspected}");
    assert_eq!(inspected["structuredContent"]["topModule"], "adder");
    assert!(
        inspected["structuredContent"]["testbenchTemplate"]["contents"]
            .as_str()
            .unwrap()
            .contains("@alchitry.target(\"adder\")")
    );

    // 6. Lucid HLS reference resource is exposed and readable in hosted mode
    let (list_status, listed) = post_mcp(
        &server,
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "resources/list",
            "params": {}
        }),
    );
    assert_eq!(list_status, 200);
    assert!(
        listed["result"]["resources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|res| res["uri"] == "alchitry://docs/lucid-hls")
    );
    let (hls_status, hls_doc) = post_mcp(
        &server,
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "resources/read",
            "params": { "uri": "alchitry://docs/lucid-hls" }
        }),
    );
    assert_eq!(hls_status, 200);
    assert!(
        hls_doc["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("hls pipeline")
    );
}

#[test]
fn hosted_mode_enforces_stateless_security_boundaries() {
    let server = HostedMcpServer::default();

    // Path traversal rejected
    let traversal = call_hosted_tool(
        &server,
        1,
        "check_code",
        json!({
            "files": [{ "name": "../secret.luc", "text": "module a() {}" }]
        }),
    );
    assert_eq!(traversal["isError"], true);

    // Absolute path rejected
    let abs = call_hosted_tool(
        &server,
        2,
        "check_code",
        json!({
            "files": [{ "name": "/etc/passwd.luc", "text": "module a() {}" }]
        }),
    );
    assert_eq!(abs["isError"], true);

    // Disk-backed resource blocked
    let (_, res) = post_mcp(
        &server,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "resources/read",
            "params": { "uri": "alchitry://project/summary" }
        }),
    );
    assert_eq!(res["error"]["code"], -32602);

    // Local/hardware tools unavailable
    let blocked_tool = call_hosted_tool(&server, 4, "hardware_load", json!({}));
    assert_eq!(blocked_tool["isError"], true);
}

#[test]
fn hosted_tcp_server_handles_requests_and_payload_limits() {
    // Reserve an ephemeral port, then release it immediately for run_hosted_http.
    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = probe.local_addr().unwrap();
    drop(probe);

    let bind = addr.to_string();
    let limits = HostedLimits {
        max_body_bytes: 512,
        ..HostedLimits::default()
    };
    thread::spawn(move || {
        let _ = run_hosted_http(&bind, limits);
    });

    // Wait briefly for listener startup.
    let mut stream = None;
    for _ in 0..40 {
        if let Ok(conn) = TcpStream::connect(addr) {
            stream = Some(conn);
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    let mut conn = stream.expect("hosted server should accept TCP connections");
    let body = r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#;
    let req = format!(
        "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    conn.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    conn.read_to_string(&mut raw).unwrap();
    assert!(raw.starts_with("HTTP/1.1 200 OK\r\n"), "got: {raw}");
    assert!(raw.contains(r#""id":7"#), "got: {raw}");

    // Oversized body must return 413 Payload Too Large.
    let mut conn2 = TcpStream::connect(addr).unwrap();
    let huge = "x".repeat(600);
    let req2 = format!(
        "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        huge.len(),
        huge
    );
    conn2.write_all(req2.as_bytes()).unwrap();
    let mut raw2 = String::new();
    conn2.read_to_string(&mut raw2).unwrap();
    assert!(
        raw2.starts_with("HTTP/1.1 413 Payload Too Large\r\n"),
        "got: {raw2}"
    );
}
