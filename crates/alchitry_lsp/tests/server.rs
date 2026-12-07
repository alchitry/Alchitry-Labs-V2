use std::{thread, time::Duration};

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

#[test]
fn initialize_open_diagnostics_formatting_and_rename_work_over_memory_connection() {
    let (client, server) = Connection::memory();
    let server_thread = thread::spawn(move || alchitry_lsp::run(server));
    let uri: Uri = "file:///tmp/alchitry-lsp-smoke.luc".parse().unwrap();
    let text = "module top () {\nsig total=unknown_signal\n}\n";

    send_request(
        &client,
        1,
        "initialize",
        json!({
            "processId": null,
            "rootUri": "file:///tmp/alchitry-lsp-test-root",
            "workspaceFolders": [{
                "uri": "file:///tmp/alchitry-lsp-test-root",
                "name": "test"
            }],
            "capabilities": {},
            "initializationOptions": { "lint": false }
        }),
    );
    let initialized = response(&client, 1);
    assert!(initialized.error.is_none(), "{initialized:#?}");
    assert!(initialized.result.unwrap()["capabilities"]["renameProvider"].is_object());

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
    assert!(formatted.error.is_none(), "{formatted:#?}");
    let edits = formatted.result.unwrap();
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
    assert!(renamed.error.is_none(), "{renamed:#?}");
    let edit = &renamed.result.unwrap()["changes"][uri.as_str()][0];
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
    assert!(shutdown.error.is_none(), "{shutdown:#?}");
    send_notification(&client, "exit", Value::Null);
    server_thread.join().unwrap().unwrap();
}
