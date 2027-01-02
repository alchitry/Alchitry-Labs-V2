//! SystemVerilog symbol occurrence indexing (semantic `astli` sites plus
//! preprocessor `` `include `` and `` `define `` references).

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

use alchitry_diagnostics::FileId;
use astli::{
    sema::{
        Design, Elaboration, Hir, Resolution, ScopeKind, SiteKind, Sites, SymbolKind, SymbolRef,
        TypeKind,
    },
    syntax::SyntaxKind,
    text::{Origins, Span, clean},
};
use text_size::{TextRange, TextSize};

/// Classification of a local SystemVerilog declaration for hover and rename UI labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SvLocalKind {
    Net,
    Variable,
    Parameter,
    Typedef,
    Struct,
    Enum,
    EnumVariant,
    Instance,
    Function,
    Task,
    Genvar,
    Modport,
    Block,
    Other,
}

impl SvLocalKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Net => "net",
            Self::Variable => "variable",
            Self::Parameter => "parameter",
            Self::Typedef => "typedef",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::EnumVariant => "enum variant",
            Self::Instance => "instance",
            Self::Function => "function",
            Self::Task => "task",
            Self::Genvar => "genvar",
            Self::Modport => "modport",
            Self::Block => "block",
            Self::Other => "symbol",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SvSymbolKey {
    Module(String),
    Package(String),
    Interface(String),
    Class(FileId, TextRange),
    Port(String, String),
    Param(String, String),
    Local(FileId, TextRange, SvLocalKind),
    Field(FileId, TextRange),
    Macro(FileId, TextRange),
    Include(FileId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvOccurrence {
    pub file: FileId,
    pub range: TextRange,
    pub key: SvSymbolKey,
    pub decl: bool,
}

pub(crate) fn extract_occurrences(
    design: &Design,
    elaboration: &Elaboration,
    origins: &Origins,
    adapter_file_ids: &[FileId],
    skip_files: &HashSet<FileId>,
    source_by_path: &HashMap<PathBuf, FileId>,
    text_by_path: &HashMap<PathBuf, &str>,
) -> Vec<SvOccurrence> {
    let mut occurrences = Vec::new();
    for (index, (design_file, hir)) in design.files().enumerate() {
        if adapter_file_ids
            .get(index)
            .is_some_and(|file| skip_files.contains(file))
        {
            continue;
        }
        'sites: for site in Sites::new(design, design_file, origins).iter() {
            let spelled = origins.spelled(site.span);
            let text = origins.slice(spelled);
            let Some((file, range)) =
                occurrence_location(spelled, text, origins, source_by_path, text_by_path)
            else {
                continue;
            };
            if skip_files.contains(&file) {
                continue;
            }
            let Some((key, decl)) = (match site.kind {
                SiteKind::Declaration(symbol) => {
                    symbol_key(design, symbol, origins, source_by_path, text_by_path)
                        .map(|key| (key, true))
                }
                SiteKind::Use(_, Resolution::Declared(symbol)) => {
                    symbol_key(design, symbol, origins, source_by_path, text_by_path)
                        .map(|key| (key, false))
                }
                SiteKind::Definition {
                    instance,
                    definition,
                } => {
                    let key = match definition {
                        Some(symbol) => {
                            match symbol_key(design, symbol, origins, source_by_path, text_by_path)
                            {
                                Some(
                                    key @ (SvSymbolKey::Module(_) | SvSymbolKey::Interface(_)),
                                ) => key,
                                _ => continue 'sites,
                            }
                        }
                        None => {
                            let SymbolKind::Instance(instance) = &hir[instance].kind else {
                                continue 'sites;
                            };
                            SvSymbolKey::Module(instance.definition.text.to_string())
                        }
                    };
                    Some((key, false))
                }
                SiteKind::Formal { instance, formal } => {
                    let key = match formal {
                        Some(symbol) => {
                            symbol_key(design, symbol, origins, source_by_path, text_by_path)
                        }
                        None => {
                            let SymbolKind::Instance(instance_symbol) = &hir[instance].kind else {
                                continue 'sites;
                            };
                            let Some(is_parameter) =
                                unresolved_formal_side(hir, instance, spelled, origins)
                            else {
                                continue 'sites;
                            };
                            let module = instance_symbol.definition.text.to_string();
                            if is_parameter {
                                Some(SvSymbolKey::Param(module, text.to_owned()))
                            } else {
                                Some(SvSymbolKey::Port(module, text.to_owned()))
                            }
                        }
                    };
                    key.map(|key| (key, false))
                }
                SiteKind::Package(Some(symbol)) => {
                    symbol_key(design, symbol, origins, source_by_path, text_by_path)
                        .map(|key| (key, false))
                }
                SiteKind::Imported(Resolution::Declared(symbol)) => {
                    symbol_key(design, symbol, origins, source_by_path, text_by_path)
                        .map(|key| (key, false))
                }
                SiteKind::Target(_, Some(symbol)) => {
                    symbol_key(design, symbol, origins, source_by_path, text_by_path)
                        .map(|key| (key, false))
                }
                SiteKind::Field => Some((SvSymbolKey::Field(file, range), true)),
                SiteKind::Member { expr, scope } => {
                    let body = elaboration.body_at(design_file, scope);
                    elaboration.member(body, expr).and_then(|member| {
                        let decl_spelled = origins.spelled(member.span);
                        let (decl_file, decl_range) = occurrence_location(
                            decl_spelled,
                            &member.name,
                            origins,
                            source_by_path,
                            text_by_path,
                        )?;
                        Some((SvSymbolKey::Field(decl_file, decl_range), false))
                    })
                }
                SiteKind::Use(_, _)
                | SiteKind::Positional { .. }
                | SiteKind::Package(None)
                | SiteKind::Imported(_)
                | SiteKind::Target(_, None) => None,
            }) else {
                continue;
            };
            occurrences.push(SvOccurrence {
                file,
                range,
                key,
                decl,
            });
        }
    }

    extract_preprocessor_occurrences(origins, skip_files, source_by_path, &mut occurrences);

    occurrences.sort_by_key(|occurrence| {
        (
            occurrence.file,
            occurrence.range.start(),
            occurrence.range.end(),
            occurrence.decl,
        )
    });
    occurrences.dedup();
    occurrences
}

fn extract_preprocessor_occurrences(
    origins: &Origins,
    skip_files: &HashSet<FileId>,
    source_by_path: &HashMap<PathBuf, FileId>,
    occurrences: &mut Vec<SvOccurrence>,
) {
    // Index `` `include "..." `` directives pointing at workspace header files.
    for src_id in origins.files() {
        let Some(site) = origins.included_from(src_id) else {
            continue;
        };
        let Some(target_path) = origins.path(src_id) else {
            continue;
        };
        let Some(&target_file) = source_by_path.get(&clean(target_path)) else {
            continue;
        };
        if skip_files.contains(&target_file) {
            continue;
        }
        let site_spelled = origins.spelled(site);
        let Some(includer_path) = origins.path(site_spelled.src_id) else {
            continue;
        };
        let Some(&includer_file) = source_by_path.get(&clean(includer_path)) else {
            continue;
        };
        if skip_files.contains(&includer_file) {
            continue;
        }
        let site_text = origins.slice(site_spelled);
        let range = include_path_range(site_spelled.start, site_text);
        occurrences.push(SvOccurrence {
            file: includer_file,
            range,
            key: SvSymbolKey::Include(target_file),
            decl: false,
        });
    }

    // Index macro expansions and their `` `define `` declarations.
    for (_, expansion) in origins.expansions() {
        let Some(def_span) = expansion.def else {
            continue;
        };
        let def_spelled = origins.spelled(def_span);
        let Some(def_path) = origins.path(def_spelled.src_id) else {
            continue;
        };
        let Some(&def_file) = source_by_path.get(&clean(def_path)) else {
            continue;
        };
        if skip_files.contains(&def_file) {
            continue;
        }
        let def_text = origins.slice(def_spelled);
        let Some((def_name, def_range)) = macro_define_name_range(def_spelled.start, def_text)
        else {
            continue;
        };
        let key = SvSymbolKey::Macro(def_file, def_range);
        occurrences.push(SvOccurrence {
            file: def_file,
            range: def_range,
            key: key.clone(),
            decl: true,
        });

        let call_spelled = origins.spelled(expansion.name);
        let Some(call_path) = origins.path(call_spelled.src_id) else {
            continue;
        };
        let Some(&call_file) = source_by_path.get(&clean(call_path)) else {
            continue;
        };
        if skip_files.contains(&call_file) {
            continue;
        }
        let call_text = origins.slice(call_spelled);
        if let Some(stripped) = call_text.strip_prefix('`')
            && stripped == def_name
        {
            let call_range = TextRange::new(
                TextSize::from(call_spelled.start + 1),
                TextSize::from(call_spelled.end),
            );
            occurrences.push(SvOccurrence {
                file: call_file,
                range: call_range,
                key,
                decl: false,
            });
        }
    }
}

fn include_path_range(base_start: u32, site_text: &str) -> TextRange {
    for (open, close) in [('"', '"'), ('<', '>')] {
        if let Some(start) = site_text.find(open)
            && let Some(end_rel) = site_text[start + 1..].find(close)
        {
            let end = start + 1 + end_rel + 1;
            return TextRange::new(
                TextSize::from(base_start + start as u32),
                TextSize::from(base_start + end as u32),
            );
        }
    }
    let trimmed = site_text.trim_end();
    TextRange::new(
        TextSize::from(base_start),
        TextSize::from(base_start + trimmed.len() as u32),
    )
}

fn macro_define_name_range(base_start: u32, def_text: &str) -> Option<(&str, TextRange)> {
    let mut offset = 0usize;
    let mut saw_define = false;
    for token in astli::syntax::tokenize(def_text) {
        let len = token.len() as usize;
        let tok_start = offset;
        let tok_end = offset + len;
        offset = tok_end;
        if token.kind.is_trivia() || token.kind == SyntaxKind::EOF {
            continue;
        }
        let slice = def_text.get(tok_start..tok_end)?;
        if !saw_define {
            if slice == "`define" {
                saw_define = true;
                continue;
            }
            return None;
        }
        return Some((
            slice,
            TextRange::new(
                TextSize::from(base_start + tok_start as u32),
                TextSize::from(base_start + tok_end as u32),
            ),
        ));
    }
    None
}

fn sv_local_kind(kind: &SymbolKind) -> SvLocalKind {
    match kind {
        SymbolKind::Net(_) => SvLocalKind::Net,
        SymbolKind::Variable(_) | SymbolKind::Port(_) => SvLocalKind::Variable,
        SymbolKind::Parameter(_) => SvLocalKind::Parameter,
        SymbolKind::Typedef(ty) => match ty.kind {
            TypeKind::Struct { .. } => SvLocalKind::Struct,
            TypeKind::Enum(_) => SvLocalKind::Enum,
            _ => SvLocalKind::Typedef,
        },
        SymbolKind::EnumMember { .. } => SvLocalKind::EnumVariant,
        SymbolKind::Instance(_) => SvLocalKind::Instance,
        SymbolKind::Subroutine { keyword, .. } => {
            if *keyword == SyntaxKind::TASK_KW {
                SvLocalKind::Task
            } else {
                SvLocalKind::Function
            }
        }
        SymbolKind::Genvar(_) => SvLocalKind::Genvar,
        SymbolKind::Modport(_) => SvLocalKind::Modport,
        SymbolKind::Block(_) | SymbolKind::Label(_) => SvLocalKind::Block,
        _ => SvLocalKind::Other,
    }
}

fn symbol_key(
    design: &Design,
    symbol_ref: SymbolRef,
    origins: &Origins,
    source_by_path: &HashMap<PathBuf, FileId>,
    text_by_path: &HashMap<PathBuf, &str>,
) -> Option<SvSymbolKey> {
    let symbol = design.symbol(symbol_ref);
    let name = symbol.name.text.to_string();
    let hir = &design[symbol_ref.file];
    match &symbol.kind {
        SymbolKind::Definition { keyword, .. } => match keyword {
            SyntaxKind::PACKAGE_KW => Some(SvSymbolKey::Package(name)),
            SyntaxKind::INTERFACE_KW => Some(SvSymbolKey::Interface(name)),
            _ => Some(SvSymbolKey::Module(name)),
        },
        SymbolKind::Class(_) => occurrence_location(
            origins.spelled(symbol.name.span),
            &name,
            origins,
            source_by_path,
            text_by_path,
        )
        .map(|(file, range)| SvSymbolKey::Class(file, range)),
        SymbolKind::Port(_) => {
            if hir[symbol.scope].kind == ScopeKind::Definition {
                enclosing_definition_name(design, symbol_ref)
                    .map(|module| SvSymbolKey::Port(module, name))
            } else {
                occurrence_location(
                    origins.spelled(symbol.name.span),
                    &name,
                    origins,
                    source_by_path,
                    text_by_path,
                )
                .map(|(file, range)| SvSymbolKey::Local(file, range, SvLocalKind::Variable))
            }
        }
        SymbolKind::Parameter(param) => {
            let in_non_package_def = hir[symbol.scope].kind == ScopeKind::Definition
                && hir[symbol.scope].owner.is_some_and(|owner| {
                    matches!(
                        hir[owner].kind,
                        SymbolKind::Definition { keyword, .. }
                            if keyword != SyntaxKind::PACKAGE_KW
                    )
                });
            if in_non_package_def && !param.is_local() {
                enclosing_definition_name(design, symbol_ref)
                    .map(|module| SvSymbolKey::Param(module, name))
            } else {
                occurrence_location(
                    origins.spelled(symbol.name.span),
                    &name,
                    origins,
                    source_by_path,
                    text_by_path,
                )
                .map(|(file, range)| SvSymbolKey::Local(file, range, SvLocalKind::Parameter))
            }
        }
        kind => {
            let local_kind = sv_local_kind(kind);
            occurrence_location(
                origins.spelled(symbol.name.span),
                &name,
                origins,
                source_by_path,
                text_by_path,
            )
            .map(|(file, range)| SvSymbolKey::Local(file, range, local_kind))
        }
    }
}

pub(crate) fn enclosing_definition_name(design: &Design, symbol_ref: SymbolRef) -> Option<String> {
    let hir = &design[symbol_ref.file];
    let scope = hir.enclosing(design.symbol(symbol_ref).scope, ScopeKind::Definition)?;
    let owner = hir[scope].owner?;
    Some(
        design
            .symbol(SymbolRef {
                file: symbol_ref.file,
                symbol: owner,
            })
            .name
            .text
            .to_string(),
    )
}

pub(crate) fn unresolved_formal_side(
    hir: &Hir,
    instance: astli::sema::SymbolId,
    span: Span,
    origins: &Origins,
) -> Option<bool> {
    let SymbolKind::Instance(instance) = &hir[instance].kind else {
        return None;
    };
    for (is_parameter, arguments) in [(true, &instance.parameters), (false, &instance.connections)]
    {
        for argument in arguments {
            let name = match argument {
                astli::sema::Arg::Named { name, .. } | astli::sema::Arg::Implicit { name, .. } => {
                    name
                }
                astli::sema::Arg::Positional(_) | astli::sema::Arg::Wildcard(_) => continue,
            };
            if origins.spelled(name.span) == span {
                return Some(is_parameter);
            }
        }
    }
    None
}

pub(crate) fn occurrence_location(
    span: Span,
    expected: &str,
    origins: &Origins,
    source_by_path: &HashMap<PathBuf, FileId>,
    text_by_path: &HashMap<PathBuf, &str>,
) -> Option<(FileId, TextRange)> {
    let path = clean(origins.path(span.src_id)?);
    let file = *source_by_path.get(&path)?;
    let text = text_by_path.get(&path)?;
    let spelling = text.get(span.start as usize..span.end as usize)?;
    if spelling != expected {
        return None;
    }
    Some((
        file,
        TextRange::new(TextSize::from(span.start), TextSize::from(span.end)),
    ))
}
