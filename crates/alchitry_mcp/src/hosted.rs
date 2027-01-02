use std::{
    collections::{BTreeSet, HashMap},
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use alchitry_diagnostics::Severity;
use alchitry_library::ComponentLibrary;
use alchitry_project::{
    FileRole, Language, Workspace, module_declarations, python_testbench_template,
    system_verilog_testbench_template, warm_primitive_sv_cache,
};
use lucid_sv::TranslateOptions;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    protocol::{
        INVALID_REQUEST, JSONRPC_VERSION, JsonRpcMessage, JsonRpcResponse, PARSE_ERROR,
        PromptArgument, PromptDefinition, PromptMessage, ResourceContent, ResourceDefinition,
        ResourceTemplateDefinition, RpcError, ToolAnnotations, ToolDefinition, ToolOutcome,
        negotiate_protocol_version,
    },
    resources,
    state::{McpConfig, ServerState, parse_board_arg},
    tools::project::{
        diagnostics_payload, hierarchy_node_json, module_decl_json, serialize_diagnostics,
    },
};

const HOSTED_SERVER_NAME: &str = "alchitry-lucid-mcp";
const HOSTED_SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

const HOSTED_INSTRUCTIONS: &str = "\
Hosted, stateless Alchitry Lucid V2, Lucid HLS (`hls module` / `hls pipeline`), SystemVerilog, & ACF code-checking MCP server. \
Call `get_docs` (with `topic: \"lucid-v2\"`, `\"lucid-hls\"`, `\"systemverilog\"`, `\"mixed-hdl\"`, `\"boards\"`, `\"components\"`, or `\"templates\"`) or read `alchitry://docs/...` before writing Lucid V2, Lucid HLS, SystemVerilog, mixed-HDL, or testbench code, and use `get_docs` (or `alchitry://boards/{board}` / `alchitry://components`) for exact pinouts, IO standards, and built-in library components. \
Pass inline source files to `check_code`, `format_code`, `translate_code`, and `inspect_code` to validate and refine Lucid V2, Lucid HLS, SystemVerilog, and ACF code without local tools.";

#[derive(Clone, Copy, Debug)]
pub struct HostedLimits {
    pub max_body_bytes: usize,
    pub max_files: usize,
    pub max_file_bytes: usize,
    pub max_concurrent_requests: usize,
    pub io_timeout: Duration,
}

impl Default for HostedLimits {
    fn default() -> Self {
        Self {
            max_body_bytes: 512 * 1024,
            max_files: 32,
            max_file_bytes: 256 * 1024,
            max_concurrent_requests: 32,
            io_timeout: Duration::from_secs(15),
        }
    }
}

#[derive(Clone, Debug)]
pub struct HostedMcpServer {
    limits: HostedLimits,
}

impl Default for HostedMcpServer {
    fn default() -> Self {
        Self::new(HostedLimits::default())
    }
}

impl HostedMcpServer {
    pub fn new(limits: HostedLimits) -> Self {
        Self { limits }
    }

    pub fn handle_json_payload(&self, body: &str) -> HostedRpcOutput {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return HostedRpcOutput::Response(
                serde_json::to_value(JsonRpcResponse::err(
                    Value::Null,
                    PARSE_ERROR,
                    "empty request body",
                ))
                .unwrap_or(Value::Null),
            );
        }

        let parsed: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(error) => {
                return HostedRpcOutput::Response(
                    serde_json::to_value(JsonRpcResponse::err(
                        Value::Null,
                        PARSE_ERROR,
                        format!("invalid JSON: {error}"),
                    ))
                    .unwrap_or(Value::Null),
                );
            }
        };

        if let Value::Array(items) = parsed {
            if items.is_empty() {
                return HostedRpcOutput::Response(
                    serde_json::to_value(JsonRpcResponse::err(
                        Value::Null,
                        INVALID_REQUEST,
                        "empty JSON-RPC batch",
                    ))
                    .unwrap_or(Value::Null),
                );
            }
            if items.len() > 16 {
                return HostedRpcOutput::Response(
                    serde_json::to_value(JsonRpcResponse::err(
                        Value::Null,
                        INVALID_REQUEST,
                        "JSON-RPC batch exceeds maximum of 16 messages",
                    ))
                    .unwrap_or(Value::Null),
                );
            }
            let mut responses = Vec::new();
            for item in items {
                let response = match serde_json::from_value::<JsonRpcMessage>(item) {
                    Ok(msg) => self.handle_message(msg),
                    Err(error) => Some(JsonRpcResponse::err(
                        Value::Null,
                        INVALID_REQUEST,
                        format!("invalid JSON-RPC message: {error}"),
                    )),
                };
                if let Some(resp) = response
                    && let Ok(val) = serde_json::to_value(resp)
                {
                    responses.push(val);
                }
            }
            if responses.is_empty() {
                HostedRpcOutput::Accepted
            } else {
                HostedRpcOutput::Response(Value::Array(responses))
            }
        } else {
            let response = match serde_json::from_value::<JsonRpcMessage>(parsed) {
                Ok(msg) => self.handle_message(msg),
                Err(error) => Some(JsonRpcResponse::err(
                    Value::Null,
                    INVALID_REQUEST,
                    format!("invalid JSON-RPC message: {error}"),
                )),
            };
            match response {
                Some(resp) => {
                    HostedRpcOutput::Response(serde_json::to_value(resp).unwrap_or(Value::Null))
                }
                None => HostedRpcOutput::Accepted,
            }
        }
    }

    pub fn handle_message(&self, message: JsonRpcMessage) -> Option<JsonRpcResponse> {
        if let Some(version) = message.jsonrpc.as_deref()
            && version != JSONRPC_VERSION
        {
            return message.id.map(|id| {
                JsonRpcResponse::err(id, INVALID_REQUEST, "jsonrpc field must be \"2.0\"")
            });
        }
        let Some(method) = message.method else {
            return message.id.map(|id| {
                JsonRpcResponse::err(id, INVALID_REQUEST, "request is missing `method`")
            });
        };
        let Some(id) = message.id else {
            // Notification: accepted with HTTP 202 and empty body.
            return None;
        };

        let params = message.params.unwrap_or_else(|| json!({}));
        let response = match self.dispatch_request(&method, params) {
            Ok(result) => JsonRpcResponse::ok(id, result),
            Err(error) => JsonRpcResponse::err(id, error.code, error.message),
        };
        Some(response)
    }

    fn dispatch_request(&self, method: &str, params: Value) -> Result<Value, RpcError> {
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
                        "name": HOSTED_SERVER_NAME,
                        "version": HOSTED_SERVER_VERSION
                    },
                    "instructions": HOSTED_INSTRUCTIONS
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": hosted_tools() })),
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
                let args = if parsed.arguments.is_null() {
                    json!({})
                } else {
                    parsed.arguments
                };
                let outcome = self.call_tool(&parsed.name, args);
                Ok(outcome.to_mcp_value())
            }
            "resources/list" => Ok(json!({ "resources": hosted_resources() })),
            "resources/templates/list" => {
                Ok(json!({ "resourceTemplates": hosted_resource_templates() }))
            }
            "resources/read" => {
                #[derive(Deserialize)]
                struct ReadParams {
                    uri: String,
                }
                let parsed: ReadParams = serde_json::from_value(params).map_err(|error| {
                    RpcError::invalid_params(format!("invalid params: {error}"))
                })?;
                let content = read_hosted_resource(&parsed.uri)?;
                Ok(json!({ "contents": [content] }))
            }
            "prompts/list" => Ok(json!({ "prompts": hosted_prompts() })),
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
                get_hosted_prompt(&parsed.name, &parsed.arguments)
            }
            other => Err(RpcError::method_not_found(other)),
        }
    }

    fn call_tool(&self, name: &str, args: Value) -> ToolOutcome {
        match name {
            "get_docs" => self.tool_get_docs(args),
            "check_code" => self.tool_check_code(args),
            "format_code" => self.tool_format_code(args),
            "translate_code" => self.tool_translate_code(args),
            "inspect_code" => self.tool_inspect_code(args),
            other => ToolOutcome::error(format!(
                "unknown tool '{other}'; available hosted tools: get_docs, check_code, format_code, translate_code, inspect_code"
            )),
        }
    }

    fn tool_get_docs(&self, args: Value) -> ToolOutcome {
        resources::call_get_docs_tool_stateless(args)
    }

    fn tool_check_code(&self, args: Value) -> ToolOutcome {
        let args: InlineCheckArgs = match serde_json::from_value(args) {
            Ok(parsed) => parsed,
            Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
        };
        let mut workspace = match self.build_inline_workspace(
            &args.files,
            args.board.as_deref(),
            args.top.as_deref(),
            &args.components,
            args.include_dependencies,
        ) {
            Ok(ws) => ws,
            Err(error) => return ToolOutcome::error(error),
        };
        workspace.set_lint_enabled(args.lint);
        let diagnostics = workspace.diagnostics();
        ToolOutcome::ok(diagnostics_payload(&workspace, &diagnostics))
    }

    fn tool_format_code(&self, args: Value) -> ToolOutcome {
        let args: FormatCodeArgs = match serde_json::from_value(args) {
            Ok(parsed) => parsed,
            Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
        };
        if args.text.len() > self.limits.max_file_bytes {
            return ToolOutcome::error(format!(
                "file exceeds maximum size of {} bytes",
                self.limits.max_file_bytes
            ));
        }
        let filename = args.filename.as_deref().unwrap_or("module.luc");
        let sanitized = match sanitize_virtual_path(filename) {
            Ok(path) => path,
            Err(error) => return ToolOutcome::error(error),
        };
        let mut workspace = Workspace::new();
        let file_id = match workspace.upsert_file(&sanitized, args.text.clone(), FileRole::Source) {
            Ok(id) => id,
            Err(error) => {
                return ToolOutcome::error(format!("unsupported file '{filename}': {error}"));
            }
        };
        let formatted = match workspace.format(file_id) {
            Ok(text) => text,
            Err(error) => return ToolOutcome::error(format!("format failed: {error}")),
        };
        ToolOutcome::ok(json!({
            "filename": sanitized.display().to_string(),
            "changed": formatted != args.text,
            "formatted": formatted,
        }))
    }

    fn tool_translate_code(&self, args: Value) -> ToolOutcome {
        let args: InlineTranslateArgs = match serde_json::from_value(args) {
            Ok(parsed) => parsed,
            Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
        };
        let mut workspace = match self.build_inline_workspace(
            &args.files,
            args.board.as_deref(),
            args.top.as_deref(),
            &args.components,
            args.include_dependencies,
        ) {
            Ok(ws) => ws,
            Err(error) => return ToolOutcome::error(error),
        };
        let diagnostics = workspace.diagnostics();
        if diagnostics.iter().any(|d| d.severity == Severity::Error) {
            return ToolOutcome::error_with(json!({
                "error": "code has analysis errors; fix them before translating",
                "diagnostics": serialize_diagnostics(&workspace, &diagnostics),
            }));
        }
        let translation = workspace.translate_with(&TranslateOptions {
            simulation: args.simulation,
            ..Default::default()
        });
        let trans_errors = translation
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error);

        let files: Vec<Value> = translation
            .files
            .iter()
            .filter(|file| {
                let Some(filter) = args.module.as_deref() else {
                    return true;
                };
                let stem = Path::new(&file.name)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&file.name);
                stem == filter
                    || file.name == filter
                    || translation
                        .name_map
                        .modules
                        .iter()
                        .any(|m| m.lucid_module == filter && m.sv_file == file.name)
            })
            .map(|file| {
                json!({
                    "name": file.name,
                    "text": file.text,
                })
            })
            .collect();

        let mut payload = json!({
            "ok": !trans_errors,
            "simulation": args.simulation,
            "files": files,
            "diagnostics": serialize_diagnostics(&workspace, &translation.diagnostics),
        });
        if args.include_name_map {
            payload["nameMap"] = serde_json::to_value(&translation.name_map).unwrap_or(Value::Null);
        }
        if trans_errors {
            ToolOutcome::error_with(payload)
        } else {
            ToolOutcome::ok(payload)
        }
    }

    fn tool_inspect_code(&self, args: Value) -> ToolOutcome {
        let args: InlineInspectArgs = match serde_json::from_value(args) {
            Ok(parsed) => parsed,
            Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
        };
        let mut workspace = match self.build_inline_workspace(
            &args.files,
            args.board.as_deref(),
            args.top.as_deref(),
            &args.components,
            args.include_dependencies,
        ) {
            Ok(ws) => ws,
            Err(error) => return ToolOutcome::error(error),
        };
        let file_metas: Vec<_> = workspace
            .files()
            .filter(|file| {
                matches!(file.language, Language::Lucid | Language::SystemVerilog)
                    && !matches!(file.role, FileRole::Primitive)
            })
            .map(|file| (file.id, file.path.clone(), file.role))
            .collect();
        let hierarchy = workspace.design_hierarchy_with_resolved_widths();

        let mut modules = Vec::new();
        let mut scaffold = None;
        for (file_id, path, role) in &file_metas {
            for decl in workspace.module_declarations_in_file(*file_id) {
                if let Some(filter) = args.module.as_deref()
                    && decl.name != filter
                {
                    continue;
                }
                if scaffold.is_none()
                    && let Some(lang) = args.scaffold_testbench.as_deref()
                {
                    let matches_target = args.module.as_deref().is_none_or(|m| m == decl.name)
                        && (args.module.is_some()
                            || hierarchy.top_module.as_deref() == Some(decl.name.as_str())
                            || *role == FileRole::Source);
                    if matches_target {
                        let generated = match lang {
                            "python" | "py" => Ok(python_testbench_template(&decl)),
                            "sv" | "systemverilog" => Ok(system_verilog_testbench_template(&decl)),
                            other => Err(format!(
                                "unsupported scaffoldTestbench language '{other}'; expected 'python' or 'sv'"
                            )),
                        };
                        match generated {
                            Ok(code) => {
                                scaffold = Some(json!({
                                    "module": decl.name,
                                    "language": lang,
                                    "contents": code,
                                }));
                            }
                            Err(error) => return ToolOutcome::error(error),
                        }
                    }
                }
                modules.push(module_decl_json(&decl, path, *role));
            }
        }
        modules.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));

        if let Some(filter) = args.module.as_deref()
            && modules.is_empty()
        {
            return ToolOutcome::error(format!(
                "module '{filter}' was not found in provided files"
            ));
        }

        ToolOutcome::ok(json!({
            "topModule": hierarchy.top_module,
            "root": hierarchy
                .root
                .as_ref()
                .map(|node| hierarchy_node_json(&workspace, &hierarchy, node, Some(""))),
            "unreferenced": hierarchy
                .unreferenced
                .iter()
                .map(|node| hierarchy_node_json(&workspace, &hierarchy, node, None))
                .collect::<Vec<_>>(),
            "modules": modules,
            "testbenchTemplate": scaffold,
        }))
    }

    fn build_inline_workspace(
        &self,
        files: &[InlineFile],
        board: Option<&str>,
        top: Option<&str>,
        components: &[String],
        include_dependencies: bool,
    ) -> Result<Workspace, String> {
        if files.is_empty() {
            return Err("`files` must contain at least one source or constraint file".to_owned());
        }
        if files.len() > self.limits.max_files {
            return Err(format!(
                "too many files ({}); maximum allowed is {}",
                files.len(),
                self.limits.max_files
            ));
        }

        let mut workspace = Workspace::new();
        let parsed_board = match board {
            Some(name) => Some(parse_board_arg(name)?),
            None => None,
        };
        if let Some(b) = parsed_board {
            workspace.set_board(Some(b));
        }

        // Load requested built-in components (and transitive dependencies) from embedded library.
        if !components.is_empty() {
            let library = ComponentLibrary::default();
            let catalog = library.catalog();
            let mut to_load = BTreeSet::new();
            for requested in components {
                let entry = catalog.iter().find(|entry| {
                    entry.file == *requested
                        || entry.component.name.eq_ignore_ascii_case(requested)
                        || Path::new(&entry.file)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n == requested)
                });
                let Some(entry) = entry else {
                    return Err(format!(
                        "built-in component '{requested}' not found; read `alchitry://components` for valid paths"
                    ));
                };
                to_load.insert(entry.file.clone());
                if include_dependencies {
                    for dep in &entry.dependencies {
                        to_load.insert(dep.clone());
                    }
                }
            }
            for comp_path in to_load {
                if let Some(entry) = catalog.iter().find(|entry| entry.file == comp_path) {
                    let virtual_path = PathBuf::from("components").join(&entry.file);
                    let _ = workspace.upsert_file(
                        virtual_path,
                        entry.component.text.clone(),
                        FileRole::Library,
                    );
                }
            }
        }

        let mut inferred_top = None;
        let mut total_bytes = 0usize;
        for file in files {
            if file.text.len() > self.limits.max_file_bytes {
                return Err(format!(
                    "file '{}' exceeds maximum size of {} bytes",
                    file.name, self.limits.max_file_bytes
                ));
            }
            total_bytes = total_bytes.saturating_add(file.text.len());
            if total_bytes > self.limits.max_body_bytes {
                return Err(format!(
                    "total source size exceeds maximum of {} bytes",
                    self.limits.max_body_bytes
                ));
            }
            let sanitized = sanitize_virtual_path(&file.name)?;
            let ext = sanitized
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if !matches!(
                ext.as_str(),
                "luc" | "sv" | "v" | "svh" | "vh" | "acf" | "xdc" | "pcf" | "sdc"
            ) {
                return Err(format!(
                    "unsupported file extension for '{}'; expected .luc, .sv, .v, .svh, .vh, .acf, .xdc, .pcf, or .sdc",
                    file.name
                ));
            }
            workspace
                .upsert_file(&sanitized, file.text.clone(), FileRole::Source)
                .map_err(|error| format!("failed to load '{}': {error}", file.name))?;

            if inferred_top.is_none() && matches!(ext.as_str(), "luc" | "sv" | "v") {
                let lang = if ext == "luc" {
                    Language::Lucid
                } else {
                    Language::SystemVerilog
                };
                if let Some(decl) = module_declarations(lang, &sanitized, &file.text).first() {
                    inferred_top = Some(decl.name.clone());
                }
            }
        }

        if let Some(explicit_top) = top {
            workspace.set_top(Some(explicit_top.to_owned()));
        } else if let Some(inferred) = inferred_top {
            workspace.set_top(Some(inferred));
        }

        Ok(workspace)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum HostedRpcOutput {
    Response(Value),
    Accepted,
}

#[derive(Deserialize)]
struct InlineFile {
    name: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InlineCheckArgs {
    files: Vec<InlineFile>,
    board: Option<String>,
    top: Option<String>,
    #[serde(default)]
    components: Vec<String>,
    #[serde(default = "default_true")]
    include_dependencies: bool,
    #[serde(default = "default_true")]
    lint: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FormatCodeArgs {
    text: String,
    filename: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InlineTranslateArgs {
    files: Vec<InlineFile>,
    board: Option<String>,
    top: Option<String>,
    #[serde(default)]
    components: Vec<String>,
    #[serde(default = "default_true")]
    include_dependencies: bool,
    #[serde(default)]
    simulation: bool,
    module: Option<String>,
    #[serde(default = "default_true")]
    include_name_map: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InlineInspectArgs {
    files: Vec<InlineFile>,
    board: Option<String>,
    top: Option<String>,
    #[serde(default)]
    components: Vec<String>,
    #[serde(default = "default_true")]
    include_dependencies: bool,
    module: Option<String>,
    scaffold_testbench: Option<String>,
}

fn default_true() -> bool {
    true
}

fn sanitize_virtual_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("file name must not be empty".to_owned());
    }
    if trimmed.contains('\0') {
        return Err("file name contains NUL byte".to_owned());
    }
    let normalized = trimmed.replace('\\', "/");
    let path = Path::new(&normalized);
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "invalid virtual file path '{raw}': must be a relative path without '..'"
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(format!("invalid virtual file path '{raw}'"));
    }
    Ok(clean)
}

fn hosted_resources() -> Vec<ResourceDefinition> {
    resources::list_resources()
        .into_iter()
        .filter(|res| res.uri != "alchitry://project/summary")
        .collect()
}

fn hosted_resource_templates() -> Vec<ResourceTemplateDefinition> {
    resources::list_resource_templates()
}

fn read_hosted_resource(uri: &str) -> Result<ResourceContent, RpcError> {
    if uri == "alchitry://project/summary" {
        return Err(RpcError::invalid_params(
            "alchitry://project/summary is not available in stateless hosted mode",
        ));
    }
    let mut state = ServerState::new(McpConfig::default());
    resources::read_resource(&mut state, uri)
}

fn hosted_tools() -> Vec<ToolDefinition> {
    let inline_files_schema = json!({
        "type": "array",
        "minItems": 1,
        "items": {
            "type": "object",
            "required": ["name", "text"],
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Relative virtual filename with extension (.luc, .sv, .v, .svh, .vh, .acf, .xdc, .pcf, .sdc), e.g. 'alchitry_top.luc'."
                },
                "text": {
                    "type": "string",
                    "description": "Full source text of the file."
                }
            }
        },
        "description": "Inline HDL and constraint files to analyze together."
    });

    vec![
        resources::get_docs_tool_definition(),
        ToolDefinition {
            name: "check_code",
            description: "Statelessly check inline Lucid V2 (including Lucid HLS `hls module` and `hls pipeline`), SystemVerilog, and ACF constraint files and return structured diagnostics (syntax, width, type, driver, HLS scheduling, and pin/bank/IO-standard checks).",
            input_schema: json!({
                "type": "object",
                "required": ["files"],
                "properties": {
                    "files": inline_files_schema,
                    "board": {
                        "type": "string",
                        "description": "Optional target Alchitry board (e.g. 'AuV2-35T', 'AuV2-50T', 'CuV2', 'Au', 'Cu', 'PtV2-100T') for ACF pin/bank validation and primitive stubs."
                    },
                    "top": {
                        "type": "string",
                        "description": "Optional top module name (inferred from the first module if omitted)."
                    },
                    "components": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional built-in library component paths or names to include (e.g. ['Pulses/edge_detector.luc', 'Constraints/alchitry.acf'])."
                    },
                    "includeDependencies": {
                        "type": "boolean",
                        "default": true,
                        "description": "Automatically include transitive dependencies of requested built-in components."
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
            name: "format_code",
            description: "Format an inline Lucid V2 / Lucid HLS (.luc), SystemVerilog (.sv/.v/.svh/.vh), or ACF (.acf) source file using Alchitry Labs' formatter.",
            input_schema: json!({
                "type": "object",
                "required": ["text"],
                "properties": {
                    "text": {
                        "type": "string",
                        "description": "Source text to format."
                    },
                    "filename": {
                        "type": "string",
                        "default": "module.luc",
                        "description": "Virtual filename used to detect language (.luc, .sv, .v, .svh, .vh, or .acf)."
                    }
                }
            }),
            annotations: ToolAnnotations::read_only(),
        },
        ToolDefinition {
            name: "translate_code",
            description: "Translate inline Lucid V2 and Lucid HLS (`hls module` / `hls pipeline`) files to SystemVerilog and optionally return the Lucid-to-SV signal/module NameMap.",
            input_schema: json!({
                "type": "object",
                "required": ["files"],
                "properties": {
                    "files": inline_files_schema,
                    "board": {
                        "type": "string",
                        "description": "Optional target Alchitry board."
                    },
                    "top": {
                        "type": "string",
                        "description": "Optional top module name."
                    },
                    "components": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional built-in library component paths to include."
                    },
                    "includeDependencies": {
                        "type": "boolean",
                        "default": true,
                        "description": "Automatically include transitive component dependencies."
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
            name: "inspect_code",
            description: "Inspect inline Lucid V2 / Lucid HLS / SV modules to get the elaborated design instantiation hierarchy (with resolved parameter-context widths), module port/parameter declarations (including synthesized HLS handshake ports), and optional Python (cocotb) or SystemVerilog testbench starter code.",
            input_schema: json!({
                "type": "object",
                "required": ["files"],
                "properties": {
                    "files": inline_files_schema,
                    "board": {
                        "type": "string",
                        "description": "Optional target Alchitry board."
                    },
                    "top": {
                        "type": "string",
                        "description": "Optional top module name."
                    },
                    "components": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional built-in library component paths to include."
                    },
                    "includeDependencies": {
                        "type": "boolean",
                        "default": true,
                        "description": "Automatically include transitive component dependencies."
                    },
                    "module": {
                        "type": "string",
                        "description": "Optional module name filter."
                    },
                    "scaffoldTestbench": {
                        "type": "string",
                        "enum": ["python", "sv"],
                        "description": "Optional starter testbench language to generate for the target module."
                    }
                }
            }),
            annotations: ToolAnnotations::read_only(),
        },
    ]
}

fn hosted_prompts() -> Vec<PromptDefinition> {
    vec![
        PromptDefinition {
            name: "check-lucid-code",
            description: "Write and iteratively verify Lucid V2, Lucid HLS, and ACF code using the hosted Alchitry checker.",
            arguments: vec![PromptArgument {
                name: "board",
                description: "Optional Alchitry board name (e.g., AuV2-35T, CuV2).",
                required: false,
            }],
        },
        PromptDefinition {
            name: "check-sv-code",
            description: "Write and iteratively verify SystemVerilog (.sv/.svh), mixed Lucid/SV, and ACF code using the hosted Alchitry checker.",
            arguments: vec![PromptArgument {
                name: "board",
                description: "Optional Alchitry board name (e.g., AuV2-35T, CuV2).",
                required: false,
            }],
        },
        PromptDefinition {
            name: "generate-constraints",
            description: "Generate and validate ACF pin and clock constraints for a Lucid or SystemVerilog top against an Alchitry board pinout.",
            arguments: vec![PromptArgument {
                name: "board",
                description: "Target Alchitry board name (e.g., AuV2-35T, CuV2).",
                required: true,
            }],
        },
        PromptDefinition {
            name: "write-testbench",
            description: "Generate a cocotb Python or SystemVerilog testbench for an inline Lucid/SV module.",
            arguments: vec![PromptArgument {
                name: "language",
                description: "Testbench language: 'python' (default) or 'sv'.",
                required: false,
            }],
        },
    ]
}

fn get_hosted_prompt(name: &str, args: &HashMap<String, String>) -> Result<Value, RpcError> {
    let (description, text) = match name {
        "check-lucid-code" => {
            let board_note = args
                .get("board")
                .map(|b| format!(" targeting board `{b}`"))
                .unwrap_or_default();
            (
                "Author and validate Lucid V2 code".to_owned(),
                format!(
                    "Author and verify Lucid V2 HDL{board_note}.\n\
                     1. Call `get_docs` with `topic: \"lucid-v2\"` (or read `alchitry://docs/lucid-v2`) to ensure modern Lucid V2 syntax (and `topic: \"lucid-hls\"` / `alchitry://docs/lucid-hls` when writing `hls module` or `hls pipeline` blocks, or `topic: \"mixed-hdl\"` when mixing with SystemVerilog).\n\
                     2. Call `get_docs` with `topic: \"components\"` (or read `alchitry://components`) before instantiating built-in components (e.g. `reset_conditioner`, `edge_detector`, `uart_tx`).\n\
                     3. Call `check_code` with all inline files, `board`, and any used built-in `components`.\n\
                     4. Fix all error diagnostics and warnings, then optionally call `format_code` and `translate_code` to confirm clean SystemVerilog output."
                ),
            )
        }
        "check-sv-code" => {
            let board_note = args
                .get("board")
                .map(|b| format!(" targeting board `{b}`"))
                .unwrap_or_default();
            (
                "Author and validate SystemVerilog code".to_owned(),
                format!(
                    "Author and verify synthesizable SystemVerilog HDL{board_note}.\n\
                     1. Call `get_docs` with `topic: \"systemverilog\"` (and `topic: \"mixed-hdl\"` if instantiating Lucid modules/components) to review Alchitry SV conventions, Io V2 2D packed ports, and CDC attributes.\n\
                     2. Call `get_docs` with `topic: \"components\"` before using built-in components (such as `Interfaces/register_interface_sv.sv`, `Conditioning/reset_conditioner.luc`, or `Constraints/alchitry.acf`).\n\
                     3. Call `check_code` with all inline `.sv`/`.svh`/`.luc`/`.acf` files, `board`, and any used built-in `components`.\n\
                     4. Fix all syntax, semantic, width, and `astli` lint diagnostics, then call `format_code` and `inspect_code` to confirm clean formatting and resolved hierarchy widths."
                ),
            )
        }
        "generate-constraints" => {
            let board = args.get("board").ok_or_else(|| {
                RpcError::invalid_params("prompt 'generate-constraints' requires argument 'board'")
            })?;
            (
                format!("Generate ACF constraints for {board}"),
                format!(
                    "Create and validate ACF pin/clock constraints for `{board}`.\n\
                     1. Call `get_docs` with `topic: \"boards\"` and `board: \"{board}\"` (or read `alchitry://boards/{board}`) for valid pin names, banks, VCCO voltages, IO standards, and Io element mappings.\n\
                     2. Call `get_docs` with `topic: \"components\"` (or read `alchitry://components`) to check existing standard constraint components (such as `Constraints/alchitry.acf` or `Constraints/io_v2.acf`).\n\
                     3. Call `check_code` with both the top module (`.luc` or `.sv`) and `.acf` file and `board: \"{board}\"` until zero errors remain."
                ),
            )
        }
        "write-testbench" => {
            let language = args.get("language").map(String::as_str).unwrap_or("python");
            (
                format!("Scaffold a {language} testbench"),
                format!(
                    "Write a thorough {language} testbench for the user's module.\n\
                     1. Call `get_docs` (`topic: \"systemverilog\"` for SV DUTs/testbenches, `topic: \"lucid-v2\"` for Lucid V2/cocotb, or `topic: \"lucid-hls\"` for HLS modules).\n\
                     2. Call `check_code` to verify the DUT compiles cleanly.\n\
                     3. Call `inspect_code` with `scaffoldTestbench: \"{language}\"` to obtain accurate port names, resolved widths, parameter defaults, and starter test code.\n\
                     4. Expand the starter testbench with reset, nominal, and edge-case assertions."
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
        "messages": [PromptMessage::user(text)],
    }))
}

// ---------------------------------------------------------------------------
// Minimal pure-std HTTP/1.1 Streamable HTTP transport for Cloud Run / hosting
// ---------------------------------------------------------------------------

pub struct HttpResponse {
    pub status: u16,
    pub reason: &'static str,
    pub content_type: Option<&'static str>,
    pub body: Vec<u8>,
    pub extra_headers: Vec<(&'static str, &'static str)>,
}

impl HttpResponse {
    fn json(status: u16, reason: &'static str, value: &Value) -> Self {
        let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
        Self {
            status,
            reason,
            content_type: Some("application/json"),
            body,
            extra_headers: Vec::new(),
        }
    }

    fn empty(status: u16, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            content_type: None,
            body: Vec::new(),
            extra_headers: Vec::new(),
        }
    }
}

pub fn handle_http_request(
    server: &HostedMcpServer,
    method: &str,
    raw_path: &str,
    body: &[u8],
) -> HttpResponse {
    let path = raw_path.split('?').next().unwrap_or(raw_path);
    match (method, path) {
        ("OPTIONS", "/" | "/mcp" | "/healthz") => HttpResponse::empty(204, "No Content"),
        ("GET", "/" | "/healthz") => HttpResponse::json(
            200,
            "OK",
            &json!({
                "service": HOSTED_SERVER_NAME,
                "version": HOSTED_SERVER_VERSION,
                "status": "ok",
                "mcpEndpoint": "/mcp",
                "mode": "hosted-stateless-code-check",
                "tools": ["get_docs", "check_code", "format_code", "translate_code", "inspect_code"],
            }),
        ),
        ("GET", "/mcp") => {
            let mut resp = HttpResponse::json(
                405,
                "Method Not Allowed",
                &json!({ "error": "stateless MCP server accepts POST /mcp; SSE GET streams are not enabled" }),
            );
            resp.extra_headers.push(("Allow", "POST, OPTIONS, DELETE"));
            resp
        }
        ("DELETE", "/mcp") => HttpResponse::empty(204, "No Content"),
        ("POST", "/mcp" | "/") => {
            let Ok(text) = std::str::from_utf8(body) else {
                return HttpResponse::json(
                    400,
                    "Bad Request",
                    &json!({ "error": "request body must be valid UTF-8 JSON" }),
                );
            };
            match server.handle_json_payload(text) {
                HostedRpcOutput::Response(value) => HttpResponse::json(200, "OK", &value),
                HostedRpcOutput::Accepted => HttpResponse::empty(202, "Accepted"),
            }
        }
        _ => HttpResponse::json(404, "Not Found", &json!({ "error": "not found" })),
    }
}

pub fn run_hosted_http(bind_addr: &str, limits: HostedLimits) -> io::Result<()> {
    let listener = TcpListener::bind(bind_addr)?;
    // Warm Xilinx/iCE40 primitive stubs in the background so startup probes pass immediately.
    thread::spawn(warm_primitive_sv_cache);

    let server = Arc::new(HostedMcpServer::new(limits));
    let active = Arc::new(AtomicUsize::new(0));

    eprintln!(
        "{HOSTED_SERVER_NAME} v{HOSTED_SERVER_VERSION} listening on http://{bind_addr} (endpoint: /mcp)"
    );

    for incoming in listener.incoming() {
        let stream = match incoming {
            Ok(stream) => stream,
            Err(error) => {
                eprintln!("accept error: {error}");
                continue;
            }
        };

        let prev = active.fetch_add(1, Ordering::AcqRel);
        if prev >= limits.max_concurrent_requests {
            active.fetch_sub(1, Ordering::AcqRel);
            let mut stream = stream;
            let _ = write_http_response(
                &mut stream,
                &HttpResponse::json(
                    503,
                    "Service Unavailable",
                    &json!({ "error": "server busy; retry shortly" }),
                ),
            );
            continue;
        }

        let server_ref = server.clone();
        let active_ref = active.clone();
        thread::spawn(move || {
            let _guard = ActiveGuard(active_ref);
            serve_connection(stream, &server_ref);
        });
    }
    Ok(())
}

struct ActiveGuard(Arc<AtomicUsize>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn serve_connection(mut stream: TcpStream, server: &HostedMcpServer) {
    let _ = stream.set_read_timeout(Some(server.limits.io_timeout));
    let _ = stream.set_write_timeout(Some(server.limits.io_timeout));

    let response = match read_http_request(&stream, server.limits.max_body_bytes) {
        Ok((method, path, body)) => handle_http_request(server, &method, &path, &body),
        Err(ReadHttpError::TooLarge) => HttpResponse::json(
            413,
            "Payload Too Large",
            &json!({
                "error": format!(
                    "request body exceeds limit of {} bytes",
                    server.limits.max_body_bytes
                )
            }),
        ),
        Err(ReadHttpError::BadRequest(msg)) => {
            HttpResponse::json(400, "Bad Request", &json!({ "error": msg }))
        }
        Err(ReadHttpError::Closed) => return,
    };

    let _ = write_http_response(&mut stream, &response);
}

enum ReadHttpError {
    Closed,
    TooLarge,
    BadRequest(String),
}

fn read_http_request(
    stream: &TcpStream,
    max_body_bytes: usize,
) -> Result<(String, String, Vec<u8>), ReadHttpError> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    let n = reader
        .read_line(&mut request_line)
        .map_err(|_| ReadHttpError::Closed)?;
    if n == 0 {
        return Err(ReadHttpError::Closed);
    }
    let mut parts = request_line
        .trim_end_matches(['\r', '\n'])
        .split_whitespace();
    let Some(method) = parts.next() else {
        return Err(ReadHttpError::BadRequest("missing HTTP method".to_owned()));
    };
    let Some(path) = parts.next() else {
        return Err(ReadHttpError::BadRequest("missing HTTP path".to_owned()));
    };
    let method = method.to_owned();
    let path = path.to_owned();

    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    let mut header_count = 0usize;

    loop {
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .map_err(|e| ReadHttpError::BadRequest(format!("header read error: {e}")))?;
        if read == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        header_count += 1;
        if header_count > 128 {
            return Err(ReadHttpError::BadRequest("too many headers".to_owned()));
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            let name_lower = name.trim().to_ascii_lowercase();
            let value_trimmed = value.trim();
            if name_lower == "content-length" {
                let len = value_trimmed
                    .parse::<usize>()
                    .map_err(|_| ReadHttpError::BadRequest("invalid Content-Length".to_owned()))?;
                if len > max_body_bytes {
                    return Err(ReadHttpError::TooLarge);
                }
                content_length = Some(len);
            } else if name_lower == "transfer-encoding"
                && value_trimmed.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
        }
    }

    let body = if is_chunked {
        read_chunked_body(&mut reader, max_body_bytes)?
    } else if let Some(len) = content_length {
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .map_err(|e| ReadHttpError::BadRequest(format!("body read error: {e}")))?;
        buf
    } else {
        Vec::new()
    };

    Ok((method, path, body))
}

fn read_chunked_body<R: BufRead>(
    reader: &mut R,
    max_body_bytes: usize,
) -> Result<Vec<u8>, ReadHttpError> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        let n = reader
            .read_line(&mut size_line)
            .map_err(|e| ReadHttpError::BadRequest(format!("chunk header read error: {e}")))?;
        if n == 0 {
            return Err(ReadHttpError::BadRequest(
                "unexpected EOF in chunked body".to_owned(),
            ));
        }
        let hex = size_line
            .trim()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim();
        let chunk_len = usize::from_str_radix(hex, 16)
            .map_err(|_| ReadHttpError::BadRequest("invalid chunk size".to_owned()))?;
        if chunk_len == 0 {
            // Drain trailing CRLF/trailers.
            let mut trailer = String::new();
            let _ = reader.read_line(&mut trailer);
            break;
        }
        if out.len().saturating_add(chunk_len) > max_body_bytes {
            return Err(ReadHttpError::TooLarge);
        }
        let start = out.len();
        out.resize(start + chunk_len, 0);
        reader
            .read_exact(&mut out[start..])
            .map_err(|e| ReadHttpError::BadRequest(format!("chunk body read error: {e}")))?;
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .map_err(|e| ReadHttpError::BadRequest(format!("chunk trailer read error: {e}")))?;
    }
    Ok(out)
}

fn write_http_response(stream: &mut TcpStream, response: &HttpResponse) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Methods: POST, GET, OPTIONS, DELETE\r\n\
         Access-Control-Allow-Headers: Content-Type, Accept, Mcp-Session-Id, MCP-Protocol-Version\r\n\
         X-Content-Type-Options: nosniff\r\n",
        response.status,
        response.reason,
        response.body.len(),
    );
    if let Some(ct) = response.content_type {
        head.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    for (k, v) in &response.extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    if !response.body.is_empty() {
        stream.write_all(&response.body)?;
    }
    stream.flush()
}
