use std::collections::HashMap;

use alchitry_diagnostics::FileId;
use text_size::TextSize;

use crate::{Language, SymbolKey, Workspace};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionKind {
    Module,
    Global,
    Param,
    Port,
    Signal,
    Dff,
    Fsm,
    FsmState,
    Constant,
    Struct,
    StructMember,
    Enum,
    EnumMember,
    Keyword,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceCompletion {
    pub label: String,
    pub kind: CompletionKind,
    pub detail: Option<String>,
    pub insert_text: Option<String>,
}

impl Workspace {
    pub fn completions(&mut self, file: FileId, offset: TextSize) -> Vec<WorkspaceCompletion> {
        let Some(source) = self.file(file).cloned() else {
            return Vec::new();
        };
        let cursor = (u32::from(offset) as usize).min(source.text.len());
        let Some(before_cursor) = source.text.get(..cursor) else {
            return Vec::new();
        };
        let start = before_cursor
            .char_indices()
            .rev()
            .take_while(|(_, character)| is_identifier_continue(*character))
            .last()
            .map(|(offset, _)| offset)
            .unwrap_or(before_cursor.len());
        let prefix = &before_cursor[start..];
        if prefix.is_empty() {
            return Vec::new();
        }

        let keywords: &[&str] = match source.language {
            Language::Lucid => &[
                "always", "case", "default", "else", "enum", "for", "global", "if", "in", "module",
                "repeat", "sig", "struct", "switch", "when",
            ],
            Language::SystemVerilog | Language::SystemVerilogHeader => &[
                "always_comb",
                "always_ff",
                "always_latch",
                "assign",
                "begin",
                "case",
                "default",
                "else",
                "end",
                "endcase",
                "endmodule",
                "function",
                "if",
                "input",
                "integer",
                "localparam",
                "logic",
                "module",
                "output",
                "parameter",
                "reg",
                "struct",
                "typedef",
                "wire",
            ],
            Language::Acf => &[],
            Language::Python | Language::NativeConstraint(_) | Language::Alp => &[],
        };
        let mut candidates = HashMap::<String, (CompletionKind, String)>::new();
        for keyword in keywords
            .iter()
            .copied()
            .filter(|keyword| keyword.starts_with(prefix))
        {
            candidates.insert(
                keyword.to_owned(),
                (CompletionKind::Keyword, "Keyword".to_owned()),
            );
        }
        for occurrence in self.symbol_occurrences().into_iter().filter(|occurrence| {
            occurrence.decl
                && matches!(
                    occurrence.language,
                    Language::Lucid | Language::SystemVerilog | Language::SystemVerilogHeader
                )
        }) {
            let Some(name) = symbol_key_name(&occurrence.key).or_else(|| {
                self.file(occurrence.file).and_then(|file| {
                    file.text
                        .get(
                            u32::from(occurrence.range.start()) as usize
                                ..u32::from(occurrence.range.end()) as usize,
                        )
                        .map(str::to_owned)
                })
            }) else {
                continue;
            };
            if name.starts_with(prefix) {
                let (kind, detail) = match &occurrence.key {
                    SymbolKey::Module(_) => (CompletionKind::Module, "Module"),
                    SymbolKey::Port(_, _) => (CompletionKind::Port, "Port"),
                    SymbolKey::Param(_, _) => (CompletionKind::Param, "Parameter"),
                    SymbolKey::Global(namespace, _) => (CompletionKind::Global, namespace.as_str()),
                    SymbolKey::GlobalEnumVariant(namespace, _, _) => {
                        (CompletionKind::EnumMember, namespace.as_str())
                    }
                    SymbolKey::LocalStructMember(_, _) => {
                        (CompletionKind::StructMember, "Struct member")
                    }
                    SymbolKey::GlobalStructMember(namespace, _, _) => {
                        (CompletionKind::StructMember, namespace.as_str())
                    }
                    SymbolKey::LucidLocal(_, _) | SymbolKey::SvLocal(_, _) => {
                        (CompletionKind::Signal, "Local symbol")
                    }
                };
                candidates
                    .entry(name)
                    .or_insert_with(|| (kind, detail.to_owned()));
            }
        }
        let mut completions = candidates
            .into_iter()
            .map(|(label, (kind, detail))| WorkspaceCompletion {
                label,
                kind,
                detail: Some(detail),
                insert_text: None,
            })
            .collect::<Vec<_>>();
        completions.sort_by(|left, right| left.label.cmp(&right.label));
        completions
    }
}

pub(crate) fn symbol_key_name(key: &SymbolKey) -> Option<String> {
    match key {
        SymbolKey::Module(name)
        | SymbolKey::Port(_, name)
        | SymbolKey::Param(_, name)
        | SymbolKey::Global(_, name)
        | SymbolKey::GlobalEnumVariant(_, _, name)
        | SymbolKey::GlobalStructMember(_, _, name) => Some(name.clone()),
        SymbolKey::LucidLocal(_, _)
        | SymbolKey::SvLocal(_, _)
        | SymbolKey::LocalStructMember(_, _) => None,
    }
}

fn is_identifier_continue(character: char) -> bool {
    character == '_' || character == '$' || character.is_alphanumeric()
}
