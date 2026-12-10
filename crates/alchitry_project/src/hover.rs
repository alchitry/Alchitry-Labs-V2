use alchitry_diagnostics::FileId;
use text_size::{TextRange, TextSize};

use crate::completion::symbol_key_name;
use crate::{Language, SymbolKey, Workspace};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverDeclaration {
    pub line: String,
    pub language: Language,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceHover {
    pub range: TextRange,
    pub text: String,
    pub declaration: Option<HoverDeclaration>,
}

impl Workspace {
    pub fn hover(&mut self, file: FileId, offset: TextSize) -> Option<WorkspaceHover> {
        let diagnostics = self.diagnostics();
        if let Some(diagnostic) = diagnostics.iter().find(|diagnostic| {
            diagnostic.file == file
                && (diagnostic.range.contains(offset)
                    || (diagnostic.range.is_empty() && diagnostic.range.start() == offset))
        }) {
            return Some(WorkspaceHover {
                range: diagnostic.range,
                text: format!("{}: {}", diagnostic.severity.as_str(), diagnostic.message),
                declaration: None,
            });
        }
        let occurrences = self.symbol_occurrences();
        let occurrence = occurrences
            .iter()
            .find(|occurrence| occurrence.file == file && occurrence.range.contains(offset))?
            .clone();
        let name = symbol_key_name(&occurrence.key).or_else(|| {
            self.file(occurrence.file).and_then(|file| {
                file.text
                    .get(
                        u32::from(occurrence.range.start()) as usize
                            ..u32::from(occurrence.range.end()) as usize,
                    )
                    .map(str::to_owned)
            })
        })?;
        let kind = match occurrence.key {
            SymbolKey::Module(_) => "module",
            SymbolKey::Port(_, _) => "port",
            SymbolKey::Param(_, _) => "parameter",
            SymbolKey::LucidLocal(_, _) | SymbolKey::SvLocal(_, _) => "local symbol",
            SymbolKey::Global(_, _) => "global symbol",
            SymbolKey::GlobalEnumVariant(_, _, _) => "enum variant",
        };
        let declaration = occurrences
            .iter()
            .find(|candidate| candidate.key == occurrence.key && candidate.decl)
            .and_then(|decl| {
                let decl_file = self.file(decl.file)?;
                let line = line_containing_offset(&decl_file.text, decl.range.start())?;
                Some(HoverDeclaration {
                    line,
                    language: decl_file.language,
                })
            });
        Some(WorkspaceHover {
            range: occurrence.range,
            text: format!("{kind} {name}"),
            declaration,
        })
    }
}

fn line_containing_offset(text: &str, offset: TextSize) -> Option<String> {
    let offset = (u32::from(offset) as usize).min(text.len());
    let start = text[..offset].rfind('\n').map_or(0, |index| index + 1);
    let end = text[offset..]
        .find('\n')
        .map_or(text.len(), |index| offset + index);
    let line = text[start..end].trim_end_matches('\r').trim();
    (!line.is_empty()).then(|| line.to_owned())
}
