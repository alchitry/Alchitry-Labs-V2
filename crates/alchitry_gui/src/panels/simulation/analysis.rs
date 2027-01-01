use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use alchitry_diagnostics::FileId;
use alchitry_project::{Language, SvSource, extract_sv_waveform_index};
use alchitry_sim::NameMap;
use alchitry_waveform::{EnumStateTable, WaveSignal};
use lucid_syntax::ast;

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

/// Extracted FSM/enum state tables, signedness metadata, and signal declaration locations across
/// project HDL sources.
#[derive(Clone, Debug, Default)]
pub(crate) struct ProjectWaveformIndex {
    /// `(module_name, base_or_gen_signal_name)` -> decoded state table.
    fsm_by_module_signal: HashMap<(String, String), Arc<EnumStateTable>>,
    /// Unambiguous fallback `base_signal_name` -> state table (only when every module with that
    /// signal name uses the same enum table).
    fsm_by_signal_unique: HashMap<String, Arc<EnumStateTable>>,
    /// `(module_name, base_or_gen_signal_name)` pairs known to be signed in HDL sources.
    signed_by_module_signal: HashSet<(String, String)>,
    /// Unambiguous fallback `base_signal_name`s where every indexed declaration is signed.
    signed_by_signal_unique: HashSet<String>,
    /// `(parent_module, inst_name_or_gen_qualified_inst)` -> child module type name.
    module_instances: HashMap<(String, String), String>,
    /// Unambiguous `inst_name` (or `gen_prefix.inst_name`) -> child module type name.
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

/// Owned copy of a single HDL document for off-thread waveform index building.
#[derive(Clone, Debug)]
pub(crate) struct OwnedWaveformDoc {
    pub(crate) id: FileId,
    pub(crate) path: PathBuf,
    pub(crate) language: Language,
    pub(crate) text: String,
}

/// Sendable snapshot of project HDL documents and SV preprocessor config for background indexing.
#[derive(Clone, Debug, Default)]
pub(crate) struct OwnedWaveformSnapshot {
    pub(crate) docs: Vec<OwnedWaveformDoc>,
    pub(crate) sv_defines: Vec<(String, String)>,
    pub(crate) sv_include_dirs: Vec<PathBuf>,
}

impl OwnedWaveformSnapshot {
    pub(crate) fn from_document_store(
        documents: &DocumentStore,
        sv_defines: Vec<(String, String)>,
        sv_include_dirs: Vec<PathBuf>,
    ) -> Self {
        let docs = documents
            .iter()
            .filter(|doc| {
                matches!(
                    doc.language,
                    Language::Lucid | Language::SystemVerilog | Language::SystemVerilogHeader
                )
            })
            .map(|doc| OwnedWaveformDoc {
                id: doc.id,
                path: doc.path.clone(),
                language: doc.language,
                text: doc.text.clone(),
            })
            .collect();
        Self {
            docs,
            sv_defines,
            sv_include_dirs,
        }
    }
}

impl ProjectWaveformIndex {
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn from_document_store(documents: &DocumentStore) -> Self {
        Self::from_document_store_with_config(documents, &[], &[])
    }

    #[cfg(test)]
    pub(crate) fn from_document_store_with_config(
        documents: &DocumentStore,
        sv_defines: &[(String, String)],
        sv_include_dirs: &[PathBuf],
    ) -> Self {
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
        Self::from_sources_with_config(&docs, sv_defines, sv_include_dirs)
    }

    pub(crate) fn from_snapshot(snapshot: &OwnedWaveformSnapshot) -> Self {
        let docs: Vec<SourceDocRef<'_>> = snapshot
            .docs
            .iter()
            .map(|doc| SourceDocRef {
                id: doc.id,
                path: &doc.path,
                language: doc.language,
                text: &doc.text,
            })
            .collect();
        Self::from_sources_with_config(&docs, &snapshot.sv_defines, &snapshot.sv_include_dirs)
    }

    #[cfg(test)]
    pub(crate) fn from_sources(docs: &[SourceDocRef<'_>]) -> Self {
        Self::from_sources_with_config(docs, &[], &[])
    }

    pub(crate) fn from_sources_with_config(
        docs: &[SourceDocRef<'_>],
        sv_defines: &[(String, String)],
        extra_sv_include_dirs: &[PathBuf],
    ) -> Self {
        let mut index = Self::default();

        // Pass 1: collect global Lucid enums and gather SystemVerilog sources/headers.
        let mut global_lucid_enums: HashMap<(String, String), Arc<EnumStateTable>> = HashMap::new();
        let mut sv_sources: Vec<SvSource> = Vec::new();
        let mut sv_headers: Vec<SvSource> = Vec::new();
        let mut sv_include_dirs: Vec<PathBuf> = Vec::new();
        let mut seen_include_dirs: HashSet<PathBuf> = HashSet::new();
        for dir in extra_sv_include_dirs {
            if !dir.as_os_str().is_empty() && seen_include_dirs.insert(dir.clone()) {
                sv_include_dirs.push(dir.clone());
            }
        }
        let mut docs_by_id: HashMap<FileId, &SourceDocRef<'_>> = HashMap::new();

        for doc in docs {
            docs_by_id.insert(doc.id, doc);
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
                Language::SystemVerilog => {
                    if let Some(parent) = doc.path.parent()
                        && !parent.as_os_str().is_empty()
                        && seen_include_dirs.insert(parent.to_path_buf())
                    {
                        sv_include_dirs.push(parent.to_path_buf());
                    }
                    sv_sources.push(SvSource {
                        file: doc.id,
                        path: doc.path.to_path_buf(),
                        text: doc.text.to_owned(),
                    });
                }
                Language::SystemVerilogHeader => {
                    if let Some(parent) = doc.path.parent()
                        && !parent.as_os_str().is_empty()
                        && seen_include_dirs.insert(parent.to_path_buf())
                    {
                        sv_include_dirs.push(parent.to_path_buf());
                    }
                    sv_headers.push(SvSource {
                        file: doc.id,
                        path: doc.path.to_path_buf(),
                        text: doc.text.to_owned(),
                    });
                }
                _ => {}
            }
        }

        // Pass 2: index Lucid modules via Lucid AST and SV modules via astli + SvElaborationSession.
        let mut signal_table_candidates: HashMap<String, Vec<Arc<EnumStateTable>>> = HashMap::new();
        let mut signal_signed_candidates: HashMap<String, (usize, usize)> = HashMap::new();
        let mut inst_candidates: HashMap<String, HashSet<String>> = HashMap::new();

        for doc in docs {
            if doc.language == Language::Lucid {
                index_lucid_document(
                    doc,
                    &global_lucid_enums,
                    &mut index,
                    &mut signal_table_candidates,
                    &mut signal_signed_candidates,
                    &mut inst_candidates,
                );
            }
        }

        if !sv_sources.is_empty() || !sv_headers.is_empty() {
            let sv_modules =
                extract_sv_waveform_index(&sv_sources, &sv_headers, sv_defines, &sv_include_dirs);
            index_sv_modules(
                sv_modules,
                &docs_by_id,
                &mut index,
                &mut signal_table_candidates,
                &mut signal_signed_candidates,
                &mut inst_candidates,
            );
        }

        for (sig_name, tables) in signal_table_candidates {
            if let Some(first) = tables.first()
                && tables.iter().all(|t| t == first)
            {
                index.fsm_by_signal_unique.insert(sig_name, first.clone());
            }
        }

        for (sig_name, (signed_count, total_count)) in signal_signed_candidates {
            if signed_count > 0 && signed_count == total_count {
                index.signed_by_signal_unique.insert(sig_name);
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

    /// Returns whether HDL source analysis marks this waveform signal as signed.
    pub(crate) fn is_signal_signed(
        &self,
        signal: &WaveSignal,
        target_module: Option<&str>,
    ) -> bool {
        if signal.signed {
            return true;
        }
        let (scopes, candidates) = extract_scope_and_signal_candidates(signal);
        let (module_candidates, gen_prefix) =
            self.resolve_candidate_modules_with_gen(&scopes, target_module);
        let lookup_candidates = with_gen_prefix_candidates(&candidates, gen_prefix.as_deref());

        for module in &module_candidates {
            if let Some(prefix) = gen_prefix.as_deref() {
                let scoped: Vec<String> =
                    candidates.iter().map(|c| format!("{prefix}.{c}")).collect();
                for sig_name in &scoped {
                    if self
                        .signed_by_module_signal
                        .contains(&(module.clone(), sig_name.clone()))
                    {
                        return true;
                    }
                }
                if let Some(info) = self.modules.get(module)
                    && scoped
                        .iter()
                        .any(|sig_name| info.declarations.contains_key(sig_name))
                {
                    // Shadowed generate-local declaration found in innermost module; do not fall through.
                    return false;
                }
            }
            for sig_name in &candidates {
                if self
                    .signed_by_module_signal
                    .contains(&(module.clone(), sig_name.clone()))
                {
                    return true;
                }
            }
            if let Some(info) = self.modules.get(module)
                && candidates
                    .iter()
                    .any(|sig_name| info.declarations.contains_key(sig_name))
            {
                // Declaration found in innermost resolved module; do not fall through to parent modules.
                return false;
            }
        }

        lookup_candidates
            .iter()
            .any(|sig_name| self.signed_by_signal_unique.contains(sig_name))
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
        let (module_candidates, gen_prefix) =
            self.resolve_candidate_modules_with_gen(&scopes, target_module);
        let lookup_candidates = with_gen_prefix_candidates(&candidates, gen_prefix.as_deref());

        for module in &module_candidates {
            if let Some(prefix) = gen_prefix.as_deref() {
                let scoped: Vec<String> =
                    candidates.iter().map(|c| format!("{prefix}.{c}")).collect();
                for sig_name in &scoped {
                    if let Some(table) = self
                        .fsm_by_module_signal
                        .get(&(module.clone(), sig_name.clone()))
                        && fits_width(table)
                    {
                        return Some(table.clone());
                    }
                }
                if let Some(info) = self.modules.get(module)
                    && scoped
                        .iter()
                        .any(|sig_name| info.declarations.contains_key(sig_name))
                {
                    // Shadowed generate-local declaration found in innermost module; do not fall through.
                    return None;
                }
            }
            for sig_name in &candidates {
                if let Some(table) = self
                    .fsm_by_module_signal
                    .get(&(module.clone(), sig_name.clone()))
                    && fits_width(table)
                {
                    return Some(table.clone());
                }
            }
            if let Some(info) = self.modules.get(module)
                && candidates
                    .iter()
                    .any(|sig_name| info.declarations.contains_key(sig_name))
            {
                // Declaration found in innermost resolved module; do not fall through to parent modules.
                return None;
            }
        }

        // Fallback to unambiguous unique match if scope hierarchy was wrapped/renamed.
        for sig_name in &lookup_candidates {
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
        let (module_candidates, gen_prefix) =
            self.resolve_candidate_modules_with_gen(&scopes, target_module);
        let lookup_candidates = with_gen_prefix_candidates(&candidates, gen_prefix.as_deref());

        // 1. Try NameMap exact byte offsets when available (both Lucid and native SV modules).
        if let Some(map) = name_map {
            for module_name in &module_candidates {
                if let Some(mod_entry) = map
                    .all_modules()
                    .find(|m| m.lucid_module == *module_name || m.sv_module == *module_name)
                {
                    let matched_sig = mod_entry.signals.iter().find(|s| {
                        s.lucid_name == signal.name
                            || s.sv_name == signal.name
                            || lookup_candidates.iter().any(|c| {
                                s.lucid_name == *c
                                    || s.sv_name == *c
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

        // 2. Try AST-indexed module + signal declarations (trying generate-qualified names first).
        for module_name in &module_candidates {
            let Some(info) = self.modules.get(module_name) else {
                continue;
            };
            for sig_name in &lookup_candidates {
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
            let (parent_modules, parent_gen) =
                self.resolve_candidate_modules_with_gen(parent_scopes, target_module);
            let struct_candidates =
                with_gen_prefix_candidates(&[struct_base.to_owned()], parent_gen.as_deref());
            for module_name in &parent_modules {
                if let Some(info) = self.modules.get(module_name) {
                    for cand in &struct_candidates {
                        if let Some(&site) = info.declarations.get(cand) {
                            return Some(SignalSourceLocation {
                                path: info.path.clone(),
                                file_id: Some(info.file_id),
                                offset: site.offset,
                                line_1_based: site.line_1_based,
                            });
                        }
                    }
                }
            }
        }

        // 4. Unique declaration across project when scope couldn't be resolved.
        for sig_name in &lookup_candidates {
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

    fn resolve_candidate_modules_with_gen(
        &self,
        scopes: &[&str],
        target_module: Option<&str>,
    ) -> (Vec<String>, Option<String>) {
        let mut results = Vec::new();
        let mut push_unique = |name: String| {
            if !results.contains(&name) {
                results.push(name);
            }
        };

        // Walk the scope chain from root -> leaf using module_instances & known_modules,
        // preserving unrecognized intermediate segments as potential SV `generate` block labels.
        let mut current_module: Option<String> = None;
        let mut gen_segments: Vec<&str> = Vec::new();
        for (idx, &raw_seg) in scopes.iter().enumerate() {
            let seg = strip_array_indices(raw_seg);
            if idx == 0 {
                if self.known_modules.contains(seg) {
                    current_module = Some(seg.to_owned());
                    gen_segments.clear();
                } else if let Some(target) = target_module
                    && self.known_modules.contains(target)
                {
                    current_module = Some(target.to_owned());
                    gen_segments.clear();
                } else if let Some(child) = self.global_instances.get(seg) {
                    current_module = Some(child.clone());
                    gen_segments.clear();
                }
            } else if let Some(parent) = &current_module {
                let gen_qualified =
                    (!gen_segments.is_empty()).then(|| format!("{}.{seg}", gen_segments.join(".")));
                if let Some(qualified) = gen_qualified.as_ref()
                    && let Some(child) = self
                        .module_instances
                        .get(&(parent.clone(), qualified.clone()))
                {
                    current_module = Some(child.clone());
                    gen_segments.clear();
                } else if let Some(child) =
                    self.module_instances.get(&(parent.clone(), seg.to_owned()))
                {
                    current_module = Some(child.clone());
                    gen_segments.clear();
                } else if self.known_modules.contains(seg) {
                    current_module = Some(seg.to_owned());
                    gen_segments.clear();
                } else if let Some(qualified) = gen_qualified.as_ref()
                    && let Some(child) = self.global_instances.get(qualified)
                {
                    current_module = Some(child.clone());
                    gen_segments.clear();
                } else if let Some(child) = self.global_instances.get(seg) {
                    current_module = Some(child.clone());
                    gen_segments.clear();
                } else if !seg.is_empty() {
                    gen_segments.push(seg);
                }
            } else if self.known_modules.contains(seg) {
                current_module = Some(seg.to_owned());
                gen_segments.clear();
            } else if let Some(child) = self.global_instances.get(seg) {
                current_module = Some(child.clone());
                gen_segments.clear();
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

        let trailing_gen = (!gen_segments.is_empty()).then(|| gen_segments.join("."));
        (results, trailing_gen)
    }
}

fn with_gen_prefix_candidates(candidates: &[String], gen_prefix: Option<&str>) -> Vec<String> {
    let Some(prefix) = gen_prefix else {
        return candidates.to_vec();
    };
    let mut out = Vec::with_capacity(candidates.len() * 2);
    for c in candidates {
        out.push(format!("{prefix}.{c}"));
    }
    for c in candidates {
        if !out.contains(c) {
            out.push(c.clone());
        }
    }
    out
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

fn record_signed_candidate(
    signal_signed_candidates: &mut HashMap<String, (usize, usize)>,
    sig_name: &str,
    signed: bool,
) {
    let entry = signal_signed_candidates
        .entry(sig_name.to_owned())
        .or_default();
    if signed {
        entry.0 += 1;
    }
    entry.1 += 1;
}

fn index_lucid_document(
    doc: &SourceDocRef<'_>,
    global_enums: &HashMap<(String, String), Arc<EnumStateTable>>,
    index: &mut ProjectWaveformIndex,
    signal_table_candidates: &mut HashMap<String, Vec<Arc<EnumStateTable>>>,
    signal_signed_candidates: &mut HashMap<String, (usize, usize)>,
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
                let is_signed = port.is_signed();
                if is_signed {
                    index
                        .signed_by_module_signal
                        .insert((module_name.clone(), port_name.clone()));
                }
                record_signed_candidate(signal_signed_candidates, &port_name, is_signed);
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
                let is_signed = dff.is_signed();
                if is_signed {
                    index
                        .signed_by_module_signal
                        .insert((module_name.clone(), dff_name.clone()));
                }
                record_signed_candidate(signal_signed_candidates, &dff_name, is_signed);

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
                let is_signed = sig.is_signed();
                if is_signed {
                    index
                        .signed_by_module_signal
                        .insert((module_name.clone(), sig_name.clone()));
                }
                record_signed_candidate(signal_signed_candidates, &sig_name, is_signed);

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

/// Integrates AST + CTFE-extracted SystemVerilog module metadata into [`ProjectWaveformIndex`].
fn index_sv_modules(
    sv_modules: Vec<alchitry_project::SvWaveformModuleInfo>,
    docs_by_id: &HashMap<FileId, &SourceDocRef<'_>>,
    index: &mut ProjectWaveformIndex,
    signal_table_candidates: &mut HashMap<String, Vec<Arc<EnumStateTable>>>,
    signal_signed_candidates: &mut HashMap<String, (usize, usize)>,
    inst_candidates: &mut HashMap<String, HashSet<String>>,
) {
    for sv_mod in sv_modules {
        let Some(doc) = docs_by_id.get(&sv_mod.file) else {
            continue;
        };
        let module_name = sv_mod.name;
        index.known_modules.insert(module_name.clone());

        let mut declarations: HashMap<String, DeclSite> = HashMap::new();
        let mut seen_decl_for_signed_vote: HashSet<String> = HashSet::new();
        let signed_from_meta: HashSet<String> = sv_mod.signed_signals.into_iter().collect();

        for decl in sv_mod.declarations {
            let is_signed = decl.signed || signed_from_meta.contains(&decl.name);
            declarations
                .entry(decl.name.clone())
                .or_insert_with(|| decl_site(doc.text, decl.offset));
            if is_signed {
                index
                    .signed_by_module_signal
                    .insert((module_name.clone(), decl.name.clone()));
            }
            if seen_decl_for_signed_vote.insert(decl.name.clone()) {
                record_signed_candidate(signal_signed_candidates, &decl.name, is_signed);
            }
        }
        for sig_name in signed_from_meta {
            index
                .signed_by_module_signal
                .insert((module_name.clone(), sig_name.clone()));
            if seen_decl_for_signed_vote.insert(sig_name.clone()) {
                record_signed_candidate(signal_signed_candidates, &sig_name, true);
            }
        }

        for (sig_name, ev) in sv_mod.fsm_signals {
            let table = Arc::new(EnumStateTable::new(ev.name, ev.states));
            index
                .fsm_by_module_signal
                .insert((module_name.clone(), sig_name.clone()), table.clone());
            signal_table_candidates
                .entry(sig_name)
                .or_default()
                .push(table);
        }

        let mut gen_bare_instances: HashMap<String, HashSet<String>> = HashMap::new();
        for inst in sv_mod.instances {
            if inst.gen_prefix.is_empty() {
                index.module_instances.insert(
                    (module_name.clone(), inst.instance_name.clone()),
                    inst.module_name.clone(),
                );
                inst_candidates
                    .entry(inst.instance_name)
                    .or_default()
                    .insert(inst.module_name);
            } else {
                let qualified = format!("{}.{}", inst.gen_prefix.join("."), inst.instance_name);
                index.module_instances.insert(
                    (module_name.clone(), qualified.clone()),
                    inst.module_name.clone(),
                );
                inst_candidates
                    .entry(qualified)
                    .or_default()
                    .insert(inst.module_name.clone());
                inst_candidates
                    .entry(inst.instance_name.clone())
                    .or_default()
                    .insert(inst.module_name.clone());
                gen_bare_instances
                    .entry(inst.instance_name)
                    .or_default()
                    .insert(inst.module_name);
            }
        }
        for (bare_inst, target_mods) in gen_bare_instances {
            if target_mods.len() == 1
                && let Some(only_mod) = target_mods.into_iter().next()
            {
                index
                    .module_instances
                    .entry((module_name.clone(), bare_inst))
                    .or_insert(only_mod);
            }
        }

        index.modules.insert(
            module_name,
            ModuleSourceInfo {
                file_id: doc.id,
                path: doc.path.to_path_buf(),
                module_site: decl_site(doc.text, sv_mod.module_offset),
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

    #[test]
    fn extracts_sv_one_hot_enums_localparam_fsms_pkg_namespacing_generate_paths_and_signedness() {
        let pkg_a = r#"package pkg_a;
    typedef enum logic [3:0] {
        A_IDLE = 4'b0001 << 0,
        A_SEND = 4'b0001 << 1,
        A_DONE = 4'b0001 << 2
    } state_t;
endpackage
"#;
        let pkg_b = r#"package pkg_b;
    typedef enum logic [1:0] {
        B_INIT = 2'd0,
        B_WAIT = 2'd1
    } state_t;
endpackage
"#;
        let sub_src = r#"module sub_leaf (
    input logic clk,
    output logic signed [7:0] delta
);
    logic [7:0] cnt;
endmodule
"#;
        let top_src = r#"module sv_top (
    input logic clk,
    input logic signed [15:0] sample_in
);
    typedef struct packed {
        logic [3:0] hdr;
        logic [3:0] payload;
    } pkt_t;

    pkg_a::state_t tx_state;
    pkg_b::state_t rx_state;

    localparam logic [1:0] LP_IDLE = 2'd0;
    localparam logic [1:0] LP_BUSY = 2'd1;
    localparam logic [1:0] LP_ERR  = 2'd2;

    logic [1:0] lp_fsm;
    logic [7:0] a, b, c;
    pkt_t pkt_bus;
    int signed_cnt;

    always_ff @(posedge clk) begin
        case (lp_fsm)
            LP_IDLE: lp_fsm <= LP_BUSY;
            LP_BUSY: lp_fsm <= LP_ERR;
            default: lp_fsm <= LP_IDLE;
        endcase
    end

    sub_leaf u0 (.clk(clk), .delta()), u1 (.clk(clk), .delta());

    generate
        if (1) begin : gen_a
            logic [7:0] tmp;
            sub_leaf u_sub (.clk(clk), .delta());
        end
        if (1) begin : gen_b
            logic [7:0] tmp;
        end
    endgenerate
endmodule
"#;

        let index = ProjectWaveformIndex::from_sources(&[
            SourceDocRef {
                id: FileId(1),
                path: Path::new("/proj/source/pkg_a.sv"),
                language: Language::SystemVerilog,
                text: pkg_a,
            },
            SourceDocRef {
                id: FileId(2),
                path: Path::new("/proj/source/pkg_b.sv"),
                language: Language::SystemVerilog,
                text: pkg_b,
            },
            SourceDocRef {
                id: FileId(3),
                path: Path::new("/proj/source/sub_leaf.sv"),
                language: Language::SystemVerilog,
                text: sub_src,
            },
            SourceDocRef {
                id: FileId(4),
                path: Path::new("/proj/source/sv_top.sv"),
                language: Language::SystemVerilog,
                text: top_src,
            },
        ]);
        let empty_docs = DocumentStore::default();

        // One-hot package enum `pkg_a::state_t` with shift expressions.
        let mut tx_sig = dummy_signal("tx_state", "sv_top.tx_state");
        tx_sig.bits = 4;
        let tx_table = index
            .resolve_fsm_table(&tx_sig, Some("sv_top"))
            .expect("expected pkg_a::state_t table");
        assert_eq!(tx_table.decode(1), Some("A_IDLE"));
        assert_eq!(tx_table.decode(2), Some("A_SEND"));
        assert_eq!(tx_table.decode(4), Some("A_DONE"));

        // Distinct `pkg_b::state_t` does NOT collide with `pkg_a::state_t`.
        let rx_sig = dummy_signal("rx_state", "sv_top.rx_state");
        let rx_table = index
            .resolve_fsm_table(&rx_sig, Some("sv_top"))
            .expect("expected pkg_b::state_t table");
        assert_eq!(rx_table.decode(0), Some("B_INIT"));
        assert_eq!(rx_table.decode(1), Some("B_WAIT"));

        // Usage-inferred `localparam` FSM from `case (lp_fsm)`.
        let lp_sig = dummy_signal("lp_fsm", "sv_top.lp_fsm");
        let lp_table = index
            .resolve_fsm_table(&lp_sig, Some("sv_top"))
            .expect("expected localparam FSM table");
        assert_eq!(lp_table.decode(0), Some("LP_IDLE"));
        assert_eq!(lp_table.decode(1), Some("LP_BUSY"));
        assert_eq!(lp_table.decode(2), Some("LP_ERR"));

        // Multi-var decl (`logic [7:0] a, b, c;`) and typedef var (`pkt_t pkt_bus;`).
        for var_name in ["a", "b", "c", "pkt_bus"] {
            let sig = dummy_signal(var_name, &format!("sv_top.{var_name}"));
            let loc = index
                .resolve_signal_source(&sig, Some("sv_top"), None, &empty_docs)
                .unwrap_or_else(|| panic!("expected source for {var_name}"));
            assert_eq!(loc.file_id, Some(FileId(4)));
            assert_eq!(&top_src[loc.offset..loc.offset + var_name.len()], var_name);
        }

        // Multi-instance line (`sub_leaf u0 (...), u1 (...);`).
        for inst in ["u0", "u1"] {
            let sig = dummy_signal("cnt", &format!("sv_top.{inst}.cnt"));
            let loc = index
                .resolve_signal_source(&sig, Some("sv_top"), None, &empty_docs)
                .unwrap_or_else(|| panic!("expected source for {inst}.cnt"));
            assert_eq!(loc.file_id, Some(FileId(3)));
            assert_eq!(&sub_src[loc.offset..loc.offset + 3], "cnt");
        }

        // Generate-block scoped declarations resolve to their distinct declaration lines.
        let gen_a_tmp = dummy_signal("tmp", "sv_top.gen_a.tmp");
        let gen_b_tmp = dummy_signal("tmp", "sv_top.gen_b.tmp");
        let loc_a = index
            .resolve_signal_source(&gen_a_tmp, Some("sv_top"), None, &empty_docs)
            .expect("gen_a.tmp source");
        let loc_b = index
            .resolve_signal_source(&gen_b_tmp, Some("sv_top"), None, &empty_docs)
            .expect("gen_b.tmp source");
        assert_ne!(
            loc_a.line_1_based, loc_b.line_1_based,
            "gen_a.tmp and gen_b.tmp should resolve to distinct source lines"
        );

        // Child module instantiated inside a generate block (`sv_top.gen_a.u_sub.delta`).
        let gen_sub_delta = dummy_signal("delta", "sv_top.gen_a.u_sub.delta");
        let loc_sub = index
            .resolve_signal_source(&gen_sub_delta, Some("sv_top"), None, &empty_docs)
            .expect("gen_a.u_sub.delta source");
        assert_eq!(loc_sub.file_id, Some(FileId(3)));
        assert_eq!(&sub_src[loc_sub.offset..loc_sub.offset + 5], "delta");

        // Signedness tracking across ports, `int` locals, and child modules.
        assert!(index.is_signal_signed(
            &dummy_signal("sample_in", "sv_top.sample_in"),
            Some("sv_top")
        ));
        assert!(index.is_signal_signed(
            &dummy_signal("signed_cnt", "sv_top.signed_cnt"),
            Some("sv_top")
        ));
        assert!(index.is_signal_signed(&gen_sub_delta, Some("sv_top")));
        assert!(!index.is_signal_signed(&dummy_signal("a", "sv_top.a"), Some("sv_top")));
    }

    #[test]
    fn sv_generate_local_shadows_module_scope_signedness_and_fsm_table() {
        let child_src = r#"
module child_shadow (
    input logic clk
);
    logic [7:0] tmp;
    logic [1:0] st;

    generate
        if (1) begin : gen_c
            logic [7:0] tmp;
            logic [1:0] st;
        end
    endgenerate
endmodule
"#;
        let top_src = r#"
module sv_shadow (
    input logic clk
);
    typedef enum logic [1:0] { TOP_A = 2'd0, TOP_B = 2'd1 } top_state_t;
    logic signed [7:0] tmp;
    top_state_t st;

    child_shadow u_child (.clk(clk));

    generate
        if (1) begin : gen_a
            logic signed [7:0] tmp;
            typedef enum logic [1:0] { GA_0 = 2'd0, GA_1 = 2'd1 } ga_t;
            ga_t st;
        end
        if (1) begin : gen_b
            logic [7:0] tmp;
            logic [1:0] st;
        end
    endgenerate
endmodule
"#;
        let index = ProjectWaveformIndex::from_sources(&[
            SourceDocRef {
                id: FileId(1),
                path: Path::new("/proj/source/child_shadow.sv"),
                language: Language::SystemVerilog,
                text: child_src,
            },
            SourceDocRef {
                id: FileId(2),
                path: Path::new("/proj/source/sv_shadow.sv"),
                language: Language::SystemVerilog,
                text: top_src,
            },
        ]);

        let top_tmp = dummy_signal("tmp", "sv_shadow.tmp");
        let gen_a_tmp = dummy_signal("tmp", "sv_shadow.gen_a.tmp");
        let gen_b_tmp = dummy_signal("tmp", "sv_shadow.gen_b.tmp");
        let child_tmp = dummy_signal("tmp", "sv_shadow.u_child.tmp");
        let child_gen_tmp = dummy_signal("tmp", "sv_shadow.u_child.gen_c.tmp");
        assert!(index.is_signal_signed(&top_tmp, Some("sv_shadow")));
        assert!(index.is_signal_signed(&gen_a_tmp, Some("sv_shadow")));
        assert!(
            !index.is_signal_signed(&gen_b_tmp, Some("sv_shadow")),
            "unsigned generate-local `gen_b.tmp` must not inherit module-scope signed `tmp`"
        );
        assert!(
            !index.is_signal_signed(&child_tmp, Some("sv_shadow")),
            "unsigned child-module `u_child.tmp` must not inherit parent signed `tmp`"
        );
        assert!(
            !index.is_signal_signed(&child_gen_tmp, Some("sv_shadow")),
            "unsigned child generate-local `u_child.gen_c.tmp` must not inherit parent signed `tmp`"
        );

        let top_st = dummy_signal("st", "sv_shadow.st");
        let gen_a_st = dummy_signal("st", "sv_shadow.gen_a.st");
        let gen_b_st = dummy_signal("st", "sv_shadow.gen_b.st");
        let child_st = dummy_signal("st", "sv_shadow.u_child.st");
        let child_gen_st = dummy_signal("st", "sv_shadow.u_child.gen_c.st");
        assert_eq!(
            index
                .resolve_fsm_table(&top_st, Some("sv_shadow"))
                .and_then(|t| t.decode(0).map(str::to_owned)),
            Some("TOP_A".to_owned())
        );
        assert_eq!(
            index
                .resolve_fsm_table(&gen_a_st, Some("sv_shadow"))
                .and_then(|t| t.decode(1).map(str::to_owned)),
            Some("GA_1".to_owned())
        );
        assert!(
            index
                .resolve_fsm_table(&gen_b_st, Some("sv_shadow"))
                .is_none(),
            "plain generate-local `gen_b.st` must not inherit module-scope enum `st`"
        );
        assert!(
            index
                .resolve_fsm_table(&child_st, Some("sv_shadow"))
                .is_none(),
            "plain child-module `u_child.st` must not inherit parent enum `st`"
        );
        assert!(
            index
                .resolve_fsm_table(&child_gen_st, Some("sv_shadow"))
                .is_none(),
            "plain child generate-local `u_child.gen_c.st` must not inherit parent enum `st`"
        );
    }

    #[test]
    fn sv_waveform_index_respects_project_defines_and_include_dirs() {
        let src = r#"
module cfg_mod (
    input logic clk
);
`ifdef FAST_SIM
    typedef enum logic [1:0] { F_IDLE = 2'd0, F_GO = 2'd2 } state_e;
    logic signed [7:0] sample;
`else
    typedef enum logic [1:0] { S_IDLE = 2'd0, S_RUN = 2'd1 } state_e;
    logic [7:0] sample;
`endif
    state_e cur_state;
endmodule
"#;
        let docs = [SourceDocRef {
            id: FileId(1),
            path: Path::new("source/cfg_mod.sv"),
            language: Language::SystemVerilog,
            text: src,
        }];
        let sample_sig = dummy_signal("sample", "cfg_mod.sample");
        let state_sig = dummy_signal("cur_state", "cfg_mod.cur_state");

        let default_idx = ProjectWaveformIndex::from_sources_with_config(&docs, &[], &[]);
        assert!(!default_idx.is_signal_signed(&sample_sig, Some("cfg_mod")));
        assert_eq!(
            default_idx
                .resolve_fsm_table(&state_sig, Some("cfg_mod"))
                .and_then(|t| t.decode(1).map(str::to_owned)),
            Some("S_RUN".to_owned())
        );

        let fast_idx = ProjectWaveformIndex::from_sources_with_config(
            &docs,
            &[("FAST_SIM".to_owned(), "1".to_owned())],
            &[],
        );
        assert!(fast_idx.is_signal_signed(&sample_sig, Some("cfg_mod")));
        assert_eq!(
            fast_idx
                .resolve_fsm_table(&state_sig, Some("cfg_mod"))
                .and_then(|t| t.decode(2).map(str::to_owned)),
            Some("F_GO".to_owned())
        );
        assert!(
            fast_idx
                .resolve_fsm_table(&state_sig, Some("cfg_mod"))
                .and_then(|t| t.decode(1).map(str::to_owned))
                .is_none()
        );
    }
}
