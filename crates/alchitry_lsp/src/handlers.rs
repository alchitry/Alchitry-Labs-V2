use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use alchitry_boards::Board;
use alchitry_build::{prepare as prepare_build, run_prepared};
use alchitry_project::{CodeActionKind, SvFormatOptions};
use lsp_server::{Connection, Message, Notification, Request};
use lsp_types::{
    CodeAction, CodeActionKind as LspCodeActionKind, CodeActionOrCommand, CodeActionParams,
    CompletionParams, CompletionResponse, CompletionTextEdit, DocumentFormattingParams,
    DocumentHighlight, DocumentHighlightKind, GotoDefinitionResponse, InlayHintParams, Location,
    Range, ReferenceParams, RenameParams, TextDocumentPositionParams, TextEdit, WorkspaceEdit,
};
use serde_json::{Value, json};
use text_size::{TextRange, TextSize};

use crate::{
    lsp_convert::{
        LineIndex, from_lsp_position, from_lsp_range, to_lsp_completion, to_lsp_hover,
        to_lsp_inlay_hint, to_lsp_range,
    },
    server::{ServerError, decode_params},
    state::{ActiveBuild, ServerState, has_extension, path_to_uri, uri_to_path},
};

pub(crate) fn formatting(state: &mut ServerState, params: &Value) -> Result<Value, ServerError> {
    let params: DocumentFormattingParams = decode_params(params)?;
    let (_, file_id) = state
        .ensure_uri(&params.text_document.uri)
        .map_err(ServerError::invalid_params)?;
    let file = state
        .workspace
        .file(file_id)
        .ok_or_else(|| ServerError::invalid_params("document is unavailable"))?;
    let current_text = file.text.clone();
    let sv_options = Some(SvFormatOptions {
        indent: (params.options.tab_size as usize).clamp(1, 8),
        ..SvFormatOptions::default()
    });
    let formatted = state
        .workspace
        .format_with_options(file_id, sv_options)
        .map_err(ServerError::invalid_params)?;
    if formatted == current_text {
        return Ok(json!([]));
    }
    let range = full_range(&current_text);
    serde_json::to_value(vec![TextEdit::new(range, formatted)]).map_err(ServerError::internal)
}

pub(crate) fn prepare_rename(
    state: &mut ServerState,
    params: &Value,
) -> Result<Value, ServerError> {
    let params: TextDocumentPositionParams = decode_params(params)?;
    let (_, file_id) = state
        .ensure_uri(&params.text_document.uri)
        .map_err(ServerError::invalid_params)?;
    let file = state
        .workspace
        .file(file_id)
        .ok_or_else(|| ServerError::invalid_params("document is unavailable"))?;
    let index = LineIndex::new(&file.text);
    let Some(offset) = from_lsp_position(&index, params.position) else {
        return Ok(Value::Null);
    };
    let Ok(target) = state.workspace.prepare_rename(file_id, offset) else {
        return Ok(Value::Null);
    };
    serde_json::to_value(to_lsp_range(&index, target.range)).map_err(ServerError::internal)
}

#[allow(clippy::mutable_key_type)]
pub(crate) fn rename(state: &mut ServerState, params: &Value) -> Result<Value, ServerError> {
    let params: RenameParams = decode_params(params)?;
    let (_, file_id) = state
        .ensure_uri(&params.text_document_position.text_document.uri)
        .map_err(ServerError::invalid_params)?;
    let file = state
        .workspace
        .file(file_id)
        .ok_or_else(|| ServerError::invalid_params("document is unavailable"))?;
    let index = LineIndex::new(&file.text);
    let position = params.text_document_position.position;
    let Some(offset) = from_lsp_position(&index, position) else {
        return Err(ServerError::invalid_params(
            "position is outside the document",
        ));
    };
    let raw_edits = state
        .workspace
        .rename(file_id, offset, &params.new_name)
        .map_err(ServerError::invalid_params)?;
    let mut changes = HashMap::new();
    for (edit_file, range, new_text) in raw_edits {
        let Some(file) = state.workspace.file(edit_file) else {
            continue;
        };
        let uri = path_to_uri(&file.path).map_err(ServerError::internal)?;
        let edit_index = LineIndex::new(&file.text);
        changes
            .entry(uri)
            .or_insert_with(Vec::new)
            .push(TextEdit::new(to_lsp_range(&edit_index, range), new_text));
    }
    serde_json::to_value(WorkspaceEdit {
        changes: Some(changes),
        document_changes: None,
        change_annotations: None,
    })
    .map_err(ServerError::internal)
}

pub(crate) fn definition(state: &mut ServerState, params: &Value) -> Result<Value, ServerError> {
    let params: TextDocumentPositionParams = decode_params(params)?;
    let (_, file_id) = state
        .ensure_uri(&params.text_document.uri)
        .map_err(ServerError::invalid_params)?;
    let file = state
        .workspace
        .file(file_id)
        .ok_or_else(|| ServerError::invalid_params("document is unavailable"))?;
    let index = LineIndex::new(&file.text);
    let Some(offset) = from_lsp_position(&index, params.position) else {
        return Ok(Value::Null);
    };
    let Some(definition) = state.workspace.definition(file_id, offset) else {
        return Ok(Value::Null);
    };
    let Some(definition_file) = state.workspace.file(definition.file) else {
        return Ok(Value::Null);
    };
    let uri = path_to_uri(&definition_file.path).map_err(ServerError::internal)?;
    let def_index = LineIndex::new(&definition_file.text);
    serde_json::to_value(GotoDefinitionResponse::Scalar(Location::new(
        uri,
        to_lsp_range(&def_index, definition.range),
    )))
    .map_err(ServerError::internal)
}

pub(crate) fn completion(state: &mut ServerState, params: &Value) -> Result<Value, ServerError> {
    let params: CompletionParams = decode_params(params)?;
    let position = params.text_document_position;
    let (_, file_id) = state
        .ensure_uri(&position.text_document.uri)
        .map_err(ServerError::invalid_params)?;
    let current_text = state
        .workspace
        .file(file_id)
        .ok_or_else(|| ServerError::invalid_params("document is unavailable"))?
        .text
        .clone();
    let index = LineIndex::new(&current_text);
    let Some(offset) = from_lsp_position(&index, position.position) else {
        return Ok(json!([]));
    };
    let prefix_start = lsp_completion_prefix_start(&current_text, u32::from(offset) as usize);
    let prefix_range = TextRange::new(TextSize::from(prefix_start as u32), offset);
    let items = state
        .workspace
        .completions(file_id, offset)
        .into_iter()
        .enumerate()
        .map(|(idx, completion)| {
            let mut item = to_lsp_completion(&completion);
            if completion.label.starts_with('`') || completion.label.starts_with('$') {
                item.text_edit = Some(CompletionTextEdit::Edit(TextEdit::new(
                    to_lsp_range(&index, prefix_range),
                    completion
                        .insert_text
                        .clone()
                        .unwrap_or_else(|| completion.label.clone()),
                )));
                item.filter_text = Some(completion.label.clone());
            }
            item.sort_text = Some(format!("{idx:08}"));
            item
        })
        .collect();
    serde_json::to_value(CompletionResponse::Array(items)).map_err(ServerError::internal)
}

fn lsp_completion_prefix_start(text: &str, offset: usize) -> usize {
    let cursor = offset.min(text.len());
    let Some(before_cursor) = text.get(..cursor) else {
        return cursor;
    };
    let mut start = before_cursor
        .char_indices()
        .rev()
        .take_while(|(_, ch)| ch.is_alphanumeric() || matches!(ch, '_' | '$'))
        .last()
        .map(|(idx, _)| idx)
        .unwrap_or(before_cursor.len());
    if start > 0 && before_cursor.as_bytes().get(start - 1) == Some(&b'`') {
        start -= 1;
    }
    start
}

pub(crate) fn hover(state: &mut ServerState, params: &Value) -> Result<Value, ServerError> {
    let params: TextDocumentPositionParams = decode_params(params)?;
    let (_, file_id) = state
        .ensure_uri(&params.text_document.uri)
        .map_err(ServerError::invalid_params)?;
    let file = state
        .workspace
        .file(file_id)
        .ok_or_else(|| ServerError::invalid_params("document is unavailable"))?;
    let index = LineIndex::new(&file.text);
    let Some(offset) = from_lsp_position(&index, params.position) else {
        return Ok(Value::Null);
    };
    let result = state
        .workspace
        .hover(file_id, offset)
        .map(|hover| to_lsp_hover(&index, &hover));
    serde_json::to_value(result).map_err(ServerError::internal)
}

pub(crate) fn inlay_hint(state: &mut ServerState, params: &Value) -> Result<Value, ServerError> {
    let params: InlayHintParams = decode_params(params)?;
    let (_, file_id) = state
        .ensure_uri(&params.text_document.uri)
        .map_err(ServerError::invalid_params)?;
    let file = state
        .workspace
        .file(file_id)
        .ok_or_else(|| ServerError::invalid_params("document is unavailable"))?;
    let index = LineIndex::new(&file.text);
    let range = from_lsp_range(&index, params.range);
    let hints: Vec<_> = state
        .workspace
        .inlay_hints(file_id, range)
        .iter()
        .map(|hint| to_lsp_inlay_hint(&index, hint))
        .collect();
    serde_json::to_value(hints).map_err(ServerError::internal)
}

pub(crate) fn references(state: &mut ServerState, params: &Value) -> Result<Value, ServerError> {
    let params: ReferenceParams = decode_params(params)?;
    let position = params.text_document_position;
    let (_, file_id) = state
        .ensure_uri(&position.text_document.uri)
        .map_err(ServerError::invalid_params)?;
    let file = state
        .workspace
        .file(file_id)
        .ok_or_else(|| ServerError::invalid_params("document is unavailable"))?;
    let index = LineIndex::new(&file.text);
    let Some(offset) = from_lsp_position(&index, position.position) else {
        return Ok(json!([]));
    };
    let references = state.workspace.references(file_id, offset);
    let locations: Vec<_> = references
        .into_iter()
        .filter(|reference| params.context.include_declaration || !reference.decl)
        .filter_map(|reference| {
            let file = state.workspace.file(reference.file)?;
            let uri = path_to_uri(&file.path).ok()?;
            let ref_index = LineIndex::new(&file.text);
            Some(Location::new(
                uri,
                to_lsp_range(&ref_index, reference.range),
            ))
        })
        .collect();
    serde_json::to_value(locations).map_err(ServerError::internal)
}

pub(crate) fn document_highlight(
    state: &mut ServerState,
    params: &Value,
) -> Result<Value, ServerError> {
    let params: TextDocumentPositionParams = decode_params(params)?;
    let (_, file_id) = state
        .ensure_uri(&params.text_document.uri)
        .map_err(ServerError::invalid_params)?;
    let file = state
        .workspace
        .file(file_id)
        .ok_or_else(|| ServerError::invalid_params("document is unavailable"))?;
    let index = LineIndex::new(&file.text);
    let Some(offset) = from_lsp_position(&index, params.position) else {
        return Ok(json!([]));
    };
    let highlights: Vec<_> = state
        .workspace
        .document_highlights(file_id, offset)
        .into_iter()
        .filter_map(|occurrence| {
            let file = state.workspace.file(file_id)?;
            let highlight_index = LineIndex::new(&file.text);
            Some(DocumentHighlight {
                range: to_lsp_range(&highlight_index, occurrence.range),
                kind: Some(DocumentHighlightKind::TEXT),
            })
        })
        .collect();
    serde_json::to_value(highlights).map_err(ServerError::internal)
}

#[allow(clippy::mutable_key_type)]
pub(crate) fn code_action(state: &mut ServerState, params: &Value) -> Result<Value, ServerError> {
    let params: CodeActionParams = decode_params(params)?;
    let (_, file_id) = state
        .ensure_uri(&params.text_document.uri)
        .map_err(ServerError::invalid_params)?;
    let file = state
        .workspace
        .file(file_id)
        .ok_or_else(|| ServerError::invalid_params("document is unavailable"))?;
    let index = LineIndex::new(&file.text);
    let Some(range) = from_lsp_range(&index, params.range) else {
        return Ok(json!([]));
    };
    let actions = state.workspace.code_actions(file_id, range);
    let mut response = Vec::with_capacity(actions.len());
    for action in actions {
        let mut changes = HashMap::new();
        for (edit_file, edit_range, new_text) in action.edits {
            let Some(file) = state.workspace.file(edit_file) else {
                continue;
            };
            let uri = path_to_uri(&file.path).map_err(ServerError::internal)?;
            let edit_index = LineIndex::new(&file.text);
            changes
                .entry(uri)
                .or_insert_with(Vec::new)
                .push(TextEdit::new(
                    to_lsp_range(&edit_index, edit_range),
                    new_text,
                ));
        }
        let kind = match action.kind {
            CodeActionKind::QuickFix => LspCodeActionKind::QUICKFIX,
            CodeActionKind::Refactor => LspCodeActionKind::REFACTOR,
        };
        response.push(CodeActionOrCommand::CodeAction(CodeAction {
            title: action.title,
            kind: Some(kind),
            is_preferred: Some(action.is_preferred),
            edit: Some(WorkspaceEdit {
                changes: Some(changes),
                document_changes: None,
                change_annotations: None,
            }),
            ..CodeAction::default()
        }));
    }
    serde_json::to_value(response).map_err(ServerError::internal)
}

pub(crate) fn component_source(
    state: &mut ServerState,
    request: &Request,
) -> Result<Value, ServerError> {
    let requested = request
        .params
        .get("uri")
        .or_else(|| request.params.get("path"))
        .and_then(Value::as_str)
        .ok_or_else(|| ServerError::invalid_params("expected a component URI or path"))?;
    let path = requested
        .parse::<lsp_types::Uri>()
        .ok()
        .filter(|uri| uri.as_str().starts_with("alchitry-component:"))
        .and_then(|uri| uri_to_path(&uri).ok())
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| requested.to_owned());
    let component = state
        .workspace
        .component_source(&path)
        .ok_or_else(|| ServerError::invalid_params("component source was not found"))?;
    Ok(json!({
        "uri": component.path,
        "name": component.name,
        "description": component.description,
        "text": component.text,
    }))
}

pub(crate) fn start_build(
    state: &mut ServerState,
    request: &Request,
    connection: &Connection,
) -> Result<Value, ServerError> {
    if state
        .active_build
        .as_ref()
        .is_some_and(|build| build.running.load(Ordering::Acquire))
    {
        return Err(ServerError::invalid_params("a build is already running"));
    }
    let root = request
        .params
        .get("directory")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .or_else(|| state.project_path.clone())
        .or_else(|| state.roots.first().cloned())
        .ok_or_else(|| ServerError::invalid_params("no project or workspace directory is open"))?;
    let directory = if has_extension(&root, "alp") {
        root.parent()
            .unwrap_or_else(|| Path::new("."))
            .join("build")
    } else {
        root.join("build")
    };
    let prepared = prepare_build(&mut state.workspace, &directory)
        .map_err(|error| ServerError::invalid_params(error.to_string()))?;
    let config = state.build_config.clone();
    let cancelled = Arc::new(AtomicBool::new(false));
    let running = Arc::new(AtomicBool::new(true));
    state.active_build = Some(ActiveBuild {
        cancelled: cancelled.clone(),
        running: running.clone(),
    });
    let sender = connection.sender.clone();
    thread::spawn(move || {
        let output_sender = sender.clone();
        let result = run_prepared(prepared, &config, &cancelled, |line| {
            let _ = output_sender.send(Message::Notification(Notification::new(
                "alchitry/buildOutput".to_owned(),
                json!({ "text": line }),
            )));
        });
        running.store(false, Ordering::Release);
        let result = match result {
            Ok(result) => json!({
                "success": true,
                "status": result.status.code(),
                "directory": result.prepared.directory.display().to_string(),
                "bitstream": result.bitstream.map(|path| path.display().to_string()),
                "timing": result.timing.map(|timing| json!({
                    "status": timing.status,
                    "constraintsMet": timing.constraints_met,
                    "toolchain": timing.toolchain.label(),
                    "reportStage": timing.report_stage.label(),
                    "marginalWarning": timing.marginal_warning,
                    "wnsNs": timing.wns_ns,
                    "tnsNs": timing.tns_ns,
                    "whsNs": timing.whs_ns(),
                    "thsNs": timing.ths_ns(),
                    "wpwsNs": timing.wpws_ns(),
                    "fmaxMhz": timing.estimated_fmax_mhz(),
                    "failingEndpoints": timing.total_failing_endpoints(),
                    "checkpointPath": timing.checkpoint_path.as_ref().map(|p| p.display().to_string()),
                    "paths": timing.paths.iter().take(10).map(|path| json!({
                        "index": path.index,
                        "checkType": path.check_type.label(),
                        "slackNs": path.slack_ns,
                        "source": path.display_source(),
                        "destination": path.display_destination(),
                        "logicLevels": path.logic_levels,
                        "routePercent": path.route_percent(),
                        "diagnoses": path.diagnoses.iter().map(|d| d.badge.as_str()).collect::<Vec<_>>(),
                    })).collect::<Vec<_>>(),
                })),
            }),
            Err(error) => json!({ "success": false, "error": error.to_string() }),
        };
        let _ = sender.send(Message::Notification(Notification::new(
            "alchitry/buildFinished".to_owned(),
            result,
        )));
    });
    Ok(json!({ "started": true }))
}

pub(crate) fn project_info_value(state: &ServerState) -> Value {
    let Some(info) = state.workspace.project_info() else {
        let candidates = state
            .project_candidates
            .iter()
            .map(|path| {
                json!({
                    "path": path.display().to_string(),
                    "uri": path_to_uri(path).map(|uri| uri.to_string()).unwrap_or_default(),
                })
            })
            .collect::<Vec<_>>();
        return json!({
            "name": Value::Null,
            "board": Value::Null,
            "top": Value::Null,
            "files": [],
            "ipCores": [],
            "candidates": candidates,
        });
    };
    let files = info
        .files
        .iter()
        .map(|file| {
            json!({
                "id": file.id.0,
                "path": file.path.display().to_string(),
                "uri": path_to_uri(&file.path).map(|uri| uri.to_string()).unwrap_or_default(),
                "language": format!("{:?}", file.language),
                "role": format!("{:?}", file.role),
            })
        })
        .collect::<Vec<_>>();
    let candidates = state
        .project_candidates
        .clone()
        .into_iter()
        .chain(if state.project_candidates.is_empty() {
            info.candidates.clone()
        } else {
            Vec::new()
        })
        .map(|path| {
            json!({
                "path": path.display().to_string(),
                "uri": path_to_uri(&path).map(|uri| uri.to_string()).unwrap_or_default(),
            })
        })
        .collect::<Vec<_>>();
    json!({
        "name": info.name,
        "board": info.board.map(Board::name),
        "top": info.top,
        "topFile": info.top_file.and_then(|id| state.workspace.file(id)).map(|file| {
            json!({
                "path": file.path.display().to_string(),
                "uri": path_to_uri(&file.path).map(|uri| uri.to_string()).unwrap_or_default(),
            })
        }),
        "files": files,
        "ipCores": info.ip_cores.iter().map(|core| {
            let path_value = |path: &Path| json!({
                "path": path.display().to_string(),
                "uri": path_to_uri(path).map(|uri| uri.to_string()).unwrap_or_default(),
            });
            let stub = core.stub.and_then(|id| state.workspace.file(id)).map(|file| json!({
                "id": file.id.0,
                "path": file.path.display().to_string(),
                "uri": path_to_uri(&file.path).map(|uri| uri.to_string()).unwrap_or_default(),
            }));
            json!({
                "name": core.name,
                "vlnv": core.vlnv,
                "part": core.part,
                "stub": stub,
                "xci": core.xci.as_deref().map(path_value),
                "files": core.files.iter().map(|path| path_value(path)).collect::<Vec<_>>(),
                "simSources": core.sim_sources.iter().map(|path| path_value(path)).collect::<Vec<_>>(),
                "generated": core.generated,
            })
        }).collect::<Vec<_>>(),
        "candidates": candidates,
    })
}

fn full_range(text: &str) -> Range {
    let length = TextSize::from(text.len().min(u32::MAX as usize) as u32);
    to_lsp_range(
        &LineIndex::new(text),
        TextRange::new(TextSize::from(0), length),
    )
}
