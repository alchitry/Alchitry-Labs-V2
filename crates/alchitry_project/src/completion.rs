use std::collections::{HashMap, HashSet};

use alchitry_diagnostics::FileId;
use text_size::TextSize;

use crate::{Language, SymbolKey, Workspace};

const MAX_PYTHON_COMPLETIONS: usize = 100;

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
    Instance,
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
        if source.language == Language::Lucid {
            let _ = self.diagnostics();
            let primitive_names = self.primitive_module_names();
            return lucid_analysis::lucid_completions_with_extra_modules(
                &self.db,
                self.project,
                source.source,
                offset,
                &primitive_names,
            )
            .into_iter()
            .map(|completion| WorkspaceCompletion {
                label: completion.label,
                kind: match completion.kind {
                    lucid_analysis::LucidCompletionKind::Module => CompletionKind::Module,
                    lucid_analysis::LucidCompletionKind::Global => CompletionKind::Global,
                    lucid_analysis::LucidCompletionKind::Param => CompletionKind::Param,
                    lucid_analysis::LucidCompletionKind::Port => CompletionKind::Port,
                    lucid_analysis::LucidCompletionKind::Signal => CompletionKind::Signal,
                    lucid_analysis::LucidCompletionKind::Dff => CompletionKind::Dff,
                    lucid_analysis::LucidCompletionKind::Constant => CompletionKind::Constant,
                    lucid_analysis::LucidCompletionKind::Struct => CompletionKind::Struct,
                    lucid_analysis::LucidCompletionKind::StructMember => {
                        CompletionKind::StructMember
                    }
                    lucid_analysis::LucidCompletionKind::Enum => CompletionKind::Enum,
                    lucid_analysis::LucidCompletionKind::EnumMember => CompletionKind::EnumMember,
                    lucid_analysis::LucidCompletionKind::Instance => CompletionKind::Instance,
                    lucid_analysis::LucidCompletionKind::Keyword => CompletionKind::Keyword,
                },
                detail: completion.detail,
                insert_text: None,
            })
            .collect();
        }
        if source.language == Language::Python {
            let mut candidates = crate::python::python_completions(self, file, offset);
            candidates.extend(self.python_checker_completions(file, offset));
            let prefix = completion_prefix(&source.text, offset);
            let mut seen = HashSet::new();
            let mut completions = candidates
                .into_iter()
                .filter(|completion| {
                    prefix.is_empty()
                        || lucid_analysis::completion_match_score(&completion.label, prefix)
                            .is_some()
                })
                .filter(|completion| seen.insert(completion.label.clone()))
                .map(|completion| WorkspaceCompletion {
                    label: completion.label,
                    kind: completion.kind,
                    detail: completion.detail,
                    insert_text: completion.insert_text,
                })
                .collect::<Vec<_>>();
            completions.sort_by_key(|completion| python_completion_tier(&completion.label, prefix));
            completions.truncate(MAX_PYTHON_COMPLETIONS);
            return completions;
        }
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
            Language::Python | Language::NativeConstraint(_) | Language::Alp | Language::Xci => &[],
        };
        let mut candidates = HashMap::<String, (CompletionKind, String)>::new();
        for keyword in keywords {
            candidates.insert(
                keyword.to_string(),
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
            let (kind, detail) = match &occurrence.key {
                SymbolKey::Module(_) => (CompletionKind::Module, "Module"),
                SymbolKey::Package(_) => (CompletionKind::Global, "Package"),
                SymbolKey::Interface(_) => (CompletionKind::Module, "Interface"),
                SymbolKey::Class(_, _) => (CompletionKind::Struct, "Class"),
                SymbolKey::Port(_, _) => (CompletionKind::Port, "Port"),
                SymbolKey::Param(_, _) => (CompletionKind::Param, "Parameter"),
                SymbolKey::Global(namespace, _) => (CompletionKind::Global, namespace.as_str()),
                SymbolKey::GlobalEnumVariant(namespace, _, _) => {
                    (CompletionKind::EnumMember, namespace.as_str())
                }
                SymbolKey::LocalStructMember(_, _) | SymbolKey::SvField(_, _) => {
                    (CompletionKind::StructMember, "Struct member")
                }
                SymbolKey::GlobalStructMember(namespace, _, _) => {
                    (CompletionKind::StructMember, namespace.as_str())
                }
                SymbolKey::SvMacro(_, _) => (CompletionKind::Constant, "Macro"),
                SymbolKey::Include(_) => continue,
                SymbolKey::LucidLocal(_, _) => (CompletionKind::Signal, "Local symbol"),
                SymbolKey::SvLocal(_, _, local_kind) => {
                    let (completion_kind, detail) = match local_kind {
                        sv_adapter::SvLocalKind::Net => (CompletionKind::Signal, "Net"),
                        sv_adapter::SvLocalKind::Variable => (CompletionKind::Signal, "Variable"),
                        sv_adapter::SvLocalKind::Parameter => {
                            (CompletionKind::Constant, "Parameter")
                        }
                        sv_adapter::SvLocalKind::Typedef => (CompletionKind::Signal, "Typedef"),
                        sv_adapter::SvLocalKind::Struct => (CompletionKind::Struct, "Struct"),
                        sv_adapter::SvLocalKind::Enum => (CompletionKind::Enum, "Enum"),
                        sv_adapter::SvLocalKind::EnumVariant => {
                            (CompletionKind::EnumMember, "Enum variant")
                        }
                        sv_adapter::SvLocalKind::Instance => (CompletionKind::Instance, "Instance"),
                        sv_adapter::SvLocalKind::Function => (CompletionKind::Signal, "Function"),
                        sv_adapter::SvLocalKind::Task => (CompletionKind::Signal, "Task"),
                        sv_adapter::SvLocalKind::Genvar => (CompletionKind::Signal, "Genvar"),
                        sv_adapter::SvLocalKind::Modport => (CompletionKind::Signal, "Modport"),
                        sv_adapter::SvLocalKind::Block => (CompletionKind::Signal, "Block"),
                        sv_adapter::SvLocalKind::Other => (CompletionKind::Signal, "Signal"),
                    };
                    (completion_kind, detail)
                }
            };
            candidates
                .entry(name)
                .or_insert_with(|| (kind, detail.to_owned()));
        }
        if matches!(
            source.language,
            Language::SystemVerilog | Language::SystemVerilogHeader
        ) {
            for name in self.primitive_module_names() {
                candidates
                    .entry(name)
                    .or_insert_with(|| (CompletionKind::Module, "Module".to_owned()));
            }
        }
        let mut completions = candidates
            .into_iter()
            .filter_map(|(label, (kind, detail))| {
                let score = lucid_analysis::completion_match_score(&label, prefix)?;
                Some((
                    score,
                    WorkspaceCompletion {
                        label,
                        kind,
                        detail: Some(detail),
                        insert_text: None,
                    },
                ))
            })
            .collect::<Vec<_>>();
        completions.sort_by(|left, right| left.1.label.cmp(&right.1.label));
        completions.dedup_by(|left, right| left.1.label == right.1.label);
        completions.sort_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| left.1.label.cmp(&right.1.label))
        });
        completions
            .into_iter()
            .map(|(_, completion)| completion)
            .collect()
    }
}

fn completion_prefix(text: &str, offset: TextSize) -> &str {
    let cursor = (u32::from(offset) as usize).min(text.len());
    let Some(before_cursor) = text.get(..cursor) else {
        return "";
    };
    let start = before_cursor
        .char_indices()
        .rev()
        .take_while(|(_, character)| is_identifier_continue(*character))
        .last()
        .map(|(offset, _)| offset)
        .unwrap_or(before_cursor.len());
    &before_cursor[start..]
}

fn python_completion_tier(label: &str, prefix: &str) -> u8 {
    if prefix.is_empty() || label.starts_with(prefix) {
        0
    } else if label
        .get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    {
        1
    } else {
        2
    }
}

pub(crate) fn symbol_key_name(key: &SymbolKey) -> Option<String> {
    match key {
        SymbolKey::Module(name)
        | SymbolKey::Package(name)
        | SymbolKey::Interface(name)
        | SymbolKey::Port(_, name)
        | SymbolKey::Param(_, name)
        | SymbolKey::Global(_, name)
        | SymbolKey::GlobalEnumVariant(_, _, name)
        | SymbolKey::GlobalStructMember(_, _, name) => Some(name.clone()),
        SymbolKey::Class(_, _)
        | SymbolKey::LucidLocal(_, _)
        | SymbolKey::SvLocal(_, _, _)
        | SymbolKey::SvField(_, _)
        | SymbolKey::SvMacro(_, _)
        | SymbolKey::Include(_)
        | SymbolKey::LocalStructMember(_, _) => None,
    }
}

fn is_identifier_continue(character: char) -> bool {
    character == '_' || character == '$' || character.is_alphanumeric()
}
