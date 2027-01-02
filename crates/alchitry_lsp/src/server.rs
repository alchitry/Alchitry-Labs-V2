use std::{fs, io};

use lsp_server::{Connection, Message, Notification, Request, Response};
use lsp_types::{
    CodeActionProviderCapability, CompletionOptions, FileChangeType, HoverProviderCapability,
    InitializeParams, OneOf, RenameOptions, ServerCapabilities, TextDocumentSyncCapability,
    TextDocumentSyncKind, TextDocumentSyncOptions,
};
use serde_json::{Value, json};

use crate::{
    diagnostics, handlers,
    state::{ServerState, has_extension, is_component_uri, normalize_path, uri_to_path},
};

const INVALID_PARAMS: i32 = -32602;
const METHOD_NOT_FOUND: i32 = -32601;
const INTERNAL_ERROR: i32 = -32603;

pub fn run_stdio() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (connection, io_threads) = Connection::stdio();
    let server_result = run(connection);
    let thread_result = io_threads
        .join()
        .map_err(|error| io::Error::other(error.to_string()));
    server_result.map_err(io::Error::other)?;
    thread_result?;
    Ok(())
}

pub fn run(connection: Connection) -> Result<(), String> {
    let initialization = connection
        .initialize(serde_json::to_value(server_capabilities()).map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())?;
    let params: InitializeParams = serde_json::from_value(initialization)
        .map_err(|error| format!("invalid initialize parameters: {error}"))?;
    let mut state = ServerState::new(params);

    'server: loop {
        let first = connection
            .receiver
            .recv()
            .map_err(|error| error.to_string())?;
        let mut batch = vec![first];
        batch.extend(connection.receiver.try_iter());
        let mut diagnostics_dirty = false;

        for message in batch {
            match message {
                Message::Request(request) => {
                    if connection
                        .handle_shutdown(&request)
                        .map_err(|error| error.to_string())?
                    {
                        break 'server;
                    }
                    let response = match handle_request(&mut state, &request, &connection) {
                        Ok(result) => Response::new_ok(request.id.clone(), result),
                        Err(error) => {
                            Response::new_err(request.id.clone(), error.code, error.message)
                        }
                    };
                    connection
                        .sender
                        .send(Message::Response(response))
                        .map_err(|error| error.to_string())?;
                }
                Message::Notification(notification) => {
                    if notification.method == "exit" {
                        break 'server;
                    }
                    diagnostics_dirty |= handle_notification(&mut state, notification);
                }
                Message::Response(_) => {}
            }
        }

        if diagnostics_dirty {
            diagnostics::publish_diagnostics(&mut state, &connection)?;
        }
        if state.project_changed {
            state.project_changed = false;
            connection
                .sender
                .send(Message::Notification(Notification::new(
                    "alchitry/projectChanged".to_owned(),
                    handlers::project_info_value(&state),
                )))
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn server_capabilities() -> ServerCapabilities {
    ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Options(
            TextDocumentSyncOptions {
                open_close: Some(true),
                change: Some(TextDocumentSyncKind::FULL),
                ..TextDocumentSyncOptions::default()
            },
        )),
        document_formatting_provider: Some(OneOf::Left(true)),
        rename_provider: Some(OneOf::Right(RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: Default::default(),
        })),
        definition_provider: Some(OneOf::Left(true)),
        references_provider: Some(OneOf::Left(true)),
        document_highlight_provider: Some(OneOf::Left(true)),
        completion_provider: Some(CompletionOptions {
            trigger_characters: Some(vec![
                ".".to_owned(),
                ":".to_owned(),
                "[".to_owned(),
                "(".to_owned(),
                "#".to_owned(),
                "`".to_owned(),
                "$".to_owned(),
            ]),
            ..CompletionOptions::default()
        }),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        code_action_provider: Some(CodeActionProviderCapability::Simple(true)),
        inlay_hint_provider: Some(OneOf::Left(true)),
        ..ServerCapabilities::default()
    }
}

fn handle_notification(state: &mut ServerState, notification: Notification) -> bool {
    match notification.method.as_str() {
        "initialized" => true,
        "textDocument/didOpen" => serde_json::from_value(notification.params)
            .map(|params: lsp_types::DidOpenTextDocumentParams| {
                let uri = params.text_document.uri;
                let uri_key = uri.as_str().to_owned();
                let document_path = uri_to_path(&uri);
                let version = params.text_document.version;
                if let Ok(document_path) = document_path
                    && let Ok((path, file_id)) =
                        state.upsert_text(&document_path, params.text_document.text)
                {
                    state
                        .open_documents
                        .insert(uri_key.clone(), (uri.clone(), path, file_id));
                    state.versions.insert(uri_key, version);
                }
                true
            })
            .unwrap_or(false),
        "textDocument/didChange" => serde_json::from_value(notification.params)
            .map(|params: lsp_types::DidChangeTextDocumentParams| {
                let uri = params.text_document.uri;
                if is_component_uri(&uri) {
                    return false;
                }
                let uri_key = uri.as_str().to_owned();
                let Some(change) = params.content_changes.last() else {
                    return false;
                };
                let Ok(path) = uri_to_path(&uri) else {
                    return false;
                };
                if let Ok((path, file_id)) = state.upsert_text(&path, change.text.clone()) {
                    state
                        .open_documents
                        .insert(uri_key.clone(), (uri, path, file_id));
                    state.versions.insert(uri_key, params.text_document.version);
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false),
        "textDocument/didClose" => serde_json::from_value(notification.params)
            .map(|params: lsp_types::DidCloseTextDocumentParams| {
                let uri = params.text_document.uri;
                let uri_key = uri.as_str();
                state.open_documents.remove(uri_key);
                state.versions.remove(uri_key);
                if is_component_uri(&uri) {
                    return true;
                }
                if let Ok(path) = uri_to_path(&uri) {
                    let path = normalize_path(&path);
                    if !state.is_open_path(&path) && state.file_ids.contains_key(&path) {
                        if !state.is_workspace_file(&path) {
                            state.workspace.remove_file(&path);
                            state.file_ids.remove(&path);
                        } else {
                            let role = state.role_for_path(&path);
                            if let Ok(text) = fs::read_to_string(&path) {
                                let _ = state.workspace.upsert_file(path, text, role);
                            } else {
                                state.workspace.remove_file(&path);
                                state.file_ids.remove(&path);
                            }
                        }
                    }
                }
                true
            })
            .unwrap_or(false),
        "workspace/didChangeWatchedFiles" => serde_json::from_value(notification.params)
            .map(|params: lsp_types::DidChangeWatchedFilesParams| {
                let mut changed = false;
                let mut project_changed = false;
                for event in params.changes {
                    let Ok(path) = uri_to_path(&event.uri) else {
                        continue;
                    };
                    let path = normalize_path(&path);
                    let is_open = state.is_open_path(&path);
                    project_changed |= has_extension(&path, "alp");
                    match event.typ {
                        FileChangeType::DELETED if !is_open => {
                            if state.file_ids.remove(&path).is_some() {
                                state.workspace.remove_file(&path);
                                changed = true;
                            }
                        }
                        FileChangeType::CREATED | FileChangeType::CHANGED if !is_open => {
                            let role = state.role_for_path(&path);
                            changed |= state.load_from_disk(&path, role).is_ok();
                        }
                        _ => {}
                    }
                }
                if project_changed {
                    state.scan_roots();
                    changed = true;
                }
                changed
            })
            .unwrap_or(false),
        "workspace/didChangeConfiguration" => serde_json::from_value(notification.params)
            .map(|params: lsp_types::DidChangeConfigurationParams| {
                state.apply_options(&params.settings, false);
                state.scan_roots();
                true
            })
            .unwrap_or(false),
        "alchitry/cancelBuild" => {
            state.cancel_build();
            false
        }
        _ => false,
    }
}

fn handle_request(
    state: &mut ServerState,
    request: &Request,
    connection: &Connection,
) -> Result<Value, ServerError> {
    match request.method.as_str() {
        "alchitry/build" => handlers::start_build(state, request, connection),
        "alchitry/cancelBuild" => Ok(json!({ "cancelled": state.cancel_build() })),
        "textDocument/formatting" => handlers::formatting(state, &request.params),
        "textDocument/prepareRename" => handlers::prepare_rename(state, &request.params),
        "textDocument/rename" => handlers::rename(state, &request.params),
        "textDocument/definition" => handlers::definition(state, &request.params),
        "textDocument/completion" => handlers::completion(state, &request.params),
        "textDocument/hover" => handlers::hover(state, &request.params),
        "textDocument/inlayHint" => handlers::inlay_hint(state, &request.params),
        "textDocument/references" => handlers::references(state, &request.params),
        "textDocument/documentHighlight" => handlers::document_highlight(state, &request.params),
        "textDocument/codeAction" => handlers::code_action(state, &request.params),
        "alchitry/projectInfo" => Ok(handlers::project_info_value(state)),
        "alchitry/componentSource" => handlers::component_source(state, request),
        _ => Err(ServerError {
            code: METHOD_NOT_FOUND,
            message: format!("unsupported method: {}", request.method),
        }),
    }
}

pub(crate) struct ServerError {
    pub(crate) code: i32,
    pub(crate) message: String,
}

impl ServerError {
    pub(crate) fn invalid_params(message: impl Into<String>) -> Self {
        Self {
            code: INVALID_PARAMS,
            message: message.into(),
        }
    }

    pub(crate) fn internal(error: impl ToString) -> Self {
        Self {
            code: INTERNAL_ERROR,
            message: error.to_string(),
        }
    }
}

pub(crate) fn decode_params<T: serde::de::DeserializeOwned>(
    value: &Value,
) -> Result<T, ServerError> {
    serde_json::from_value(value.clone())
        .map_err(|error| ServerError::invalid_params(error.to_string()))
}
