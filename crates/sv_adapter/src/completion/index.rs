use std::collections::{HashMap, HashSet, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use astli::{
    parse::SyntaxTree,
    syntax::{SyntaxElement, SyntaxKind, SyntaxNode, tokenize},
};

use crate::SvSource;
use crate::syntax_util::{clean_ident, first_ident};

use super::{
    SvCompletionContext, SvCompletionKind,
    scope::{
        collect_param_decl, collect_param_names, collect_port_node, collect_typedef,
        collect_var_decl, subroutine_name, unit_name,
    },
};

/// `(field_name, field_type_name, field_array_dims)` for struct/union member completions.
pub(super) type StructField = (String, String, usize);

#[derive(Clone, Debug)]
pub(super) struct LocalEntry {
    pub(super) name: String,
    pub(super) kind: SvCompletionKind,
    pub(super) detail: Option<String>,
    /// Resolved or syntactic type name (e.g. `pkt_t`, `pkg::pkt_t`, `bus_if`, `bus_if.master`)
    /// or module name for instances, used to power `<expr>.` completions.
    pub(super) type_name: Option<String>,
    /// Inline struct/union fields if declared anonymously (e.g. `struct packed { ... } pkt;`).
    pub(super) inline_fields: Vec<StructField>,
    /// Number of packed + unpacked array dimensions on this declaration (excluding builtin scalar vectors).
    pub(super) array_dims: usize,
}

#[derive(Clone, Debug, Default)]
pub(super) struct InterfaceInfo {
    pub(super) params: Vec<(String, Option<String>)>,
    pub(super) members: Vec<LocalEntry>,
    pub(super) modports: HashMap<String, Vec<String>>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct WorkspaceSvIndex {
    pub(super) packages: HashMap<String, Vec<LocalEntry>>,
    pub(super) interfaces: HashMap<String, InterfaceInfo>,
    pub(super) typedef_fields: HashMap<String, Vec<StructField>>,
    pub(super) typedef_aliases: HashMap<String, String>,
    pub(super) macros: Vec<(String, Option<String>)>,
    pub(super) global_typedefs: Vec<LocalEntry>,
}

#[derive(Clone, Debug)]
struct CachedFileSvIndex {
    content_hash: u64,
    text_len: usize,
    data: WorkspaceSvIndex,
}

/// Per-file content-hash-cached workspace index for SystemVerilog completion
/// (packages, interfaces, global typedefs, struct fields, typedef aliases, macros).
///
/// Calling [`SvCompletionIndex::sync`] re-indexes only files whose contents changed
/// and reuses cached entries for every unchanged file in the project.
#[derive(Clone, Debug, Default)]
pub struct SvCompletionIndex {
    by_file: HashMap<FileId, CachedFileSvIndex>,
    file_order: Vec<FileId>,
    pub(super) merged: WorkspaceSvIndex,
    hits: usize,
    misses: usize,
}

impl SvCompletionIndex {
    /// Incrementally updates the index for the supplied workspace files, reparsing only
    /// files whose content hash or length changed since the last sync.
    pub fn sync(&mut self, sources: &[SvSource], headers: &[SvSource], extra_sources: &[SvSource]) {
        let mut active_order =
            Vec::with_capacity(headers.len() + sources.len() + extra_sources.len());
        let mut active_ids = HashSet::with_capacity(active_order.capacity());
        let mut dirty = false;

        for src in headers
            .iter()
            .chain(sources.iter())
            .chain(extra_sources.iter())
        {
            if !active_ids.insert(src.file) {
                continue;
            }
            active_order.push(src.file);
            let content_hash = hash_completion_text(&src.text);
            let text_len = src.text.len();
            let unchanged = self
                .by_file
                .get(&src.file)
                .is_some_and(|e| e.content_hash == content_hash && e.text_len == text_len);
            if unchanged {
                self.hits += 1;
            } else {
                self.misses += 1;
                dirty = true;
                let mut data = WorkspaceSvIndex::default();
                let mut seen_macros = HashSet::new();
                index_sv_text(&src.text, &mut data, &mut seen_macros);
                self.by_file.insert(
                    src.file,
                    CachedFileSvIndex {
                        content_hash,
                        text_len,
                        data,
                    },
                );
            }
        }

        let prev_len = self.by_file.len();
        self.by_file.retain(|id, _| active_ids.contains(id));
        if self.by_file.len() != prev_len || self.file_order != active_order {
            dirty = true;
            self.file_order = active_order;
        }

        if dirty {
            self.rebuild_merged();
        }
    }

    /// Returns `(cache_hits, cache_misses)` accumulated across [`Self::sync`] calls.
    pub fn stats(&self) -> (usize, usize) {
        (self.hits, self.misses)
    }

    pub fn clear(&mut self) {
        self.by_file.clear();
        self.file_order.clear();
        self.merged = WorkspaceSvIndex::default();
        self.hits = 0;
        self.misses = 0;
    }

    pub(super) fn matches_file(&self, file: FileId, text: &str) -> bool {
        self.by_file.get(&file).is_some_and(|entry| {
            entry.text_len == text.len() && entry.content_hash == hash_completion_text(text)
        })
    }

    fn rebuild_merged(&mut self) {
        let mut merged = WorkspaceSvIndex::default();
        let mut seen_macros = HashSet::new();
        for file_id in &self.file_order {
            let Some(entry) = self.by_file.get(file_id) else {
                continue;
            };
            for (pkg, members) in &entry.data.packages {
                merged
                    .packages
                    .entry(pkg.clone())
                    .or_default()
                    .extend(members.iter().cloned());
            }
            for (iface, info) in &entry.data.interfaces {
                merged.interfaces.insert(iface.clone(), info.clone());
            }
            for (td, fields) in &entry.data.typedef_fields {
                merged.typedef_fields.insert(td.clone(), fields.clone());
            }
            for (td, alias) in &entry.data.typedef_aliases {
                merged.typedef_aliases.insert(td.clone(), alias.clone());
            }
            for (name, detail) in &entry.data.macros {
                if seen_macros.insert(name.clone()) {
                    merged.macros.push((name.clone(), detail.clone()));
                }
            }
            merged
                .global_typedefs
                .extend(entry.data.global_typedefs.iter().cloned());
        }
        self.merged = merged;
    }
}

fn hash_completion_text(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

pub(super) fn build_workspace_index(ctx: &SvCompletionContext<'_>) -> WorkspaceSvIndex {
    let mut index = WorkspaceSvIndex::default();
    let mut seen_macros = HashSet::new();

    // Index the active file first (using its live unsaved buffer text), then all other files.
    index_sv_text(ctx.text, &mut index, &mut seen_macros);
    for src in ctx
        .headers
        .iter()
        .chain(ctx.sources.iter())
        .chain(ctx.extra_sources.iter())
    {
        if src.file == ctx.file {
            continue;
        }
        index_sv_text(&src.text, &mut index, &mut seen_macros);
    }

    index
}

fn index_sv_text(text: &str, index: &mut WorkspaceSvIndex, seen_macros: &mut HashSet<String>) {
    let may_have_define = text.contains("`define");
    let may_have_decl =
        text.contains("package") || text.contains("interface") || text.contains("typedef");
    if !may_have_define && !may_have_decl {
        return;
    }

    // Single token pass: extract `` `define `` macros AND check whether `package`/`interface`/`typedef`
    // actually appear as real SV keywords (skipping comments and string literals!).
    let mut has_indexable_kw = false;
    for tok in tokenize(text) {
        match tok.kind {
            SyntaxKind::TICK_IDENT
                if may_have_define
                    && tok.text(text) == "`define"
                    && let Some(rest_of_file) = text.get(tok.end as usize..) =>
            {
                let rest = rest_of_file
                    .split('\n')
                    .next()
                    .unwrap_or(rest_of_file)
                    .trim_end_matches('\r');
                if !rest.chars().next().is_some_and(char::is_whitespace) {
                    continue;
                }
                let after = rest.trim_start();
                let name_len = after
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                    .count();
                if name_len > 0 {
                    let name = after[..name_len].to_owned();
                    if seen_macros.insert(name.clone()) {
                        let body = after[name_len..].trim();
                        let detail = if body.is_empty() {
                            Some("Macro".to_owned())
                        } else {
                            Some(format!("`define {name} {body}"))
                        };
                        index.macros.push((name, detail));
                    }
                }
            }
            SyntaxKind::PACKAGE_KW | SyntaxKind::INTERFACE_KW | SyntaxKind::TYPEDEF_KW => {
                has_indexable_kw = true;
            }
            _ => {}
        }
    }

    if !has_indexable_kw {
        return;
    }

    let tree = SyntaxTree::parse(PathBuf::from("__index.sv"), text.to_owned());
    let root = tree.root();

    for item in root.children() {
        match item.kind() {
            SyntaxKind::PACKAGE_DECL => {
                let Some(pkg_name) = unit_name(&item) else {
                    continue;
                };
                let mut members = Vec::new();
                for child in item.children() {
                    match child.kind() {
                        SyntaxKind::TYPEDEF => collect_typedef(
                            &child,
                            Some(&pkg_name),
                            &mut members,
                            &mut index.typedef_fields,
                            &mut index.typedef_aliases,
                        ),
                        SyntaxKind::PARAM_DECL => {
                            let _ = collect_param_decl(&child, None, &mut members);
                        }
                        SyntaxKind::VAR_DECL => collect_var_decl(&child, &mut members),
                        SyntaxKind::FUNCTION_DECL | SyntaxKind::TASK_DECL => {
                            if let Some(name) = subroutine_name(&child) {
                                members.push(LocalEntry {
                                    name,
                                    kind: SvCompletionKind::Function,
                                    detail: Some(if child.kind() == SyntaxKind::FUNCTION_DECL {
                                        "Function".to_owned()
                                    } else {
                                        "Task".to_owned()
                                    }),
                                    type_name: None,
                                    inline_fields: Vec::new(),
                                    array_dims: 0,
                                });
                            }
                        }
                        _ => {}
                    }
                }
                index.packages.entry(pkg_name).or_default().extend(members);
            }
            SyntaxKind::INTERFACE_DECL => {
                let Some(iface_name) = unit_name(&item) else {
                    continue;
                };
                let mut info = InterfaceInfo::default();
                for child in item.children() {
                    match child.kind() {
                        SyntaxKind::PARAM_PORT_LIST => {
                            let mut sticky_local = false;
                            for p in child
                                .children()
                                .filter(|n| n.kind() == SyntaxKind::PARAM_DECL)
                            {
                                sticky_local =
                                    collect_param_names(&p, sticky_local, &mut info.params);
                            }
                        }
                        SyntaxKind::PORT_LIST => {
                            for p in child.children().filter(|n| n.kind() == SyntaxKind::PORT) {
                                collect_port_node(&p, &mut info.members);
                            }
                        }
                        SyntaxKind::VAR_DECL => collect_var_decl(&child, &mut info.members),
                        SyntaxKind::PARAM_DECL => {
                            let _ = collect_param_decl(&child, None, &mut info.members);
                        }
                        SyntaxKind::FUNCTION_DECL | SyntaxKind::TASK_DECL => {
                            if let Some(name) = subroutine_name(&child) {
                                info.members.push(LocalEntry {
                                    name,
                                    kind: SvCompletionKind::Function,
                                    detail: Some("Interface method".to_owned()),
                                    type_name: None,
                                    inline_fields: Vec::new(),
                                    array_dims: 0,
                                });
                            }
                        }
                        SyntaxKind::MODPORT_DECL => {
                            for mp in child.children().filter(|n| n.kind() == SyntaxKind::MODPORT) {
                                if let Some(mp_name) = first_ident(&mp) {
                                    let mp_ports = collect_modport_port_names(&mp);
                                    info.modports.insert(mp_name, mp_ports);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                index.interfaces.insert(iface_name, info);
            }
            SyntaxKind::TYPEDEF => {
                collect_typedef(
                    &item,
                    None,
                    &mut index.global_typedefs,
                    &mut index.typedef_fields,
                    &mut index.typedef_aliases,
                );
            }
            _ => {}
        }
    }
}

fn collect_modport_port_names(modport: &SyntaxNode) -> Vec<String> {
    let mut names = Vec::new();
    let mut paren_depth = 0usize;
    for el in modport.descendants_with_tokens() {
        let SyntaxElement::Token(tok) = el else {
            continue;
        };
        match tok.kind() {
            SyntaxKind::L_PAREN => paren_depth += 1,
            SyntaxKind::R_PAREN => paren_depth = paren_depth.saturating_sub(1),
            SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT if paren_depth == 1 => {
                names.push(clean_ident(&tok));
            }
            _ => {}
        }
    }
    names
}
