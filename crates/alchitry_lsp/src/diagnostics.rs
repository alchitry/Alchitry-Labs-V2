use std::collections::{HashMap, HashSet};

use alchitry_diagnostics::{Diagnostic as CoreDiagnostic, FileId};
use alchitry_project::Workspace;
use lsp_server::{Connection, Message, Notification};
use lsp_types::{
    Diagnostic as LspDiagnostic, DiagnosticRelatedInformation, Location, PublishDiagnosticsParams,
    Uri,
};

use crate::{
    lsp_convert::{LineIndex, to_lsp_diagnostic_with_related, to_lsp_range},
    state::{ServerState, path_to_uri},
};

pub(crate) fn publish_diagnostics(
    state: &mut ServerState,
    connection: &Connection,
) -> Result<(), String> {
    let diagnostics = state.workspace.diagnostics();
    let mut by_file: HashMap<FileId, Vec<LspDiagnostic>> = HashMap::new();
    for diagnostic in &diagnostics {
        let Some(file) = state.workspace.file(diagnostic.file) else {
            continue;
        };
        by_file
            .entry(diagnostic.file)
            .or_default()
            .push(convert_diagnostic(diagnostic, &file.text, &state.workspace));
    }

    let current: HashSet<_> = state.open_documents.keys().cloned().collect();
    for uri_key in current.union(&state.published) {
        let params = if let Some((uri, _, file_id)) = state.open_documents.get(uri_key) {
            PublishDiagnosticsParams {
                uri: uri.clone(),
                diagnostics: by_file.get(file_id).cloned().unwrap_or_default(),
                version: state.versions.get(uri_key).copied(),
            }
        } else {
            PublishDiagnosticsParams {
                uri: uri_key.parse::<Uri>().map_err(|error| error.to_string())?,
                diagnostics: Vec::new(),
                version: None,
            }
        };
        connection
            .sender
            .send(Message::Notification(Notification::new(
                "textDocument/publishDiagnostics".to_owned(),
                serde_json::to_value(params).map_err(|error| error.to_string())?,
            )))
            .map_err(|error| error.to_string())?;
    }
    state.published = current;
    Ok(())
}

fn convert_diagnostic(
    diagnostic: &CoreDiagnostic,
    text: &str,
    workspace: &Workspace,
) -> LspDiagnostic {
    let index = LineIndex::new(text);
    let related_information = diagnostic
        .labels
        .iter()
        .filter_map(|label| {
            let file = workspace.file(label.file)?;
            let uri = path_to_uri(&file.path).ok()?;
            let label_index = LineIndex::new(&file.text);
            Some(DiagnosticRelatedInformation {
                location: Location::new(uri, to_lsp_range(&label_index, label.range)),
                message: label.message.clone(),
            })
        })
        .collect();
    to_lsp_diagnostic_with_related(&index, diagnostic, related_information)
}
