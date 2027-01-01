use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

use alchitry_diagnostics::FileId;
use alchitry_project::Language;
use alchitry_sim::NameMap;
use alchitry_waveform::{EnumStateTable, WaveSignal};
use lucid_syntax::ast;
use regex::Regex;

use crate::services::document::DocumentStore;

/// Exact source declaration location resolved for a waveform signal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SignalSourceLocation {
    pub(crate) path: PathBuf,
    pub(crate) file_id: Option<FileId>,
    pub(crate) offset: usize,
    pub(crate) line_1_based: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DeclSite {
    offset: usize,
    line_1_based: u32,
}

#[derive(Clone, Debug)]
struct ModuleSourceInfo {
    file_id: FileId,
    path: PathBuf,
    module_site: DeclSite,
    declarations: HashMap<String, DeclSite>,
}

/// Extracted FSM/enum state tables and signal declaration locations across project HDL sources.
#[derive(Clone, Debug, Default)]
pub(crate) struct ProjectWaveformIndex {
    /// `(module_name, base_signal_name)` -> decoded state table.
    fsm_by_module_signal: HashMap<(String, String), Arc<EnumStateTable>>,
    /// Unambiguous fallback `base_signal_name` -> state table (only when every module with that
    /// signal name uses the same enum table).
    fsm_by_signal_unique: HashMap<String, Arc<EnumStateTable>>,
    /// `(parent_module, inst_name)` -> child module type name.
    module_instances: HashMap<(String, String), String>,
    /// Unambiguous `inst_name` -> child module type name.
    global_instances: HashMap<String, String>,
    /// All known Lucid/SV module names.
    known_modules: HashSet<String>,
    /// Source declaration locations per module.
    modules: HashMap<String, ModuleSourceInfo>,
}

/// Lightweight document snapshot for building a [`ProjectWaveformIndex`].
pub(crate) struct SourceDocRef<'a> {
    pub(crate) id: FileId,
    pub(crate) path: &'a Path,
    pub(crate) language: Language,
    pub(crate) text: &'a str,
}

impl ProjectWaveformIndex {
    pub(crate) fn from_document_store(documents: &DocumentStore) -> Self {
        let docs: Vec<SourceDocRef<'_>> = documents
            .iter()
            .filter(|doc| {
                matches!(
                    doc.language,
                    Language::Lucid | Language::SystemVerilog | Language::SystemVerilogHeader
                )
            })
            .map(|doc| SourceDocRef {
                id: doc.id,
                path: &doc.path,
                language: doc.language,
                text: &doc.text,
            })
            .collect();
        Self::from_sources(&docs)
    }

    pub(crate) fn from_sources(docs: &[SourceDocRef<'_>]) -> Self {
        let mut index = Self::default();

        // Pass 1: collect global Lucid enums and SV typedef enums across all documents.
        let mut global_lucid_enums: HashMap<(String, String), Arc<EnumStateTable>> = HashMap::new();
        let mut global_sv_typedefs: HashMap<String, Arc<EnumStateTable>> = HashMap::new();

        for doc in docs {
            match doc.language {
                Language::Lucid => {
                    let parsed = lucid_syntax::parse(doc.text);
                    for item in parsed.tree().items() {
                        if let ast::Item::Global(global) = item
                            && let Some(global_name) = global.name().map(|n| n.text())
                        {
                            for stat in global.stats() {
                                if let ast::GlobalStat::Enum(enum_dec) = stat
                                    && let Some((enum_name, table)) = extract_lucid_enum(&enum_dec)
                                {
                                    global_lucid_enums
                                        .insert((global_name.clone(), enum_name), Arc::new(table));
                                }
                            }
                        }
                    }
                }
                Language::SystemVerilog | Language::SystemVerilogHeader => {
                    collect_sv_typedef_enums(doc.text, &mut global_sv_typedefs);
                }
                _ => {}
            }
        }

        // Pass 2: index modules, FSM signal bindings, submodule instances, and declaration sites.
        let mut signal_table_candidates: HashMap<String, Vec<Arc<EnumStateTable>>> = HashMap::new();
        let mut inst_candidates: HashMap<String, HashSet<String>> = HashMap::new();

        for doc in docs {
            match doc.language {
                Language::Lucid => {
                    index_lucid_document(
                        doc,
                        &global_lucid_enums,
                        &mut index,
                        &mut signal_table_candidates,
                        &mut inst_candidates,
                    );
                }
                Language::SystemVerilog | Language::SystemVerilogHeader => {
                    index_sv_document(
                        doc,
                        &global_sv_typedefs,
                        &mut index,
                        &mut signal_table_candidates,
                        &mut inst_candidates,
                    );
                }
                _ => {}
            }
        }

        for (sig_name, tables) in signal_table_candidates {
            if let Some(first) = tables.first()
                && tables.iter().all(|t| t == first)
            {
                index.fsm_by_signal_unique.insert(sig_name, first.clone());
            }
        }

        for (inst_name, mods) in inst_candidates {
            if mods.len() == 1
                && let Some(only) = mods.into_iter().next()
            {
                index.global_instances.insert(inst_name, only);
            }
        }

        index
    }

    /// Resolves an FSM/enum state table for a waveform signal, if one matches.
    pub(crate) fn resolve_fsm_table(
        &self,
        signal: &WaveSignal,
        target_module: Option<&str>,
    ) -> Option<Arc<EnumStateTable>> {
        let fits_width = |table: &EnumStateTable| -> bool {
            if signal.bits == 0 {
                return false;
            }
            if signal.bits >= 64 {
                return true;
            }
            let max_val = (1u64 << signal.bits) - 1;
            table.states.iter().all(|(v, _)| *v <= max_val)
        };
        let (scopes, candidates) = extract_scope_and_signal_candidates(signal);
        let module_candidates = self.resolve_candidate_modules(&scopes, target_module);

        for module in &module_candidates {
            for sig_name in &candidates {
                if let Some(table) = self
                    .fsm_by_module_signal
                    .get(&(module.clone(), sig_name.clone()))
                    && fits_width(table)
                {
                    return Some(table.clone());
                }
            }
        }

        // Fallback to unambiguous unique match if scope hierarchy was wrapped/renamed.
        for sig_name in &candidates {
            if let Some(table) = self.fsm_by_signal_unique.get(sig_name)
                && fits_width(table)
            {
                return Some(table.clone());
            }
        }

        None
    }

    /// Resolves a waveform signal back to its declaration site in project sources.
    pub(crate) fn resolve_signal_source(
        &self,
        signal: &WaveSignal,
        target_module: Option<&str>,
        name_map: Option<&NameMap>,
        documents: &DocumentStore,
    ) -> Option<SignalSourceLocation> {
        let (scopes, candidates) = extract_scope_and_signal_candidates(signal);
        let module_candidates = self.resolve_candidate_modules(&scopes, target_module);

        // 1. Try NameMap exact byte offsets when available.
        if let Some(map) = name_map {
            for module_name in &module_candidates {
                if let Some(mod_entry) = map
                    .modules
                    .iter()
                    .find(|m| m.lucid_module == *module_name || m.sv_module == *module_name)
                {
                    let matched_sig = mod_entry.signals.iter().find(|s| {
                        s.lucid_name == signal.name
                            || s.sv_name == signal.name
                            || candidates.iter().any(|c| {
                                s.lucid_name == *c
                                    || s.lucid_name.strip_suffix(".q") == Some(c.as_str())
                                    || s.lucid_name.strip_suffix(".d") == Some(c.as_str())
                            })
                    });
                    if let Some(sig_entry) = matched_sig
                        && let Some(doc) = find_doc_for_name_map_file(
                            documents,
                            &mod_entry.lucid_file,
                            &mod_entry.lucid_module,
                        )
                    {
                        let offset = (sig_entry.start as usize).min(doc.text.len());
                        return Some(SignalSourceLocation {
                            path: doc.path.clone(),
                            file_id: Some(doc.id),
                            offset,
                            line_1_based: line_1_based_at_offset(&doc.text, offset),
                        });
                    }
                }
            }
        }

        // 2. Try AST-indexed module + signal declarations.
        for module_name in &module_candidates {
            let Some(info) = self.modules.get(module_name) else {
                continue;
            };
            for sig_name in &candidates {
                if let Some(&site) = info.declarations.get(sig_name) {
                    return Some(SignalSourceLocation {
                        path: info.path.clone(),
                        file_id: Some(info.file_id),
                        offset: site.offset,
                        line_1_based: site.line_1_based,
                    });
                }
            }
        }

        // 3. Struct member expansion fallback: e.g. `top.mem_in.addr` -> `mem_in` in `top`.
        if scopes.len() >= 2 {
            let parent_scopes = &scopes[..scopes.len() - 1];
            let struct_base = strip_array_indices(scopes[scopes.len() - 1]);
            let parent_modules = self.resolve_candidate_modules(parent_scopes, target_module);
            for module_name in &parent_modules {
                if let Some(info) = self.modules.get(module_name)
                    && let Some(&site) = info.declarations.get(struct_base)
                {
                    return Some(SignalSourceLocation {
                        path: info.path.clone(),
                        file_id: Some(info.file_id),
                        offset: site.offset,
                        line_1_based: site.line_1_based,
                    });
                }
            }
        }

        // 4. Unique declaration across project when scope couldn't be resolved.
        for sig_name in &candidates {
            let mut matches = self
                .modules
                .values()
                .filter_map(|info| info.declarations.get(sig_name).map(|&site| (info, site)));
            if let Some((info, site)) = matches.next()
                && matches.next().is_none()
            {
                return Some(SignalSourceLocation {
                    path: info.path.clone(),
                    file_id: Some(info.file_id),
                    offset: site.offset,
                    line_1_based: site.line_1_based,
                });
            }
        }

        // 5. Fallback to the owning module declaration itself.
        for module_name in &module_candidates {
            if let Some(info) = self.modules.get(module_name) {
                return Some(SignalSourceLocation {
                    path: info.path.clone(),
                    file_id: Some(info.file_id),
                    offset: info.module_site.offset,
                    line_1_based: info.module_site.line_1_based,
                });
            }
        }

        None
    }

    fn resolve_candidate_modules(
        &self,
        scopes: &[&str],
        target_module: Option<&str>,
    ) -> Vec<String> {
        let mut results = Vec::new();
        let mut push_unique = |name: String| {
            if !results.contains(&name) {
                results.push(name);
            }
        };

        // Walk the scope chain from root -> leaf using module_instances & known_modules.
        let mut current_module: Option<String> = None;
        for (idx, &raw_seg) in scopes.iter().enumerate() {
            let seg = strip_array_indices(raw_seg);
            if idx == 0 {
                if self.known_modules.contains(seg) {
                    current_module = Some(seg.to_owned());
                } else if let Some(target) = target_module
                    && self.known_modules.contains(target)
                {
                    current_module = Some(target.to_owned());
                } else if let Some(child) = self.global_instances.get(seg) {
                    current_module = Some(child.clone());
                }
            } else if let Some(parent) = &current_module {
                if let Some(child) = self.module_instances.get(&(parent.clone(), seg.to_owned())) {
                    current_module = Some(child.clone());
                } else if self.known_modules.contains(seg) {
                    current_module = Some(seg.to_owned());
                } else if let Some(child) = self.global_instances.get(seg) {
                    current_module = Some(child.clone());
                }
            } else if self.known_modules.contains(seg) {
                current_module = Some(seg.to_owned());
            } else if let Some(child) = self.global_instances.get(seg) {
                current_module = Some(child.clone());
            }
        }

        if let Some(resolved) = current_module {
            push_unique(resolved);
        }

        // Also try innermost scope segment directly (in case a testbench named the instance
        // identically to the module or used a unique instance name).
        for &raw_seg in scopes.iter().rev() {
            let seg = strip_array_indices(raw_seg);
            if self.known_modules.contains(seg) {
                push_unique(seg.to_owned());
            }
            if let Some(child) = self.global_instances.get(seg) {
                push_unique(child.clone());
            }
        }

        if let Some(target) = target_module
            && self.known_modules.contains(target)
        {
            push_unique(target.to_owned());
        }

        results
    }
}

fn find_doc_for_name_map_file<'a>(
    documents: &'a DocumentStore,
    lucid_file: &str,
    lucid_module: &str,
) -> Option<&'a crate::services::document::DocumentModel> {
    let target_path = Path::new(lucid_file);
    if let Some(doc) = documents.iter().find(|doc| doc.path == target_path) {
        return Some(doc);
    }
    if let Some(doc) = documents.iter().find(|doc| doc.path.ends_with(target_path)) {
        return Some(doc);
    }
    let file_name = target_path.file_name();
    if let Some(name) = file_name {
        let mut matches = documents
            .iter()
            .filter(|doc| doc.path.file_name() == Some(name));
        if let Some(first) = matches.next()
            && matches.next().is_none()
        {
            return Some(first);
        }
    }
    documents.iter().find(|doc| {
        doc.path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|stem| stem == lucid_module)
    })
}

/// Splits a waveform signal's `full_path` into `(scope_segments, base_signal_candidates)`.
fn extract_scope_and_signal_candidates(signal: &WaveSignal) -> (Vec<&str>, Vec<String>) {
    let mut parts: Vec<&str> = signal.full_path.split('.').collect();
    // Handle `.q` / `.d` DFF suffixes: e.g. `counter.state.q` -> scopes `["counter"]`, base `"state"`.
    let raw_leaf = if parts.len() >= 2
        && matches!(parts.last().copied(), Some("q" | "d"))
        && (signal.name.ends_with(".q") || signal.name.ends_with(".d"))
    {
        parts.pop();
        parts.pop().unwrap_or(signal.name.as_str())
    } else {
        parts.pop().unwrap_or(signal.name.as_str())
    };

    fn push_candidate(candidates: &mut Vec<String>, name: &str) {
        let cleaned = strip_array_indices(name);
        if !cleaned.is_empty() && !candidates.iter().any(|c| c == cleaned) {
            candidates.push(cleaned.to_owned());
        }
    }

    let mut candidates = Vec::new();
    push_candidate(&mut candidates, raw_leaf);
    if let Some(stripped) = signal
        .name
        .strip_suffix(".q")
        .or_else(|| signal.name.strip_suffix(".d"))
    {
        push_candidate(&mut candidates, stripped);
    }
    push_candidate(&mut candidates, &signal.name);

    // Handle raw SystemVerilog-mangled Lucid DFF names (`D_<name>_q` / `D_<name>_d`).
    let unmangled_sources: Vec<String> = candidates.clone();
    for cand in unmangled_sources {
        if let Some(rest) = cand.strip_prefix("D_")
            && let Some(base) = rest.strip_suffix("_q").or_else(|| rest.strip_suffix("_d"))
        {
            push_candidate(&mut candidates, base);
        }
        if let Some(rest) = cand.strip_prefix("L_") {
            push_candidate(&mut candidates, rest);
        }
    }

    (parts, candidates)
}

fn strip_array_indices(name: &str) -> &str {
    name.split('[').next().unwrap_or(name)
}

fn line_1_based_at_offset(text: &str, offset: usize) -> u32 {
    let clamped = offset.min(text.len());
    (text[..clamped].bytes().filter(|&b| b == b'\n').count() + 1) as u32
}

fn decl_site(text: &str, offset: usize) -> DeclSite {
    DeclSite {
        offset,
        line_1_based: line_1_based_at_offset(text, offset),
    }
}

fn extract_lucid_enum(enum_dec: &ast::EnumDec) -> Option<(String, EnumStateTable)> {
    let name = enum_dec.name()?.text();
    if name.is_empty() {
        return None;
    }
    let states: Vec<(u64, String)> = enum_dec
        .variants()
        .enumerate()
        .map(|(idx, variant)| (idx as u64, variant.text()))
        .filter(|(_, variant)| !variant.is_empty())
        .collect();
    if states.is_empty() {
        return None;
    }
    Some((name.clone(), EnumStateTable::new(name, states)))
}

fn resolve_enum_name_path(
    names: &[String],
    local_enums: &HashMap<String, Arc<EnumStateTable>>,
    global_enums: &HashMap<(String, String), Arc<EnumStateTable>>,
) -> Option<Arc<EnumStateTable>> {
    match names {
        [enum_name] => local_enums.get(enum_name).cloned(),
        [global_name, enum_name] => global_enums
            .get(&(global_name.clone(), enum_name.clone()))
            .cloned(),
        _ => None,
    }
}

/// Checks if a Lucid `SignalWidth` references an enum width (`$width(E)`, `$width(G.E)`,
/// `E.WIDTH`, `G.E.WIDTH`).
fn enum_from_signal_width(
    width: &ast::SignalWidth,
    local_enums: &HashMap<String, Arc<EnumStateTable>>,
    global_enums: &HashMap<(String, String), Arc<EnumStateTable>>,
) -> Option<Arc<EnumStateTable>> {
    let sizes: Vec<ast::ArraySize> = width.array_sizes().collect();
    if sizes.len() != 1 {
        return None;
    }
    let expr = sizes[0].expr()?;
    enum_from_width_expr(&expr, local_enums, global_enums)
}

fn enum_from_width_expr(
    expr: &ast::Expr,
    local_enums: &HashMap<String, Arc<EnumStateTable>>,
    global_enums: &HashMap<(String, String), Arc<EnumStateTable>>,
) -> Option<Arc<EnumStateTable>> {
    match expr {
        ast::Expr::Group(group) => enum_from_width_expr(&group.expr()?, local_enums, global_enums),
        ast::Expr::FunctionCall(call) => {
            let fn_name = call.function_id()?;
            if fn_name.text() != "$width" {
                return None;
            }
            let arg = call.args().next()?;
            if let ast::Expr::Signal(sig) = arg {
                let names: Vec<String> = sig.names().map(|n| n.text()).collect();
                return resolve_enum_name_path(&names, local_enums, global_enums);
            }
            None
        }
        ast::Expr::Signal(sig) => {
            let names: Vec<String> = sig.names().map(|n| n.text()).collect();
            if names.last().map(String::as_str) == Some("WIDTH") {
                return resolve_enum_name_path(
                    &names[..names.len() - 1],
                    local_enums,
                    global_enums,
                );
            }
            None
        }
        _ => None,
    }
}

/// Checks if an expression is an enum variant reference (`E.IDLE` or `G.E.IDLE`).
fn enum_from_variant_expr(
    expr: &ast::Expr,
    local_enums: &HashMap<String, Arc<EnumStateTable>>,
    global_enums: &HashMap<(String, String), Arc<EnumStateTable>>,
) -> Option<Arc<EnumStateTable>> {
    match expr {
        ast::Expr::Group(group) => {
            enum_from_variant_expr(&group.expr()?, local_enums, global_enums)
        }
        ast::Expr::Signal(sig) => {
            let names: Vec<String> = sig.names().map(|n| n.text()).collect();
            match names.as_slice() {
                [enum_name, variant] => local_enums
                    .get(enum_name)
                    .filter(|table| table.states.iter().any(|(_, v)| v == variant))
                    .cloned(),
                [global_name, enum_name, variant] => global_enums
                    .get(&(global_name.clone(), enum_name.clone()))
                    .filter(|table| table.states.iter().any(|(_, v)| v == variant))
                    .cloned(),
                _ => None,
            }
        }
        _ => None,
    }
}

fn base_signal_from_expr(expr: &ast::Expr) -> Option<String> {
    match expr {
        ast::Expr::Group(group) => base_signal_from_expr(&group.expr()?),
        ast::Expr::Signal(sig) => base_signal_from_signal(sig),
        _ => None,
    }
}

fn base_signal_from_signal(sig: &ast::Signal) -> Option<String> {
    let names: Vec<String> = sig.names().map(|n| n.text()).collect();
    match names.as_slice() {
        [base] => Some(base.clone()),
        [base, field] if field == "q" || field == "d" => Some(base.clone()),
        _ => None,
    }
}

fn index_lucid_document(
    doc: &SourceDocRef<'_>,
    global_enums: &HashMap<(String, String), Arc<EnumStateTable>>,
    index: &mut ProjectWaveformIndex,
    signal_table_candidates: &mut HashMap<String, Vec<Arc<EnumStateTable>>>,
    inst_candidates: &mut HashMap<String, HashSet<String>>,
) {
    let parsed = lucid_syntax::parse(doc.text);
    for item in parsed.tree().items() {
        let ast::Item::Module(module) = item else {
            continue;
        };
        let Some(mod_name_node) = module.name() else {
            continue;
        };
        let module_name = mod_name_node.text();
        if module_name.is_empty() {
            continue;
        }
        index.known_modules.insert(module_name.clone());

        let module_offset = usize::from(mod_name_node.syntax().text_range().start());
        let mut declarations: HashMap<String, DeclSite> = HashMap::new();
        let mut local_enums: HashMap<String, Arc<EnumStateTable>> = HashMap::new();
        let mut module_fsm_signals: HashMap<String, Arc<EnumStateTable>> = HashMap::new();

        // First collect local enums in the module body.
        if let Some(body) = module.body() {
            for enum_dec in body.syntax().descendants().filter_map(ast::EnumDec::cast) {
                if let Some(name_node) = enum_dec.name() {
                    let offset = usize::from(name_node.syntax().text_range().start());
                    declarations.insert(name_node.text(), decl_site(doc.text, offset));
                }
                if let Some((enum_name, table)) = extract_lucid_enum(&enum_dec) {
                    local_enums.insert(enum_name, Arc::new(table));
                }
            }
        }

        // Index ports.
        if let Some(port_list) = module.port_list() {
            for port in port_list.ports() {
                let Some(name_node) = port.name() else {
                    continue;
                };
                let port_name = name_node.text();
                let offset = usize::from(name_node.syntax().text_range().start());
                declarations.insert(port_name.clone(), decl_site(doc.text, offset));
                if let Some(width) = port.width()
                    && let Some(table) = enum_from_signal_width(&width, &local_enums, global_enums)
                {
                    module_fsm_signals.insert(port_name, table);
                }
            }
        }

        // Index module body declarations and instances.
        if let Some(body) = module.body() {
            for dff in body.syntax().descendants().filter_map(ast::DffDec::cast) {
                let Some(name_node) = dff.name() else {
                    continue;
                };
                let dff_name = name_node.text();
                let offset = usize::from(name_node.syntax().text_range().start());
                declarations.insert(dff_name.clone(), decl_site(doc.text, offset));

                let mut matched = dff
                    .width()
                    .and_then(|w| enum_from_signal_width(&w, &local_enums, global_enums));
                if matched.is_none()
                    && let Some(cons) = dff.inst_cons()
                {
                    for con in cons.connections() {
                        if let ast::Connection::Param(param) = con
                            && param.name().is_some_and(|n| n.text() == "INIT")
                            && let Some(val) = param.value()
                        {
                            matched = enum_from_variant_expr(&val, &local_enums, global_enums);
                            if matched.is_some() {
                                break;
                            }
                        }
                    }
                }
                if let Some(table) = matched {
                    module_fsm_signals.insert(dff_name, table);
                }
            }

            for sig in body.syntax().descendants().filter_map(ast::SigDec::cast) {
                let Some(name_node) = sig.name() else {
                    continue;
                };
                let sig_name = name_node.text();
                let offset = usize::from(name_node.syntax().text_range().start());
                declarations.insert(sig_name.clone(), decl_site(doc.text, offset));

                let matched = sig
                    .width()
                    .and_then(|w| enum_from_signal_width(&w, &local_enums, global_enums))
                    .or_else(|| {
                        sig.init().and_then(|init| {
                            enum_from_variant_expr(&init, &local_enums, global_enums)
                        })
                    });
                if let Some(table) = matched {
                    module_fsm_signals.insert(sig_name, table);
                }
            }

            for constant in body.syntax().descendants().filter_map(ast::ConstDec::cast) {
                if let Some(name_node) = constant.name() {
                    let offset = usize::from(name_node.syntax().text_range().start());
                    declarations.insert(name_node.text(), decl_site(doc.text, offset));
                }
            }

            for inst in body
                .syntax()
                .descendants()
                .filter_map(ast::ModuleInst::cast)
            {
                if let (Some(mod_type), Some(inst_name_node)) = (inst.module_name(), inst.name()) {
                    let mod_type_name = mod_type.text();
                    let inst_name = inst_name_node.text();
                    let offset = usize::from(inst_name_node.syntax().text_range().start());
                    declarations.insert(inst_name.clone(), decl_site(doc.text, offset));
                    index.module_instances.insert(
                        (module_name.clone(), inst_name.clone()),
                        mod_type_name.clone(),
                    );
                    inst_candidates
                        .entry(inst_name)
                        .or_default()
                        .insert(mod_type_name);
                }
            }

            // Infer enum associations from `always` blocks (`case (state.q)`, `state.d = States.TX`,
            // `state.q == States.IDLE`) when the signal wasn't already explicitly typed via `$width`.
            if !local_enums.is_empty() || !global_enums.is_empty() {
                for case_stat in body.syntax().descendants().filter_map(ast::CaseStat::cast) {
                    if let Some(target_expr) = case_stat.expr()
                        && let Some(sig_name) = base_signal_from_expr(&target_expr)
                        && declarations.contains_key(&sig_name)
                        && !module_fsm_signals.contains_key(&sig_name)
                    {
                        for elem in case_stat.elements() {
                            if let Some(elem_expr) = elem.expr()
                                && let Some(table) =
                                    enum_from_variant_expr(&elem_expr, &local_enums, global_enums)
                            {
                                module_fsm_signals.insert(sig_name, table);
                                break;
                            }
                        }
                    }
                }

                for assign in body
                    .syntax()
                    .descendants()
                    .filter_map(ast::AssignStat::cast)
                {
                    if let (Some(target), Some(value)) = (assign.target(), assign.value())
                        && let Some(sig_name) = base_signal_from_signal(&target)
                        && declarations.contains_key(&sig_name)
                        && !module_fsm_signals.contains_key(&sig_name)
                        && let Some(table) =
                            enum_from_variant_expr(&value, &local_enums, global_enums)
                    {
                        module_fsm_signals.insert(sig_name, table);
                    }
                }

                for bin in body.syntax().descendants().filter_map(ast::BinExpr::cast) {
                    let mut exprs = bin.exprs();
                    if let (Some(lhs), Some(rhs)) = (exprs.next(), exprs.next()) {
                        if let Some(sig_name) = base_signal_from_expr(&lhs)
                            && declarations.contains_key(&sig_name)
                            && !module_fsm_signals.contains_key(&sig_name)
                            && let Some(table) =
                                enum_from_variant_expr(&rhs, &local_enums, global_enums)
                        {
                            module_fsm_signals.insert(sig_name, table);
                        } else if let Some(sig_name) = base_signal_from_expr(&rhs)
                            && declarations.contains_key(&sig_name)
                            && !module_fsm_signals.contains_key(&sig_name)
                            && let Some(table) =
                                enum_from_variant_expr(&lhs, &local_enums, global_enums)
                        {
                            module_fsm_signals.insert(sig_name, table);
                        }
                    }
                }
            }
        }

        for (sig_name, table) in module_fsm_signals {
            index
                .fsm_by_module_signal
                .insert((module_name.clone(), sig_name.clone()), table.clone());
            signal_table_candidates
                .entry(sig_name)
                .or_default()
                .push(table);
        }

        index.modules.insert(
            module_name,
            ModuleSourceInfo {
                file_id: doc.id,
                path: doc.path.to_path_buf(),
                module_site: decl_site(doc.text, module_offset),
                declarations,
            },
        );
    }
}

// --- SystemVerilog extraction helpers ---

static SV_TYPEDEF_ENUM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)\btypedef\s+enum\b[^{;]*\{([^}]*)\}\s*([A-Za-z_][A-Za-z0-9_]*)\s*;").unwrap()
});
static SV_ANON_ENUM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)(?:^|[^A-Za-z0-9_])enum\b[^{;]*\{([^}]*)\}\s*([A-Za-z_][A-Za-z0-9_,\s]*?)\s*;")
        .unwrap()
});
static SV_MODULE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)\bmodule\s+([A-Za-z_][A-Za-z0-9_]*)\b(.*?)\bendmodule\b").unwrap()
});
static SV_DECL_LINE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\b(?:input|output|inout|logic|reg|wire|bit|int|integer)\b(?:\s+(?:wire|reg|logic|signed|unsigned))*\s*(?:\[[^\]]+\]\s*)*([A-Za-z_][A-Za-z0-9_]*)",
    )
    .unwrap()
});
static SV_INST_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)^\s*([A-Za-z_][A-Za-z0-9_]*)\s+(?:#\s*\([^;]*?\)\s*)?([A-Za-z_][A-Za-z0-9_]*)\s*\(",
    )
    .unwrap()
});

/// Replaces `// ...` and `/* ... */` comments with spaces/newlines of identical byte length so
/// regex matches ignore commented code while preserving exact byte offsets.
fn mask_sv_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            out[i] = b' ';
            out[i + 1] = b' ';
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                out[i] = b' ';
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            out[i] = b' ';
            out[i + 1] = b' ';
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] != b'\n' {
                    out[i] = b' ';
                }
                i += 1;
            }
            if i + 1 < bytes.len() {
                out[i] = b' ';
                out[i + 1] = b' ';
                i += 2;
            }
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}

fn parse_sv_enum_literal(raw: &str) -> Option<u64> {
    let clean: String = raw.trim().chars().filter(|&ch| ch != '_').collect();
    if let Some((_, rest)) = clean.split_once('\'') {
        let mut chars = rest.chars();
        let base_ch = chars.next()?;
        let digits = chars.as_str();
        return match base_ch.to_ascii_lowercase() {
            'd' => digits.parse::<u64>().ok(),
            'h' => u64::from_str_radix(digits, 16).ok(),
            'b' => u64::from_str_radix(digits, 2).ok(),
            'o' => u64::from_str_radix(digits, 8).ok(),
            _ => None,
        };
    }
    if let Some(hex) = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        return u64::from_str_radix(hex, 16).ok();
    }
    clean.parse::<u64>().ok()
}

fn parse_sv_enum_body(enum_name: &str, body: &str) -> Option<EnumStateTable> {
    let mut states = Vec::new();
    let mut next_val: u64 = 0;
    for item in body.split(',') {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (name_part, val) = if let Some((lhs, rhs)) = trimmed.split_once('=') {
            let parsed = parse_sv_enum_literal(rhs).unwrap_or(next_val);
            (lhs.trim(), parsed)
        } else {
            (trimmed, next_val)
        };
        let ident = name_part
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .next()
            .unwrap_or("");
        if !ident.is_empty() {
            states.push((val, ident.to_owned()));
            next_val = val.saturating_add(1);
        }
    }
    if states.is_empty() {
        None
    } else {
        Some(EnumStateTable::new(enum_name, states))
    }
}

fn collect_sv_typedef_enums(text: &str, out: &mut HashMap<String, Arc<EnumStateTable>>) {
    let masked = mask_sv_comments(text);
    for caps in SV_TYPEDEF_ENUM_RE.captures_iter(&masked) {
        let body = &caps[1];
        let type_name = &caps[2];
        if let Some(table) = parse_sv_enum_body(type_name, body) {
            out.insert(type_name.to_owned(), Arc::new(table));
        }
    }
}

fn is_sv_keyword_not_module(word: &str) -> bool {
    matches!(
        word,
        "module"
            | "endmodule"
            | "input"
            | "output"
            | "inout"
            | "logic"
            | "reg"
            | "wire"
            | "bit"
            | "int"
            | "integer"
            | "parameter"
            | "localparam"
            | "typedef"
            | "enum"
            | "struct"
            | "always"
            | "always_ff"
            | "always_comb"
            | "always_latch"
            | "initial"
            | "assign"
            | "if"
            | "else"
            | "case"
            | "casex"
            | "casez"
            | "for"
            | "while"
            | "begin"
            | "end"
            | "function"
            | "task"
            | "generate"
            | "genvar"
    )
}

fn index_sv_document(
    doc: &SourceDocRef<'_>,
    global_typedefs: &HashMap<String, Arc<EnumStateTable>>,
    index: &mut ProjectWaveformIndex,
    signal_table_candidates: &mut HashMap<String, Vec<Arc<EnumStateTable>>>,
    inst_candidates: &mut HashMap<String, HashSet<String>>,
) {
    let masked = mask_sv_comments(doc.text);
    for caps in SV_MODULE_RE.captures_iter(&masked) {
        let Some(name_match) = caps.get(1) else {
            continue;
        };
        let Some(body_match) = caps.get(2) else {
            continue;
        };
        let module_name = name_match.as_str().to_owned();
        let body_start = body_match.start();
        let body_text = body_match.as_str();

        index.known_modules.insert(module_name.clone());
        let mut declarations: HashMap<String, DeclSite> = HashMap::new();
        let mut local_typedefs = global_typedefs.clone();

        // Local typedef enums inside the module.
        for td in SV_TYPEDEF_ENUM_RE.captures_iter(body_text) {
            let td_body = &td[1];
            let td_name = &td[2];
            if let Some(table) = parse_sv_enum_body(td_name, td_body) {
                local_typedefs.insert(td_name.to_owned(), Arc::new(table));
            }
        }

        // Anonymous `enum { ... } state, next_state;`
        for anon in SV_ANON_ENUM_RE.captures_iter(body_text) {
            let whole = anon.get(0).unwrap();
            let prefix = &body_text[..whole.start()];
            if prefix.trim_end().ends_with("typedef") {
                continue;
            }
            let enum_body = &anon[1];
            let vars_match = anon.get(2).unwrap();
            if let Some(table) = parse_sv_enum_body("enum", enum_body) {
                let table = Arc::new(table);
                for var_part in vars_match.as_str().split(',') {
                    let var_name = var_part.trim();
                    if !var_name.is_empty()
                        && var_name
                            .chars()
                            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                    {
                        let rel = vars_match.as_str().find(var_name).unwrap_or(0);
                        let abs_offset = body_start + vars_match.start() + rel;
                        declarations
                            .entry(var_name.to_owned())
                            .or_insert_with(|| decl_site(doc.text, abs_offset));
                        index
                            .fsm_by_module_signal
                            .insert((module_name.clone(), var_name.to_owned()), table.clone());
                        signal_table_candidates
                            .entry(var_name.to_owned())
                            .or_default()
                            .push(table.clone());
                    }
                }
            }
        }

        // Variables typed with any known `typedef enum` name.
        for (type_name, table) in &local_typedefs {
            if let Ok(re) = Regex::new(&format!(
                r"\b{}\s+([A-Za-z_][A-Za-z0-9_,\s]*?)\s*[;,)=]",
                regex::escape(type_name)
            )) {
                for m in re.captures_iter(body_text) {
                    let vars_match = m.get(1).unwrap();
                    for var_part in vars_match.as_str().split(',') {
                        let var_name = var_part.trim();
                        if !var_name.is_empty()
                            && !is_sv_keyword_not_module(var_name)
                            && var_name
                                .chars()
                                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                        {
                            let rel = vars_match.as_str().find(var_name).unwrap_or(0);
                            let abs_offset = body_start + vars_match.start() + rel;
                            declarations
                                .entry(var_name.to_owned())
                                .or_insert_with(|| decl_site(doc.text, abs_offset));
                            index
                                .fsm_by_module_signal
                                .insert((module_name.clone(), var_name.to_owned()), table.clone());
                            signal_table_candidates
                                .entry(var_name.to_owned())
                                .or_default()
                                .push(table.clone());
                        }
                    }
                }
            }
        }

        // Standard port & variable declarations for Jump to Source.
        for decl in SV_DECL_LINE_RE.captures_iter(body_text) {
            if let Some(ident) = decl.get(1) {
                let name = ident.as_str();
                if !is_sv_keyword_not_module(name) {
                    let abs_offset = body_start + ident.start();
                    declarations
                        .entry(name.to_owned())
                        .or_insert_with(|| decl_site(doc.text, abs_offset));
                }
            }
        }

        // Simple module instantiations (`child_mod u_child (...)`).
        for inst in SV_INST_RE.captures_iter(body_text) {
            let mod_type = &inst[1];
            let inst_name = &inst[2];
            if is_sv_keyword_not_module(mod_type) || is_sv_keyword_not_module(inst_name) {
                continue;
            }
            if local_typedefs.contains_key(mod_type) {
                continue;
            }
            index.module_instances.insert(
                (module_name.clone(), inst_name.to_owned()),
                mod_type.to_owned(),
            );
            inst_candidates
                .entry(inst_name.to_owned())
                .or_default()
                .insert(mod_type.to_owned());
        }

        index.modules.insert(
            module_name,
            ModuleSourceInfo {
                file_id: doc.id,
                path: doc.path.to_path_buf(),
                module_site: decl_site(doc.text, name_match.start()),
                declarations,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use alchitry_diagnostics::FileId;
    use alchitry_project::Language;
    use alchitry_waveform::{SignalRole, ValueRadix, WaveSignal};

    use super::*;

    fn dummy_signal(name: &str, full_path: &str) -> WaveSignal {
        WaveSignal {
            id: format!("internal/{name}"),
            name: name.to_owned(),
            full_path: full_path.to_owned(),
            bits: 2,
            signed: false,
            role: SignalRole::Internal,
            is_clock: false,
            is_static: false,
            default_radix: ValueRadix::UnsignedDec,
            transitions: Default::default(),
            children: Vec::new(),
        }
    }

    #[test]
    fn extracts_lucid_local_and_global_enum_fsm_states_and_resolves_submodules() {
        let globals_src = r#"global Protocol {
    enum Mode { IDLE, READ, WRITE }
}
"#;
        let tx_src = r#"module uart_tx (
    input clk,
    input rst,
    input mode[$width(Protocol.Mode)]
) {
    enum States { IDLE, START_BIT, DATA, STOP_BIT }

    .clk(clk) {
        .rst(rst) {
            dff state[$width(States)](#INIT(States.IDLE))
            dff inferred[2]
        }
    }

    always {
        case (inferred.q) {
            States.IDLE: inferred.d = States.DATA
            default: inferred.d = States.IDLE
        }
    }
}
"#;
        let top_src = r#"module top (
    input clk,
    input rst
) {
    uart_tx tx_inst(.clk(clk), .rst(rst))
}
"#;

        let index = ProjectWaveformIndex::from_sources(&[
            SourceDocRef {
                id: FileId(1),
                path: Path::new("/proj/source/protocol.luc"),
                language: Language::Lucid,
                text: globals_src,
            },
            SourceDocRef {
                id: FileId(2),
                path: Path::new("/proj/source/uart_tx.luc"),
                language: Language::Lucid,
                text: tx_src,
            },
            SourceDocRef {
                id: FileId(3),
                path: Path::new("/proj/source/top.luc"),
                language: Language::Lucid,
                text: top_src,
            },
        ]);

        // Direct DFF state.q & state.d in uart_tx.
        let state_q = dummy_signal("state.q", "uart_tx.state.q");
        let table = index
            .resolve_fsm_table(&state_q, Some("uart_tx"))
            .expect("expected FSM table for state.q");
        assert_eq!(table.decode(0), Some("IDLE"));
        assert_eq!(table.decode(1), Some("START_BIT"));
        assert_eq!(table.decode(2), Some("DATA"));
        assert_eq!(table.decode(3), Some("STOP_BIT"));

        // Raw SV-mangled D_state_q without NameMap.
        let raw_q = dummy_signal("D_state_q", "uart_tx.D_state_q");
        assert_eq!(
            index
                .resolve_fsm_table(&raw_q, Some("uart_tx"))
                .unwrap()
                .decode(2),
            Some("DATA")
        );

        // Inferred from `case (inferred.q)` even with numeric `[2]` width.
        let inferred = dummy_signal("inferred.q", "uart_tx.inferred.q");
        assert_eq!(
            index
                .resolve_fsm_table(&inferred, Some("uart_tx"))
                .unwrap()
                .decode(1),
            Some("START_BIT")
        );

        // Global enum port `mode`.
        let mode = dummy_signal("mode", "uart_tx.mode");
        assert_eq!(
            index
                .resolve_fsm_table(&mode, Some("uart_tx"))
                .unwrap()
                .decode(2),
            Some("WRITE")
        );

        // Submodule instance resolution `top.tx_inst.state.q`.
        let sub_state = dummy_signal("state.q", "top.tx_inst.state.q");
        assert_eq!(
            index
                .resolve_fsm_table(&sub_state, Some("top"))
                .unwrap()
                .decode(3),
            Some("STOP_BIT")
        );
    }

    #[test]
    fn extracts_systemverilog_typedef_and_anonymous_enums() {
        let sv_src = r#"module controller (
    input logic clk
);
    typedef enum logic [1:0] {
        S_IDLE = 2'd0,
        S_RUN  = 2'd2,
        S_DONE = 2'd3
    } ctrl_state_t;

    ctrl_state_t cur_state, next_state;
    enum logic [1:0] { A, B, C } sub_fsm;
endmodule
"#;
        let index = ProjectWaveformIndex::from_sources(&[SourceDocRef {
            id: FileId(1),
            path: Path::new("/proj/source/controller.sv"),
            language: Language::SystemVerilog,
            text: sv_src,
        }]);

        let cur = dummy_signal("cur_state", "controller.cur_state");
        let table = index
            .resolve_fsm_table(&cur, Some("controller"))
            .expect("expected SV typedef enum table");
        assert_eq!(table.decode(0), Some("S_IDLE"));
        assert_eq!(table.decode(2), Some("S_RUN"));
        assert_eq!(table.decode(3), Some("S_DONE"));

        let sub = dummy_signal("sub_fsm", "controller.sub_fsm");
        let sub_table = index
            .resolve_fsm_table(&sub, Some("controller"))
            .expect("expected SV anonymous enum table");
        assert_eq!(sub_table.decode(1), Some("B"));
    }

    #[test]
    fn resolves_signal_source_locations_for_lucid_ports_dffs_arrays_and_submodules() {
        let tx_src = "module uart_tx (\n    input clk,\n    output tx\n) {\n    dff state[2](#INIT(0), .clk(clk))\n    sig payload[8][2]\n}\n";
        let top_src = "module top (\n    input clk\n) {\n    uart_tx u_tx(.clk(clk))\n}\n";

        let index = ProjectWaveformIndex::from_sources(&[
            SourceDocRef {
                id: FileId(10),
                path: Path::new("/proj/source/uart_tx.luc"),
                language: Language::Lucid,
                text: tx_src,
            },
            SourceDocRef {
                id: FileId(11),
                path: Path::new("/proj/source/top.luc"),
                language: Language::Lucid,
                text: top_src,
            },
        ]);
        let empty_docs = DocumentStore::default();

        // Port declaration in uart_tx (line 3: `output tx`)
        let tx_port = dummy_signal("tx", "uart_tx.tx");
        let loc = index
            .resolve_signal_source(&tx_port, Some("uart_tx"), None, &empty_docs)
            .expect("expected source for tx port");
        assert_eq!(loc.file_id, Some(FileId(10)));
        assert_eq!(loc.line_1_based, 3);
        assert_eq!(&tx_src[loc.offset..loc.offset + 2], "tx");

        // DFF declaration via submodule path `top.u_tx.state.q` (line 5: `dff state...`)
        let sub_dff = dummy_signal("state.q", "top.u_tx.state.q");
        let dff_loc = index
            .resolve_signal_source(&sub_dff, Some("top"), None, &empty_docs)
            .expect("expected source for submodule dff");
        assert_eq!(dff_loc.file_id, Some(FileId(10)));
        assert_eq!(dff_loc.line_1_based, 5);
        assert_eq!(&tx_src[dff_loc.offset..dff_loc.offset + 5], "state");

        // Array child signal `payload[0]` -> resolves to `sig payload` (line 6)
        let arr_elem = dummy_signal("payload[0]", "uart_tx.payload[0]");
        let arr_loc = index
            .resolve_signal_source(&arr_elem, Some("uart_tx"), None, &empty_docs)
            .expect("expected source for array element");
        assert_eq!(arr_loc.file_id, Some(FileId(10)));
        assert_eq!(arr_loc.line_1_based, 6);
        assert_eq!(&tx_src[arr_loc.offset..arr_loc.offset + 7], "payload");
    }
}
