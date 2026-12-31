use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    thread::{self, JoinHandle},
    time::Duration,
};

use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use lsp_types::Uri;
use serde_json::{Value, json};

const INVALID_PARAMS: i32 = -32602;
const METHOD_NOT_FOUND: i32 = -32601;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "alchitry-lsp-test-{prefix}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        let canonical = fs::canonicalize(&path).unwrap_or(path);
        Self(canonical)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let path = self.0.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, content).unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn path_uri(path: &Path) -> Uri {
    url::Url::from_file_path(path)
        .unwrap()
        .as_str()
        .parse()
        .unwrap()
}

fn dir_uri(path: &Path) -> Uri {
    url::Url::from_directory_path(path)
        .unwrap()
        .as_str()
        .parse()
        .unwrap()
}

struct TestServer {
    client: Option<Connection>,
    handle: Option<JoinHandle<Result<(), String>>>,
    next_id: i32,
}

impl TestServer {
    fn start(root: &Path, init_options: Value) -> (Self, Value) {
        let (client, server) = Connection::memory();
        let handle = thread::spawn(move || alchitry_lsp::run(server));
        let mut harness = Self {
            client: Some(client),
            handle: Some(handle),
            next_id: 1,
        };
        let root_uri = dir_uri(root);
        let init_resp = harness.request(
            "initialize",
            json!({
                "processId": null,
                "rootUri": root_uri,
                "workspaceFolders": [{ "uri": root_uri, "name": "test" }],
                "capabilities": {},
                "initializationOptions": init_options
            }),
        );
        let result = init_resp.response_result.expect("initialize succeeded");
        harness.notify("initialized", json!({}));
        (harness, result)
    }

    fn conn(&self) -> &Connection {
        self.client.as_ref().expect("client connection active")
    }

    fn notify(&self, method: &str, params: Value) {
        self.conn()
            .sender
            .send(Message::Notification(Notification::new(
                method.to_owned(),
                params,
            )))
            .unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Response {
        let id = self.next_id;
        self.next_id += 1;
        self.conn()
            .sender
            .send(Message::Request(Request::new(
                RequestId::from(id),
                method.to_owned(),
                params,
            )))
            .unwrap();
        loop {
            match self
                .conn()
                .receiver
                .recv_timeout(Duration::from_secs(5))
                .expect("server response")
            {
                Message::Response(response) if response.id == RequestId::from(id) => {
                    return response;
                }
                Message::Notification(_) => {}
                message => panic!("unexpected message: {message:#?}"),
            }
        }
    }

    fn next_notification(&self, method: &str) -> Value {
        loop {
            match self
                .conn()
                .receiver
                .recv_timeout(Duration::from_secs(5))
                .unwrap_or_else(|e| panic!("timed out waiting for {method}: {e}"))
            {
                Message::Notification(notification) if notification.method == method => {
                    return notification.params;
                }
                Message::Notification(_) => {}
                message => panic!("expected notification {method}, got {message:#?}"),
            }
        }
    }

    fn next_diagnostics_for(&self, uri: &Uri) -> Value {
        loop {
            let params = self.next_notification("textDocument/publishDiagnostics");
            if params["uri"] == uri.as_str() {
                return params;
            }
        }
    }

    fn open_doc(&self, uri: &Uri, language_id: &str, version: i32, text: &str) {
        self.notify(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": language_id,
                    "version": version,
                    "text": text
                }
            }),
        );
    }

    fn change_doc(&self, uri: &Uri, version: i32, text: &str) {
        self.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": uri, "version": version },
                "contentChanges": [{ "text": text }]
            }),
        );
    }

    fn close_doc(&self, uri: &Uri) {
        self.notify(
            "textDocument/didClose",
            json!({ "textDocument": { "uri": uri } }),
        );
    }

    fn shutdown(mut self) {
        let resp = self.request("shutdown", Value::Null);
        assert!(resp.response_result.is_ok(), "{resp:#?}");
        self.notify("exit", Value::Null);
        if let Some(handle) = self.handle.take() {
            handle.join().unwrap().unwrap();
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        // Dropping the client connection closes the memory channels so the server thread exits cleanly.
        self.client.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn clean_project_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../alchitry_project/test_data/projects/clean")
}

// --- Split from initialize_open_diagnostics_formatting_and_rename_work_over_memory_connection ---

#[test]
fn initialize_advertises_server_capabilities() {
    let dir = TempDir::new("caps");
    let (server, init) = TestServer::start(dir.path(), json!({ "lint": false }));
    let caps = &init["capabilities"];
    assert!(caps["renameProvider"].is_object());
    assert_eq!(caps["renameProvider"]["prepareProvider"], true);
    assert_eq!(caps["documentFormattingProvider"], true);
    assert_eq!(caps["definitionProvider"], true);
    assert_eq!(caps["referencesProvider"], true);
    assert_eq!(caps["documentHighlightProvider"], true);
    assert!(caps["completionProvider"].is_object());
    assert_eq!(caps["hoverProvider"], true);
    server.shutdown();
}

#[test]
fn did_open_change_and_close_publish_and_clear_diagnostics() {
    let dir = TempDir::new("diags");
    let uri = path_uri(&dir.path().join("smoke.luc"));
    let broken = "module top () {\nsig total=unknown_signal\n}\n";

    let (server, _) = TestServer::start(dir.path(), json!({ "lint": false }));
    server.open_doc(&uri, "lucid", 1, broken);
    let open_diags = server.next_diagnostics_for(&uri);
    assert_eq!(open_diags["version"], 1);
    assert!(!open_diags["diagnostics"].as_array().unwrap().is_empty());

    server.change_doc(&uri, 2, "module top () {}\n");
    let clean_diags = server.next_diagnostics_for(&uri);
    assert_eq!(clean_diags["version"], 2);
    assert!(clean_diags["diagnostics"].as_array().unwrap().is_empty());

    server.change_doc(&uri, 3, broken);
    let broken_again = server.next_diagnostics_for(&uri);
    assert_eq!(broken_again["version"], 3);
    assert!(!broken_again["diagnostics"].as_array().unwrap().is_empty());

    server.close_doc(&uri);
    let closed_diags = server.next_diagnostics_for(&uri);
    assert!(closed_diags["version"].is_null());
    assert!(closed_diags["diagnostics"].as_array().unwrap().is_empty());

    server.shutdown();
}

#[test]
fn formatting_returns_full_document_edit() {
    let dir = TempDir::new("fmt");
    let uri = path_uri(&dir.path().join("fmt.luc"));
    let (mut server, _) = TestServer::start(dir.path(), json!({ "lint": false }));
    server.open_doc(&uri, "lucid", 1, "module top () {\nsig total=1\n}\n");

    let resp = server.request(
        "textDocument/formatting",
        json!({
            "textDocument": { "uri": uri },
            "options": { "tabSize": 4, "insertSpaces": true }
        }),
    );
    let edits = resp.response_result.unwrap();
    assert_eq!(
        edits[0]["newText"],
        "module top () {\n    sig total = 1\n}\n"
    );
    server.shutdown();
}

#[test]
fn rename_returns_workspace_edit() {
    let dir = TempDir::new("rename");
    let uri = path_uri(&dir.path().join("rename.luc"));
    let (mut server, _) = TestServer::start(dir.path(), json!({ "lint": false }));
    server.open_doc(&uri, "lucid", 1, "module top () {\n    sig total\n}\n");

    let resp = server.request(
        "textDocument/rename",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": 1, "character": 8 },
            "newName": "result"
        }),
    );
    let edit = &resp.response_result.unwrap()["changes"][uri.as_str()][0];
    assert_eq!(edit["newText"], "result");
    assert_eq!(edit["range"]["start"]["line"], 1);
    assert_eq!(edit["range"]["start"]["character"], 8);
    server.shutdown();
}

#[test]
fn build_rejects_workspace_with_errors_and_cancel_reports_false_when_idle() {
    let dir = TempDir::new("build");
    let uri = path_uri(&dir.path().join("broken.luc"));
    let (mut server, _) = TestServer::start(dir.path(), json!({ "lint": false }));
    server.open_doc(
        &uri,
        "lucid",
        1,
        "module top () {\n    sig total = unknown_signal\n}\n",
    );
    let _ = server.next_diagnostics_for(&uri);

    let build = server.request("alchitry/build", Value::Null);
    let err = build.response_result.unwrap_err();
    assert!(
        err.message.contains("error(s)"),
        "expected error summary, got {}",
        err.message
    );

    let cancel = server.request("alchitry/cancelBuild", Value::Null);
    assert_eq!(cancel.response_result.unwrap()["cancelled"], false);
    server.shutdown();
}

// --- Split from completion_and_hover_use_shared_workspace_results ---

#[test]
fn completion_returns_workspace_items() {
    let dir = TempDir::new("comp");
    let uri = path_uri(&dir.path().join("comp.luc"));
    let text = "module top () {\n    sig ready\n    always { ready = ready + 1 }\n}\n";
    let (mut server, _) = TestServer::start(dir.path(), json!({ "lint": false }));
    server.open_doc(&uri, "lucid", 1, text);

    let resp = server.request(
        "textDocument/completion",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": 2, "character": 7 }
        }),
    );
    let items = resp.response_result.unwrap();
    let arr = items.as_array().unwrap();
    assert!(arr.iter().any(|item| item["label"] == "always"));
    // Verify monotonic sortText ordering.
    for (idx, item) in arr.iter().enumerate() {
        assert_eq!(item["sortText"], format!("{idx:08}"));
    }
    server.shutdown();
}

#[test]
fn hover_returns_symbol_and_builtin_function_markdown() {
    let dir = TempDir::new("hover");
    let uri = path_uri(&dir.path().join("hover.luc"));
    let text = "module top () {\n    const WIDTH = $clog2(16)\n    sig ready\n    always { ready = ready + 1 }\n}\n";
    let (mut server, _) = TestServer::start(dir.path(), json!({ "lint": false }));
    server.open_doc(&uri, "lucid", 1, text);

    let sym = server.request(
        "textDocument/hover",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": 3, "character": 13 }
        }),
    );
    assert_eq!(
        sym.response_result.unwrap()["contents"]["value"],
        "```lucid\nsig ready\n```"
    );

    let builtin = server.request(
        "textDocument/hover",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": 1, "character": 20 }
        }),
    );
    let value = builtin.response_result.unwrap()["contents"]["value"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(value.contains("$clog2(expr)"), "{value}");
    assert!(value.contains("Calculates ceiling log base 2"), "{value}");
    assert!(value.contains("Arguments: expr"), "{value}");
    server.shutdown();
}

// --- Split from project_info_component_sources_and_acf_formatting_work_over_memory_connection ---

#[test]
fn project_info_reports_loaded_alp_board_files_and_ip_cores() {
    let project_dir = clean_project_dir();
    let (mut server, _) = TestServer::start(&project_dir, json!({ "lint": false }));

    let info = server
        .request("alchitry/projectInfo", Value::Null)
        .response_result
        .unwrap();
    assert_eq!(info["board"], "Alchitry Au");
    assert!(
        info["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|file| file["language"] == "Acf")
    );
    let ip_core = &info["ipCores"][0];
    assert_eq!(ip_core["name"], "clk_wiz_0");
    assert_eq!(ip_core["vlnv"], "xilinx.com:ip:clk_wiz:6.0");
    assert!(
        ip_core["stub"]["uri"]
            .as_str()
            .unwrap()
            .ends_with("clk_wiz_0.luc")
    );
    assert!(
        ip_core["xci"]["uri"]
            .as_str()
            .unwrap()
            .ends_with("clk_wiz_0.xci")
    );
    assert!(
        ip_core["simSources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|source| {
                source["path"]
                    .as_str()
                    .unwrap()
                    .ends_with("clk_wiz_0_sim_netlist.v")
            })
    );
    server.shutdown();
}

#[test]
fn component_source_resolves_component_uri() {
    let project_dir = clean_project_dir();
    let (mut server, _) = TestServer::start(&project_dir, json!({ "lint": false }));

    let resp = server.request(
        "alchitry/componentSource",
        json!({ "uri": "alchitry-component:/Conditioning/reset_conditioner.luc" }),
    );
    let value = resp.response_result.unwrap();
    assert!(
        value["text"]
            .as_str()
            .unwrap()
            .contains("module reset_conditioner")
    );
    server.shutdown();
}

#[test]
fn acf_document_open_publishes_diagnostics_and_formats() {
    let project_dir = clean_project_dir();
    let acf_path = project_dir.join("constraints/pins.acf");
    let acf_uri = path_uri(&acf_path);
    let acf_text = fs::read_to_string(&acf_path).unwrap();
    let (mut server, _) = TestServer::start(&project_dir, json!({ "lint": false }));

    server.open_doc(&acf_uri, "acf", 1, &acf_text);
    let diags = server.next_diagnostics_for(&acf_uri);
    assert!(diags["diagnostics"].as_array().unwrap().is_empty());

    let formatted = server.request(
        "textDocument/formatting",
        json!({
            "textDocument": { "uri": acf_uri },
            "options": { "tabSize": 4, "insertSpaces": true }
        }),
    );
    assert!(
        !formatted
            .response_result
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );
    server.shutdown();
}

// --- Coverage gap tests ---

#[test]
fn prepare_rename_returns_range_for_symbol_and_null_for_non_symbol() {
    let dir = TempDir::new("prep-rename");
    let uri = path_uri(&dir.path().join("top.luc"));
    let text = "module top () {\n    sig count\n    always { count = 1 }\n}\n";
    let (mut server, _) = TestServer::start(dir.path(), json!({ "lint": false }));
    server.open_doc(&uri, "lucid", 1, text);

    let ok = server
        .request(
            "textDocument/prepareRename",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": 2, "character": 15 }
            }),
        )
        .response_result
        .unwrap();
    assert_eq!(ok["start"]["line"], 2);
    assert_eq!(ok["start"]["character"], 13);
    assert_eq!(ok["end"]["character"], 18);

    // Keyword/whitespace is not a rename target -> null.
    let none = server
        .request(
            "textDocument/prepareRename",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": 2, "character": 6 }
            }),
        )
        .response_result
        .unwrap();
    assert!(none.is_null(), "expected null, got {none}");
    server.shutdown();
}

#[test]
fn definition_resolves_same_file_cross_file_component_and_null() {
    let dir = TempDir::new("def");
    let helper_path = dir.write(
        "helper.luc",
        "module helper (\n    input a,\n    output b\n) {\n    always { b = a }\n}\n",
    );
    let top_path = dir.write(
        "top.luc",
        "module top (\n    input clk,\n    input rst\n) {\n    sig local_s\n    helper h (.a(local_s))\n    reset_conditioner rc (.clk(clk), .in(rst))\n    always { local_s = 1 }\n}\n",
    );
    let helper_uri = path_uri(&helper_path);
    let top_uri = path_uri(&top_path);

    let (mut server, _) = TestServer::start(dir.path(), json!({ "lint": false }));

    // Same-file definition: `local_s` usage -> declaration on line 4.
    let same = server
        .request(
            "textDocument/definition",
            json!({
                "textDocument": { "uri": top_uri },
                "position": { "line": 7, "character": 15 }
            }),
        )
        .response_result
        .unwrap();
    assert_eq!(same["uri"], top_uri.as_str());
    assert_eq!(same["range"]["start"]["line"], 4);

    // Cross-file definition: `helper` -> helper.luc line 0.
    let cross = server
        .request(
            "textDocument/definition",
            json!({
                "textDocument": { "uri": top_uri },
                "position": { "line": 5, "character": 6 }
            }),
        )
        .response_result
        .unwrap();
    assert_eq!(cross["uri"], helper_uri.as_str());
    assert_eq!(cross["range"]["start"]["line"], 0);

    // Non-symbol position -> null.
    let none = server
        .request(
            "textDocument/definition",
            json!({
                "textDocument": { "uri": top_uri },
                "position": { "line": 0, "character": 2 }
            }),
        )
        .response_result
        .unwrap();
    assert!(none.is_null(), "expected null, got {none}");
    server.shutdown();

    // Component URI definition in a loaded .alp project.
    let project_dir = clean_project_dir();
    let proj_top_uri = path_uri(&project_dir.join("source/alchitry_top.luc"));
    let (mut proj_server, _) = TestServer::start(&project_dir, json!({ "lint": false }));
    proj_server.open_doc(
        &proj_top_uri,
        "lucid",
        1,
        "module alchitry_top (input clk) {\n    reset_conditioner rc (.clk(clk), .in(0))\n}\n",
    );
    let comp_def = proj_server
        .request(
            "textDocument/definition",
            json!({
                "textDocument": { "uri": proj_top_uri },
                "position": { "line": 1, "character": 6 }
            }),
        )
        .response_result
        .unwrap();
    assert!(
        comp_def["uri"]
            .as_str()
            .unwrap()
            .starts_with("alchitry-component:"),
        "expected component URI, got {comp_def}"
    );
    proj_server.shutdown();
}

#[test]
fn references_honors_include_declaration_and_document_highlight_is_same_file_only() {
    let dir = TempDir::new("refs");
    let helper_path = dir.write(
        "helper.luc",
        "module helper (\n    input a,\n    output b\n) {\n    always { b = a }\n}\n",
    );
    let top_path = dir.write(
        "top.luc",
        "module top () {\n    helper h1 (.a(1))\n    helper h2 (.a(0))\n}\n",
    );
    let helper_uri = path_uri(&helper_path);
    let top_uri = path_uri(&top_path);
    let (mut server, _) = TestServer::start(dir.path(), json!({ "lint": false }));

    let with_decl = server
        .request(
            "textDocument/references",
            json!({
                "textDocument": { "uri": top_uri },
                "position": { "line": 1, "character": 6 },
                "context": { "includeDeclaration": true }
            }),
        )
        .response_result
        .unwrap();
    assert_eq!(with_decl.as_array().unwrap().len(), 3);

    let without_decl = server
        .request(
            "textDocument/references",
            json!({
                "textDocument": { "uri": top_uri },
                "position": { "line": 1, "character": 6 },
                "context": { "includeDeclaration": false }
            }),
        )
        .response_result
        .unwrap();
    let without_arr = without_decl.as_array().unwrap();
    assert_eq!(without_arr.len(), 2);
    assert!(without_arr.iter().all(|loc| loc["uri"] == top_uri.as_str()));

    // documentHighlight on `helper` in top.luc returns only the 2 occurrences in top.luc, not helper.luc.
    let highlights = server
        .request(
            "textDocument/documentHighlight",
            json!({
                "textDocument": { "uri": top_uri },
                "position": { "line": 1, "character": 6 }
            }),
        )
        .response_result
        .unwrap();
    assert_eq!(highlights.as_array().unwrap().len(), 2);

    // documentHighlight on `helper` in helper.luc returns only the 1 declaration in helper.luc.
    let helper_highlights = server
        .request(
            "textDocument/documentHighlight",
            json!({
                "textDocument": { "uri": helper_uri },
                "position": { "line": 0, "character": 8 }
            }),
        )
        .response_result
        .unwrap();
    assert_eq!(helper_highlights.as_array().unwrap().len(), 1);
    server.shutdown();
}

#[test]
fn formatting_returns_empty_when_unchanged_and_errors_for_unsupported_languages() {
    let dir = TempDir::new("fmt-edge");
    let luc_uri = path_uri(&dir.write("clean.luc", "module top () {\n    sig a\n}\n"));
    let xdc_uri =
        path_uri(&dir.write("pins.xdc", "set_property PACKAGE_PIN N14 [get_ports clk]\n"));
    let (mut server, _) = TestServer::start(dir.path(), json!({ "lint": false }));

    let noop = server
        .request(
            "textDocument/formatting",
            json!({
                "textDocument": { "uri": luc_uri },
                "options": { "tabSize": 4, "insertSpaces": true }
            }),
        )
        .response_result
        .unwrap();
    assert!(noop.as_array().unwrap().is_empty());

    let unsupported = server.request(
        "textDocument/formatting",
        json!({
            "textDocument": { "uri": xdc_uri },
            "options": { "tabSize": 4, "insertSpaces": true }
        }),
    );
    assert_eq!(
        unsupported.response_result.unwrap_err().code,
        INVALID_PARAMS
    );
    server.shutdown();
}

#[test]
fn rename_handles_multi_file_edits_and_rejects_invalid_requests() {
    let dir = TempDir::new("rename-multi");
    let helper_path = dir.write(
        "helper.luc",
        "module helper (\n    input a,\n    output b\n) {\n    always { b = a }\n}\n",
    );
    let top_path = dir.write("top.luc", "module top () {\n    helper h (.a(1))\n}\n");
    let helper_uri = path_uri(&helper_path);
    let top_uri = path_uri(&top_path);
    let (mut server, _) = TestServer::start(dir.path(), json!({ "lint": false }));

    let multi = server
        .request(
            "textDocument/rename",
            json!({
                "textDocument": { "uri": top_uri },
                "position": { "line": 1, "character": 6 },
                "newName": "worker"
            }),
        )
        .response_result
        .unwrap();
    let changes = multi["changes"].as_object().unwrap();
    assert!(changes.contains_key(helper_uri.as_str()));
    assert!(changes.contains_key(top_uri.as_str()));

    // Invalid identifier name -> INVALID_PARAMS.
    let bad_name = server.request(
        "textDocument/rename",
        json!({
            "textDocument": { "uri": top_uri },
            "position": { "line": 1, "character": 6 },
            "newName": "module"
        }),
    );
    assert_eq!(bad_name.response_result.unwrap_err().code, INVALID_PARAMS);

    // Out-of-bounds position -> INVALID_PARAMS.
    let oob = server.request(
        "textDocument/rename",
        json!({
            "textDocument": { "uri": top_uri },
            "position": { "line": 99, "character": 0 },
            "newName": "worker2"
        }),
    );
    assert_eq!(oob.response_result.unwrap_err().code, INVALID_PARAMS);
    server.shutdown();
}

#[test]
fn component_source_supports_path_fallback_and_reports_errors() {
    let project_dir = clean_project_dir();
    let (mut server, _) = TestServer::start(&project_dir, json!({ "lint": false }));

    let by_path = server
        .request(
            "alchitry/componentSource",
            json!({ "path": "alchitry-component:/Conditioning/reset_conditioner.luc" }),
        )
        .response_result
        .unwrap();
    assert!(
        by_path["text"]
            .as_str()
            .unwrap()
            .contains("module reset_conditioner")
    );

    let missing_param = server.request("alchitry/componentSource", json!({}));
    assert_eq!(
        missing_param.response_result.unwrap_err().code,
        INVALID_PARAMS
    );

    let not_found = server.request(
        "alchitry/componentSource",
        json!({ "uri": "alchitry-component:/Missing/nope.luc" }),
    );
    assert_eq!(not_found.response_result.unwrap_err().code, INVALID_PARAMS);
    server.shutdown();
}

#[test]
fn project_info_reports_folder_scan_mode_when_no_alp_is_present() {
    let dir = TempDir::new("folder-info");
    dir.write("top.luc", "module top () {}\n");
    let (mut server, _) = TestServer::start(dir.path(), json!({ "lint": false }));

    let info = server
        .request("alchitry/projectInfo", Value::Null)
        .response_result
        .unwrap();
    assert!(info["name"].is_null());
    assert!(info["board"].is_null());
    assert!(info["ipCores"].as_array().unwrap().is_empty());
    assert!(info["candidates"].as_array().unwrap().is_empty());
    server.shutdown();
}

#[test]
fn unknown_method_and_invalid_params_return_jsonrpc_errors() {
    let dir = TempDir::new("rpc-err");
    let (mut server, _) = TestServer::start(dir.path(), json!({ "lint": false }));

    let unknown = server.request("alchitry/doesNotExist", Value::Null);
    assert_eq!(unknown.response_result.unwrap_err().code, METHOD_NOT_FOUND);

    let bad_params = server.request("textDocument/hover", json!({ "wrong": 123 }));
    assert_eq!(bad_params.response_result.unwrap_err().code, INVALID_PARAMS);
    server.shutdown();
}

#[test]
fn watched_files_and_did_close_sync_disk_state() {
    let dir = TempDir::new("watch");
    let top_path = dir.write("top.luc", "module top () {}\n");
    let helper_path = dir.path().join("helper.luc");
    let top_uri = path_uri(&top_path);
    let helper_uri = path_uri(&helper_path);

    let (server, _) = TestServer::start(dir.path(), json!({ "lint": false }));

    // Open top.luc referencing a not-yet-created helper module -> diagnostic error.
    server.open_doc(&top_uri, "lucid", 1, "module top () {\n    helper h\n}\n");
    let initial = server.next_diagnostics_for(&top_uri);
    assert!(!initial["diagnostics"].as_array().unwrap().is_empty());

    // Create helper.luc on disk and notify didChangeWatchedFiles(CREATED=1).
    fs::write(&helper_path, "module helper () {}\n").unwrap();
    server.notify(
        "workspace/didChangeWatchedFiles",
        json!({ "changes": [{ "uri": helper_uri, "type": 1 }] }),
    );
    let resolved = server.next_diagnostics_for(&top_uri);
    assert!(resolved["diagnostics"].as_array().unwrap().is_empty());

    // Delete helper.luc on disk and notify didChangeWatchedFiles(DELETED=3) -> error returns.
    fs::remove_file(&helper_path).unwrap();
    server.notify(
        "workspace/didChangeWatchedFiles",
        json!({ "changes": [{ "uri": helper_uri, "type": 3 }] }),
    );
    let broken_again = server.next_diagnostics_for(&top_uri);
    assert!(!broken_again["diagnostics"].as_array().unwrap().is_empty());

    // Closing top.luc reverts workspace content to the clean saved disk file.
    server.close_doc(&top_uri);
    let cleared = server.next_diagnostics_for(&top_uri);
    assert!(cleared["diagnostics"].as_array().unwrap().is_empty());

    // Re-open with disk content; confirm workspace has clean disk version and no errors.
    let disk_text = fs::read_to_string(&top_path).unwrap();
    server.open_doc(&top_uri, "lucid", 1, &disk_text);
    let after_reopen = server.next_diagnostics_for(&top_uri);
    assert!(after_reopen["diagnostics"].as_array().unwrap().is_empty());
    server.shutdown();
}

#[test]
fn did_change_configuration_emits_project_changed_and_updates_lint() {
    let dir = TempDir::new("config");
    let sv_text = "module top (input logic clk, input logic data);\n    logic q;\n    always_ff @(posedge clk) q = data;\nendmodule\n";
    let top_path = dir.write("top.sv", sv_text);
    let top_uri = path_uri(&top_path);
    let (server, _) = TestServer::start(dir.path(), json!({ "lint": false }));

    server.open_doc(&top_uri, "systemverilog", 1, sv_text);
    let no_lint = server.next_diagnostics_for(&top_uri);
    assert!(
        no_lint["diagnostics"].as_array().unwrap().is_empty(),
        "{no_lint}"
    );
    // First message after initialize also flushes the initial projectChanged notification.
    let initial_proj = server.next_notification("alchitry/projectChanged");
    assert!(initial_proj["files"].is_array());

    // Enable lint via didChangeConfiguration -> publishes lint warning & projectChanged.
    server.notify(
        "workspace/didChangeConfiguration",
        json!({ "settings": { "alchitry": { "lint": true } } }),
    );
    let with_lint = server.next_diagnostics_for(&top_uri);
    assert!(!with_lint["diagnostics"].as_array().unwrap().is_empty());
    let updated_proj = server.next_notification("alchitry/projectChanged");
    assert!(updated_proj["files"].is_array());
    server.shutdown();
}

#[test]
fn multi_label_diagnostics_populate_related_information() {
    let dir = TempDir::new("related");
    let uri = path_uri(&dir.path().join("dup.luc"));
    let text = "module top () {\n    sig a\n    sig a\n}\n";
    let (server, _) = TestServer::start(dir.path(), json!({ "lint": false }));

    server.open_doc(&uri, "lucid", 1, text);
    let published = server.next_diagnostics_for(&uri);
    let diags = published["diagnostics"].as_array().unwrap();
    let with_related = diags
        .iter()
        .find(|d| {
            d.get("relatedInformation")
                .and_then(Value::as_array)
                .is_some_and(|arr| !arr.is_empty())
        })
        .unwrap_or_else(|| panic!("expected relatedInformation in diagnostics: {diags:#?}"));
    let related = with_related["relatedInformation"].as_array().unwrap();
    assert_eq!(related[0]["location"]["uri"], uri.as_str());
    server.shutdown();
}

#[test]
fn code_action_returns_quick_fix_workspace_edit() {
    let dir = TempDir::new("code-action");
    let uri = path_uri(&dir.path().join("top.luc"));
    let text = "module top (input clk, output out) {\n    dff counter\n    always {\n        counter.d = !counter.q\n        out = counter.q\n    }\n}\n";
    let (mut server, init_result) = TestServer::start(dir.path(), json!({ "lint": false }));
    assert_eq!(
        init_result["capabilities"]["codeActionProvider"],
        json!(true)
    );

    server.open_doc(&uri, "lucid", 1, text);
    let _ = server.next_diagnostics_for(&uri);

    let resp = server.request(
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": uri },
            "range": {
                "start": { "line": 1, "character": 8 },
                "end": { "line": 1, "character": 15 }
            },
            "context": { "diagnostics": [] }
        }),
    );
    let actions = resp
        .response_result
        .expect("codeAction succeeded")
        .as_array()
        .cloned()
        .expect("array of code actions");
    let fix = actions
        .iter()
        .find(|action| action["title"] == "Connect missing .clk(clk)")
        .unwrap_or_else(|| panic!("expected missing .clk quick fix, got: {actions:#?}"));
    assert_eq!(fix["kind"], json!("quickfix"));
    assert_eq!(fix["isPreferred"], json!(true));
    let edits = fix["edit"]["changes"][uri.as_str()]
        .as_array()
        .expect("workspace edit for top.luc");
    assert_eq!(edits[0]["newText"], json!(" (.clk(clk))"));
    server.shutdown();
}

#[test]
fn hls_inlay_hints_and_hover_report_ii_latency_and_bottlenecks() {
    let dir = TempDir::new("hls-inlay");
    let uri = path_uri(&dir.path().join("hls_demo.luc"));
    let text = concat!(
        "#[backpressure]\n",
        "hls pipeline mac_pipe (\n",
        "    input a[16],\n",
        "    input b[16],\n",
        "    input c[32],\n",
        "    output y[32]\n",
        ") {\n",
        "    y = a * b + c\n",
        "}\n",
        "\n",
        "hls module pair_sum (\n",
        "    mem a[16][16],\n",
        "    output total[32]\n",
        ") {\n",
        "    var acc[32]\n",
        "    acc = 0\n",
        "    pipeline for (i, 15) {\n",
        "        acc = acc + a[i] + a[i + 1]\n",
        "    }\n",
        "    total = acc\n",
        "}\n",
    );
    let (mut server, init_result) = TestServer::start(dir.path(), json!({ "lint": false }));
    assert_eq!(
        init_result["capabilities"]["inlayHintProvider"],
        json!(true)
    );

    server.open_doc(&uri, "lucid", 1, text);
    let diags = server.next_diagnostics_for(&uri);
    assert!(
        diags["diagnostics"].as_array().unwrap().is_empty(),
        "unexpected diagnostics: {diags:#?}"
    );

    let resp = server.request(
        "textDocument/inlayHint",
        json!({
            "textDocument": { "uri": uri },
            "range": {
                "start": { "line": 0, "character": 0 },
                "end": { "line": 21, "character": 0 }
            }
        }),
    );
    let hints = resp
        .response_result
        .expect("inlayHint succeeded")
        .as_array()
        .cloned()
        .expect("array of inlay hints");
    let labels: Vec<&str> = hints
        .iter()
        .filter_map(|hint| hint["label"].as_str())
        .collect();
    assert!(
        labels
            .iter()
            .any(|label| label.contains("pipeline: II = 1") && label.contains("skid buffer")),
        "expected streaming pipeline II=1 inlay hint, got: {labels:#?}"
    );
    assert!(
        labels.iter().any(|label| {
            label.contains("pipelined: II = 2")
                && label.contains("latency =")
                && label.contains("bottleneck:")
        }),
        "expected pipelined loop II=2 bottleneck inlay hint, got: {labels:#?}"
    );

    // Hover on `pipeline for` header line (line 16) shows modulo loop schedule details.
    let loop_hover = server
        .request(
            "textDocument/hover",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": 16, "character": 6 }
            }),
        )
        .response_result
        .expect("hover succeeded");
    let loop_md = loop_hover["contents"]["value"].as_str().unwrap_or("");
    assert!(
        loop_md.contains("Initiation Interval (II): 2") && loop_md.contains("ResMII = 2"),
        "expected modulo loop hover schedule, got: {loop_md}"
    );

    // Hover on `mac_pipe` declaration name (line 1) shows streaming pipeline schedule details.
    let pipe_hover = server
        .request(
            "textDocument/hover",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": 1, "character": 15 }
            }),
        )
        .response_result
        .expect("hover succeeded");
    let pipe_md = pipe_hover["contents"]["value"].as_str().unwrap_or("");
    assert!(
        pipe_md.contains("HLS Pipeline Schedule")
            && pipe_md.contains("Initiation Interval (II): 1"),
        "expected pipeline hover schedule, got: {pipe_md}"
    );

    server.shutdown();
}

#[test]
fn sv_lsp_formatting_respects_tab_size_and_exposes_triggers_and_code_actions() {
    let dir = TempDir::new("sv_lsp_parity");
    let sv_uri = path_uri(&dir.path().join("top.sv"));
    let (mut server, init_resp) = TestServer::start(dir.path(), json!({ "lint": true }));

    // 1. Capabilities include SV trigger characters (`#`, `` ` ``, `$`).
    let triggers = init_resp["capabilities"]["completionProvider"]["triggerCharacters"]
        .as_array()
        .expect("triggerCharacters array");
    for ch in [".", ":", "[", "(", "#", "`", "$"] {
        assert!(
            triggers.iter().any(|v| v.as_str() == Some(ch)),
            "missing trigger character `{ch}` in {triggers:?}"
        );
    }

    // 2. Formatting respects `options.tabSize` (2 vs 4 spaces) for SystemVerilog.
    let unformatted = "module top(input logic clk, output logic q);\nalways_ff @(posedge clk) begin\nq = 1'b1;\nend\nendmodule\n";
    server.open_doc(&sv_uri, "systemverilog", 1, unformatted);

    let fmt2 = server
        .request(
            "textDocument/formatting",
            json!({
                "textDocument": { "uri": sv_uri },
                "options": { "tabSize": 2, "insertSpaces": true }
            }),
        )
        .response_result
        .expect("2-space SV formatting");
    let text2 = fmt2[0]["newText"].as_str().expect("formatted text (2)");
    assert!(
        text2.contains("\n  always_ff") && text2.contains("\n    q = 1'b1;"),
        "expected 2-space indent, got:\n{text2}"
    );

    let fmt4 = server
        .request(
            "textDocument/formatting",
            json!({
                "textDocument": { "uri": sv_uri },
                "options": { "tabSize": 4, "insertSpaces": true }
            }),
        )
        .response_result
        .expect("4-space SV formatting");
    let text4 = fmt4[0]["newText"].as_str().expect("formatted text (4)");
    assert!(
        text4.contains("\n    always_ff") && text4.contains("\n        q = 1'b1;"),
        "expected 4-space indent, got:\n{text4}"
    );

    // 3. SV codeAction returns `always-ff-non-blocking` quick fix on `q = 1'b1;`.
    let actions = server
        .request(
            "textDocument/codeAction",
            json!({
                "textDocument": { "uri": sv_uri },
                "range": {
                    "start": { "line": 2, "character": 0 },
                    "end": { "line": 2, "character": 9 }
                },
                "context": { "diagnostics": [] }
            }),
        )
        .response_result
        .expect("SV code actions")
        .as_array()
        .cloned()
        .expect("code action array");
    assert!(
        !actions.is_empty(),
        "expected SV quick fixes over LSP, got empty list"
    );

    // 4. Completion after `$cl` sets an explicit textEdit replacing from `$` (char 8..11).
    let comp_uri = path_uri(&dir.path().join("comp.sv"));
    let comp_src = "module c;\n    int x = $cl;\nendmodule\n";
    server.open_doc(&comp_uri, "systemverilog", 1, comp_src);
    let comp_resp = server
        .request(
            "textDocument/completion",
            json!({
                "textDocument": { "uri": comp_uri },
                "position": { "line": 1, "character": 15 }
            }),
        )
        .response_result
        .expect("SV completion");
    let items = comp_resp.as_array().expect("completion array");
    let clog2 = items
        .iter()
        .find(|item| item["label"] == "$clog2")
        .unwrap_or_else(|| panic!("expected $clog2 completion, got: {items:?}"));
    assert_eq!(clog2["textEdit"]["range"]["start"]["character"], 12);
    assert_eq!(clog2["textEdit"]["range"]["end"]["character"], 15);
    assert_eq!(clog2["textEdit"]["newText"], "$clog2");

    server.shutdown();
}
