use std::{path::Path, thread, time::Duration};

use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use lsp_types::Uri;
use serde_json::{Value, json};

fn send_notification(client: &Connection, method: &str, params: Value) {
    client
        .sender
        .send(Message::Notification(Notification::new(
            method.to_owned(),
            params,
        )))
        .unwrap();
}

fn send_request(client: &Connection, id: i32, method: &str, params: Value) {
    client
        .sender
        .send(Message::Request(Request::new(
            RequestId::from(id),
            method.to_owned(),
            params,
        )))
        .unwrap();
}

fn response(client: &Connection, id: i32) -> Response {
    loop {
        match client
            .receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("server response")
        {
            Message::Response(response) if response.id == RequestId::from(id) => return response,
            Message::Notification(_) => {}
            message => panic!("unexpected message: {message:#?}"),
        }
    }
}

fn published_diagnostics(client: &Connection) -> Value {
    loop {
        match client
            .receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("diagnostics notification")
        {
            Message::Notification(notification)
                if notification.method == "textDocument/publishDiagnostics" =>
            {
                return notification.params;
            }
            Message::Notification(_) => {}
            message => panic!("expected diagnostics, got {message:#?}"),
        }
    }
}

fn temp_uri(name: &str) -> Uri {
    url::Url::from_file_path(std::env::temp_dir().join(name))
        .unwrap()
        .as_str()
        .parse()
        .unwrap()
}

#[test]
fn initialize_open_diagnostics_formatting_and_rename_work_over_memory_connection() {
    let (client, server) = Connection::memory();
    let server_thread = thread::spawn(move || alchitry_lsp::run(server));
    let uri = temp_uri("alchitry-lsp-smoke.luc");
    let root_uri = temp_uri("alchitry-lsp-test-root");
    let text = "module top () {\nsig total=unknown_signal\n}\n";

    send_request(
        &client,
        1,
        "initialize",
        json!({
            "processId": null,
            "rootUri": root_uri,
            "workspaceFolders": [{
                "uri": root_uri,
                "name": "test"
            }],
            "capabilities": {},
            "initializationOptions": { "lint": false }
        }),
    );
    let initialized = response(&client, 1);
    assert!(initialized.response_result.is_ok(), "{initialized:#?}");
    assert!(initialized.response_result.unwrap()["capabilities"]["renameProvider"].is_object());

    send_notification(&client, "initialized", json!({}));
    send_notification(
        &client,
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": uri,
                "languageId": "lucid",
                "version": 1,
                "text": text
            }
        }),
    );
    let diagnostics = published_diagnostics(&client);
    assert_eq!(diagnostics["uri"], uri.as_str());
    assert!(!diagnostics["diagnostics"].as_array().unwrap().is_empty());

    send_request(&client, 7, "alchitry/build", Value::Null);
    let build = response(&client, 7);
    assert!(build.response_result.is_err());
    assert!(
        build
            .response_result
            .unwrap_err()
            .message
            .contains("error(s)"),
        "build should refuse semantic errors before trying to launch a vendor tool"
    );
    send_request(&client, 8, "alchitry/cancelBuild", Value::Null);
    let cancel = response(&client, 8);
    assert_eq!(cancel.response_result.unwrap()["cancelled"], false);

    send_request(
        &client,
        2,
        "textDocument/formatting",
        json!({
            "textDocument": { "uri": uri },
            "options": { "tabSize": 4, "insertSpaces": true }
        }),
    );
    let formatted = response(&client, 2);
    assert!(formatted.response_result.is_ok(), "{formatted:#?}");
    let edits = formatted.response_result.unwrap();
    assert_eq!(
        edits[0]["newText"],
        "module top () {\n    sig total = unknown_signal\n}\n"
    );

    send_request(
        &client,
        3,
        "textDocument/rename",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": 1, "character": 4 },
            "newName": "result"
        }),
    );
    let renamed = response(&client, 3);
    assert!(renamed.response_result.is_ok(), "{renamed:#?}");
    let edit = &renamed.response_result.unwrap()["changes"][uri.as_str()][0];
    assert_eq!(edit["newText"], "result");
    assert_eq!(edit["range"]["start"]["line"], 1);
    assert_eq!(edit["range"]["start"]["character"], 4);

    send_notification(
        &client,
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": uri, "version": 2 },
            "contentChanges": [{ "text": "module top () {}\n" }]
        }),
    );
    assert!(
        published_diagnostics(&client)["diagnostics"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    send_notification(
        &client,
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": uri, "version": 3 },
            "contentChanges": [{ "text": text }]
        }),
    );
    assert!(
        !published_diagnostics(&client)["diagnostics"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    send_notification(
        &client,
        "textDocument/didClose",
        json!({ "textDocument": { "uri": uri } }),
    );
    assert!(
        published_diagnostics(&client)["diagnostics"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    send_request(&client, 4, "shutdown", Value::Null);
    let shutdown = response(&client, 4);
    assert!(shutdown.response_result.is_ok(), "{shutdown:#?}");
    send_notification(&client, "exit", Value::Null);
    server_thread.join().unwrap().unwrap();
}

#[test]
fn completion_and_hover_use_shared_workspace_results() {
    let (client, server) = Connection::memory();
    let server_thread = thread::spawn(move || alchitry_lsp::run(server));
    let uri = temp_uri("alchitry-lsp-completion.luc");
    let root_uri = temp_uri("alchitry-lsp-completion-root");
    let text = "module top () {\n    const WIDTH = $clog2(16)\n    sig ready\n    always { ready = ready + 1 }\n}\n";

    send_request(
        &client,
        1,
        "initialize",
        json!({
            "processId": null,
            "rootUri": root_uri,
            "workspaceFolders": [{
                "uri": root_uri,
                "name": "test"
            }],
            "capabilities": {},
            "initializationOptions": { "lint": false }
        }),
    );
    let initialized = response(&client, 1);
    assert!(initialized.response_result.is_ok(), "{initialized:#?}");
    let capabilities = initialized.response_result.unwrap()["capabilities"].clone();
    assert!(capabilities["completionProvider"].is_object());
    assert_eq!(capabilities["hoverProvider"], true);

    send_notification(&client, "initialized", json!({}));
    send_notification(
        &client,
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": uri,
                "languageId": "lucid",
                "version": 1,
                "text": text
            }
        }),
    );
    send_request(
        &client,
        2,
        "textDocument/completion",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": 3, "character": 7 }
        }),
    );
    send_request(
        &client,
        3,
        "textDocument/hover",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": 3, "character": 13 }
        }),
    );

    let completion = response(&client, 2);
    assert!(completion.response_result.is_ok(), "{completion:#?}");
    assert!(
        completion
            .response_result
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["label"] == "always")
    );
    let hover = response(&client, 3);
    assert!(hover.response_result.is_ok(), "{hover:#?}");
    assert_eq!(
        hover.response_result.unwrap()["contents"]["value"],
        "```lucid\nsig ready\n```"
    );

    send_request(
        &client,
        4,
        "textDocument/hover",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": 1, "character": 20 }
        }),
    );
    let function_hover = response(&client, 4);
    assert!(
        function_hover.response_result.is_ok(),
        "{function_hover:#?}"
    );
    let value = function_hover.response_result.unwrap()["contents"]["value"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(value.contains("$clog2(expr)"), "{value}");
    assert!(value.contains("Calculates ceiling log base 2"), "{value}");
    assert!(value.contains("Arguments: expr"), "{value}");

    send_request(&client, 5, "shutdown", Value::Null);
    assert!(response(&client, 5).response_result.is_ok());
    send_notification(&client, "exit", Value::Null);
    assert!(server_thread.join().unwrap().is_ok());
}

#[test]
fn project_info_component_sources_and_acf_formatting_work_over_memory_connection() {
    let project_directory =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../alchitry_project/test_data/projects/clean");
    let root_uri = url::Url::from_directory_path(&project_directory)
        .unwrap()
        .to_string();
    let acf_path = project_directory.join("constraints/pins.acf");
    let acf_uri: Uri = url::Url::from_file_path(&acf_path)
        .unwrap()
        .as_str()
        .parse()
        .unwrap();
    let acf_text = std::fs::read_to_string(&acf_path).unwrap();
    let (client, server) = Connection::memory();
    let server_thread = thread::spawn(move || alchitry_lsp::run(server));

    send_request(
        &client,
        1,
        "initialize",
        json!({
            "processId": null,
            "rootUri": root_uri,
            "workspaceFolders": [{ "uri": root_uri, "name": "project" }],
            "capabilities": {},
            "initializationOptions": { "lint": false }
        }),
    );
    let initialized = response(&client, 1);
    assert!(initialized.response_result.is_ok(), "{initialized:#?}");
    send_notification(&client, "initialized", json!({}));

    send_request(&client, 2, "alchitry/projectInfo", Value::Null);
    let project_info = response(&client, 2);
    assert!(project_info.response_result.is_ok(), "{project_info:#?}");
    assert_eq!(
        project_info.response_result.as_ref().unwrap()["board"],
        "Alchitry Au"
    );
    assert!(
        project_info.response_result.as_ref().unwrap()["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|file| file["language"] == "Acf")
    );
    let ip_core = &project_info.response_result.as_ref().unwrap()["ipCores"][0];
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

    send_request(
        &client,
        3,
        "alchitry/componentSource",
        json!({ "uri": "alchitry-component:/Conditioning/reset_conditioner.luc" }),
    );
    let component = response(&client, 3);
    assert!(component.response_result.is_ok(), "{component:#?}");
    assert!(
        component.response_result.unwrap()["text"]
            .as_str()
            .unwrap()
            .contains("module reset_conditioner")
    );

    send_notification(
        &client,
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": acf_uri,
                "languageId": "acf",
                "version": 1,
                "text": acf_text
            }
        }),
    );
    let acf_diagnostics = published_diagnostics(&client);
    assert_eq!(acf_diagnostics["uri"], acf_uri.as_str());
    assert!(
        acf_diagnostics["diagnostics"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    send_request(
        &client,
        4,
        "textDocument/formatting",
        json!({
            "textDocument": { "uri": acf_uri },
            "options": { "tabSize": 4, "insertSpaces": true }
        }),
    );
    let formatted = response(&client, 4);
    assert!(formatted.response_result.is_ok(), "{formatted:#?}");
    assert!(
        !formatted
            .response_result
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );

    send_request(&client, 5, "shutdown", Value::Null);
    assert!(response(&client, 5).response_result.is_ok());
    send_notification(&client, "exit", Value::Null);
    server_thread.join().unwrap().unwrap();
}
