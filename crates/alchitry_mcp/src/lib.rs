mod hosted;
mod prompts;
mod protocol;
mod resources;
mod state;
mod tools;

use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, Write},
};

use serde::Deserialize;
use serde_json::{Value, json};

pub use hosted::{
    HostedLimits, HostedMcpServer, HostedRpcOutput, HttpResponse, handle_http_request,
    run_hosted_http,
};
pub use state::McpConfig;

use crate::{
    protocol::{
        INVALID_REQUEST, JSONRPC_VERSION, JsonRpcMessage, JsonRpcResponse, PARSE_ERROR, RpcError,
        negotiate_protocol_version,
    },
    state::ServerState,
};

const SERVER_NAME: &str = "alchitry-mcp";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

const SERVER_INSTRUCTIONS: &str = "\
Alchitry Labs MCP server for Lucid V2, Lucid HLS (`hls module` / `hls pipeline`), SystemVerilog, ACF/XDC/SDC constraints, simulation, waveform inspection, FPGA builds, and optional hardware interaction. \
Call `get_docs` (with `topic: \"lucid-v2\"`, `\"lucid-hls\"`, `\"systemverilog\"`, or `\"mixed-hdl\"`, or read `alchitry://docs/...`) before writing Lucid V2, Lucid HLS, SystemVerilog, mixed-HDL, or testbench code, and use `get_docs` (or `alchitry://boards/{board}` / `alchitry://components` / `alchitry://templates`) for exact pinouts, IO standards, starter templates, and built-in library modules. \
After editing HDL or constraints, run `check_project` and `run_sim`, then inspect failing signals with `waveform_signals` and `waveform_query`.";

pub struct McpServer {
    state: ServerState,
}

impl McpServer {
    pub fn new(config: McpConfig) -> Self {
        Self {
            state: ServerState::new(config),
        }
    }

    pub fn handle_line(&mut self, line: &str) -> Option<JsonRpcResponse> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        let message: JsonRpcMessage = match serde_json::from_str(trimmed) {
            Ok(msg) => msg,
            Err(error) => {
                return Some(JsonRpcResponse::err(
                    Value::Null,
                    PARSE_ERROR,
                    format!("invalid JSON: {error}"),
                ));
            }
        };
        self.handle_message(message)
    }

    pub fn handle_message(&mut self, message: JsonRpcMessage) -> Option<JsonRpcResponse> {
        if let Some(version) = message.jsonrpc.as_deref()
            && version != JSONRPC_VERSION
        {
            return message.id.map(|id| {
                JsonRpcResponse::err(id, INVALID_REQUEST, "jsonrpc field must be \"2.0\"")
            });
        }
        let Some(method) = message.method else {
            // Client response (no method) — nothing to reply to.
            return message.id.map(|id| {
                JsonRpcResponse::err(id, INVALID_REQUEST, "request is missing `method`")
            });
        };

        let Some(id) = message.id else {
            // Notification: never emit a JSON-RPC response.
            self.handle_notification(&method, message.params);
            return None;
        };

        let params = message.params.unwrap_or_else(|| json!({}));
        let response = match self.dispatch_request(&method, params) {
            Ok(result) => JsonRpcResponse::ok(id, result),
            Err(error) => JsonRpcResponse::err(id, error.code, error.message),
        };
        Some(response)
    }

    fn handle_notification(&mut self, _method: &str, _params: Option<Value>) {
        // `notifications/initialized`, `notifications/cancelled`, etc. are accepted silently.
    }

    fn dispatch_request(&mut self, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            "initialize" => {
                let requested = params.get("protocolVersion").and_then(Value::as_str);
                let version = negotiate_protocol_version(requested);
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": {
                        "tools": { "listChanged": false },
                        "resources": { "subscribe": false, "listChanged": false },
                        "prompts": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": SERVER_NAME,
                        "version": SERVER_VERSION
                    },
                    "instructions": SERVER_INSTRUCTIONS
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => {
                let tools = tools::list_tools(self.state.config.allow_hardware);
                Ok(json!({ "tools": tools }))
            }
            "tools/call" => {
                #[derive(Deserialize)]
                struct CallParams {
                    name: String,
                    #[serde(default)]
                    arguments: Value,
                }
                let parsed: CallParams = serde_json::from_value(params).map_err(|error| {
                    RpcError::invalid_params(format!("invalid params: {error}"))
                })?;
                let outcome = tools::call_tool(&mut self.state, &parsed.name, parsed.arguments);
                Ok(outcome.to_mcp_value())
            }
            "resources/list" => Ok(json!({
                "resources": resources::list_resources(),
            })),
            "resources/templates/list" => Ok(json!({
                "resourceTemplates": resources::list_resource_templates(),
            })),
            "resources/read" => {
                #[derive(Deserialize)]
                struct ReadParams {
                    uri: String,
                }
                let parsed: ReadParams = serde_json::from_value(params).map_err(|error| {
                    RpcError::invalid_params(format!("invalid params: {error}"))
                })?;
                let content = resources::read_resource(&mut self.state, &parsed.uri)?;
                Ok(json!({ "contents": [content] }))
            }
            "prompts/list" => Ok(json!({
                "prompts": prompts::list_prompts(),
            })),
            "prompts/get" => {
                #[derive(Deserialize)]
                struct PromptParams {
                    name: String,
                    #[serde(default)]
                    arguments: HashMap<String, String>,
                }
                let parsed: PromptParams = serde_json::from_value(params).map_err(|error| {
                    RpcError::invalid_params(format!("invalid params: {error}"))
                })?;
                prompts::get_prompt(&parsed.name, &parsed.arguments)
            }
            other => Err(RpcError::method_not_found(other)),
        }
    }
}

pub fn run_stdio(config: McpConfig) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let reader = BufReader::new(stdin.lock());
    let writer = stdout.lock();
    run_io(reader, writer, config)
}

pub fn run_io<R: BufRead, W: Write>(
    mut reader: R,
    mut writer: W,
    config: McpConfig,
) -> io::Result<()> {
    let mut server = McpServer::new(config);
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            break;
        }
        if let Some(response) = server.handle_line(&line) {
            let encoded = serde_json::to_string(&response)
                .map_err(|error| io::Error::other(format!("failed to encode response: {error}")))?;
            if let Err(error) = writer
                .write_all(encoded.as_bytes())
                .and_then(|()| writer.write_all(b"\n"))
                .and_then(|()| writer.flush())
            {
                if error.kind() == io::ErrorKind::BrokenPipe {
                    break;
                }
                return Err(error);
            }
        }
    }
    Ok(())
}
