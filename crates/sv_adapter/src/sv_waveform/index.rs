use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
};

use alchitry_diagnostics::FileId;
use astli::{
    parse::{Parsed, parse_expanded},
    preproc::{Build, Session},
    syntax::{
        SyntaxKind, SyntaxNode, SyntaxToken,
        ast::{self, AstNode},
        tokenize,
    },
    text::{Origins, SourceId, clean},
};

use crate::{
    OverlayReader, SvElaborationSession, SvSource,
    signals::{SvElaboratedWaveformMeta, is_syntactically_signed_type},
    syntax_util::{
        block_label, clean_ident, clean_text, first_ident_descendant, last_direct_ident_token,
    },
};

use super::{
    SvWaveformDecl, SvWaveformEnum, SvWaveformInstance, SvWaveformModuleInfo,
    const_eval::eval_sv_const_expr, fsm_infer::infer_localparam_fsm_usage,
};

struct TokenOffsetMapper<'a> {
    parsed: &'a Parsed,
    origins: &'a Origins,
    file_src_id: SourceId,
}

impl TokenOffsetMapper<'_> {
    fn offset_of(&self, tok: &SyntaxToken) -> usize {
        let Some(span) = self.parsed.span(tok) else {
            return 0;
        };
        let spelled = self.origins.spelled(span);
        if spelled.src_id == self.file_src_id {
            return spelled.start as usize;
        }
        let reported = self.origins.spelled(self.origins.reported_at(span));
        if reported.src_id == self.file_src_id {
            return reported.start as usize;
        }
        for inc in self.origins.include_trace(reported.src_id) {
            let inc_spelled = self.origins.spelled(inc);
            if inc_spelled.src_id == self.file_src_id {
                return inc_spelled.start as usize;
            }
        }
        0
    }
}

/// Extracts AST- and CTFE-backed waveform metadata across all SystemVerilog sources and headers:
/// - Enum tables (including one-hot / constant-expression values and `pkg::type_t` namespacing),
/// - Usage-inferred `localparam`/`parameter` FSM tables (`case`, `==`, `!=`, `=`, `<=`),
/// - Complete signal/port/variable declaration offsets (multi-var lines, typedefs, generate blocks),
/// - All child module instantiations (multi-instance lines and generate blocks), and
/// - Signal signedness (`logic signed`, `int`, `integer`, `shortint`, `longint`, `byte`, typedefs).
pub fn extract_sv_waveform_index(
    sources: &[SvSource],
    headers: &[SvSource],
    defines: &[(String, String)],
    include_dirs: &[PathBuf],
) -> Vec<SvWaveformModuleInfo> {
    if sources.is_empty() {
        return Vec::new();
    }
    let session =
        SvElaborationSession::new_with_config(sources, headers, &[], defines, include_dirs, &[]);
    extract_sv_waveform_index_with_session(
        sources,
        headers,
        defines,
        include_dirs,
        session.as_ref(),
    )
}

pub(super) fn extract_sv_waveform_index_with_session(
    sources: &[SvSource],
    headers: &[SvSource],
    defines: &[(String, String)],
    include_dirs: &[PathBuf],
    session: Option<&SvElaborationSession>,
) -> Vec<SvWaveformModuleInfo> {
    if sources.is_empty() {
        return Vec::new();
    }

    // Preprocess all headers and sources with active defines and include_dirs so inactive
    // `ifdef` branches are excluded and declaration byte offsets map back via `Origins`.
    let reader = OverlayReader::new(sources.iter().chain(headers));
    let mut build = Build::new().include_files(
        sources
            .iter()
            .chain(headers)
            .map(|s| s.path.clone())
            .collect::<Vec<_>>(),
    );
    let mut seen_dirs = HashSet::new();
    for dir in include_dirs {
        let cleaned = clean(dir);
        if !cleaned.as_os_str().is_empty() && seen_dirs.insert(cleaned.clone()) {
            build = build.include_dir(cleaned);
        }
    }
    for src in sources.iter().chain(headers) {
        if let Some(parent) = src.path.parent()
            && !parent.as_os_str().is_empty()
        {
            let cleaned = clean(parent);
            if seen_dirs.insert(cleaned.clone()) {
                build = build.include_dir(cleaned);
            }
        }
    }
    for (name, value) in defines {
        if !name.trim().is_empty() {
            build = build.define(name.clone(), value.clone());
        }
    }
    let mut pp_session = Session::reading(&reader).building(build);
    let parsed_headers: Vec<Parsed> = headers
        .iter()
        .map(|src| {
            let src_id = pp_session.add(src.path.clone(), src.text.clone());
            let expanded = pp_session.expand(src_id);
            parse_expanded(&pp_session, &expanded.tokens)
        })
        .collect();
    let parsed_sources: Vec<(&SvSource, SourceId, Parsed)> = sources
        .iter()
        .map(|src| {
            let src_id = pp_session.add(src.path.clone(), src.text.clone());
            let expanded = pp_session.expand(src_id);
            let parsed = parse_expanded(&pp_session, &expanded.tokens);
            (src, src_id, parsed)
        })
        .collect();
    let origins = pp_session.into_origins();

    // Pass 1 (lazy): fallback compilation-unit (keyed per source file) and package-level
    // typedef enums, signedness, and scalar params are populated on demand if `session` is
    // absent or any individual module fails to produce elaborated metadata.
    let mut fallback_collected = false;
    let mut unit_enums_by_file: HashMap<FileId, HashMap<String, SvWaveformEnum>> = HashMap::new();
    let mut pkg_enums: HashMap<(String, String), SvWaveformEnum> = HashMap::new();
    let mut unit_signed_by_file: HashMap<FileId, HashSet<String>> = HashMap::new();
    let mut pkg_signed_typedefs: HashSet<(String, String)> = HashSet::new();
    let mut unit_params_by_file: HashMap<FileId, HashMap<String, u64>> = HashMap::new();
    let mut pkg_params: HashMap<(String, String), u64> = HashMap::new();
    let empty_enums: HashMap<String, SvWaveformEnum> = HashMap::new();
    let empty_signed: HashSet<String> = HashSet::new();
    let empty_params: HashMap<String, u64> = HashMap::new();

    // Pass 2: index every module declaration in preprocessed `sources`, combining authoritative
    // `astli` CTFE metadata with CST source byte offsets, child instances, and usage FSM inference.
    let mut modules = Vec::new();
    for (src, src_id, parsed) in &parsed_sources {
        let Some(file) = ast::SourceFile::cast(parsed.root.clone()) else {
            continue;
        };
        let offsets = TokenOffsetMapper {
            parsed,
            origins: &origins,
            file_src_id: *src_id,
        };
        let file_imports = collect_imports(file.items());
        for item in file.items() {
            let ast::Item::ModuleDecl(module) = item else {
                continue;
            };
            let Some(name_tok) = module.name() else {
                continue;
            };
            let module_name = clean_ident(&name_tok);
            if module_name.is_empty() {
                continue;
            }
            let elab_meta =
                session.and_then(|s| s.waveform_module_metadata_in_file(src.file, &module_name));
            if elab_meta.is_none() && !fallback_collected {
                let mut header_params: HashMap<String, u64> = HashMap::new();
                let mut header_enums: HashMap<String, SvWaveformEnum> = HashMap::new();
                let mut header_signed: HashSet<String> = HashSet::new();
                for hdr in &parsed_headers {
                    let Some(fb_file) = ast::SourceFile::cast(hdr.root.clone()) else {
                        continue;
                    };
                    collect_unit_and_pkg_fallback(
                        &fb_file,
                        &mut header_params,
                        &mut pkg_params,
                        &mut header_enums,
                        &mut pkg_enums,
                        &mut header_signed,
                        &mut pkg_signed_typedefs,
                    );
                }
                for (fb_src, _, fb_parsed) in &parsed_sources {
                    let Some(fb_file) = ast::SourceFile::cast(fb_parsed.root.clone()) else {
                        continue;
                    };
                    let mut file_params = header_params.clone();
                    let mut file_enums = header_enums.clone();
                    let mut file_signed = header_signed.clone();
                    collect_unit_and_pkg_fallback(
                        &fb_file,
                        &mut file_params,
                        &mut pkg_params,
                        &mut file_enums,
                        &mut pkg_enums,
                        &mut file_signed,
                        &mut pkg_signed_typedefs,
                    );
                    unit_params_by_file.insert(fb_src.file, file_params);
                    unit_enums_by_file.insert(fb_src.file, file_enums);
                    unit_signed_by_file.insert(fb_src.file, file_signed);
                }
                fallback_collected = true;
            }
            let file_unit_enums = unit_enums_by_file.get(&src.file).unwrap_or(&empty_enums);
            let file_unit_signed = unit_signed_by_file.get(&src.file).unwrap_or(&empty_signed);
            let file_unit_params = unit_params_by_file.get(&src.file).unwrap_or(&empty_params);
            if let Some(info) = extract_module_waveform_info(
                src.file,
                &src.path,
                &module,
                &module_name,
                offsets.offset_of(&name_tok),
                &offsets,
                &file_imports,
                elab_meta.as_ref(),
                file_unit_enums,
                &pkg_enums,
                file_unit_signed,
                &pkg_signed_typedefs,
                file_unit_params,
                &pkg_params,
            ) {
                modules.push(info);
            }
        }
    }

    modules
}

fn collect_unit_and_pkg_fallback(
    file: &ast::SourceFile,
    global_params: &mut HashMap<String, u64>,
    pkg_params: &mut HashMap<(String, String), u64>,
    global_enums: &mut HashMap<String, SvWaveformEnum>,
    pkg_enums: &mut HashMap<(String, String), SvWaveformEnum>,
    global_signed_typedefs: &mut HashSet<String>,
    pkg_signed_typedefs: &mut HashSet<(String, String)>,
) {
    for item in file.items() {
        match item {
            ast::Item::ParamDecl(param) => {
                collect_param_constants(&param, global_params, pkg_params);
            }
            ast::Item::Typedef(td) => {
                collect_typedef_info(
                    &td,
                    None,
                    global_params,
                    pkg_params,
                    global_enums,
                    pkg_enums,
                    global_signed_typedefs,
                    pkg_signed_typedefs,
                );
            }
            ast::Item::PackageDecl(pkg) => {
                let Some(pkg_name) = pkg.name().map(|t| clean_ident(&t)) else {
                    continue;
                };
                if pkg_name.is_empty() {
                    continue;
                }
                let mut local_pkg_params = global_params.clone();
                for pkg_item in pkg.items() {
                    match pkg_item {
                        ast::Item::ParamDecl(param) => {
                            let declared =
                                collect_param_constants(&param, &mut local_pkg_params, pkg_params);
                            for (k, v) in declared {
                                pkg_params.insert((pkg_name.clone(), k), v);
                            }
                        }
                        ast::Item::Typedef(td) => {
                            collect_typedef_info(
                                &td,
                                Some(&pkg_name),
                                &local_pkg_params,
                                pkg_params,
                                global_enums,
                                pkg_enums,
                                global_signed_typedefs,
                                pkg_signed_typedefs,
                            );
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

#[derive(Clone, Debug)]
enum ImportTarget {
    Wildcard(String),
    Specific(String, String),
}

fn collect_imports(items: impl Iterator<Item = ast::Item>) -> Vec<ImportTarget> {
    let mut out = Vec::new();
    for item in items {
        if let ast::Item::ImportDecl(imp) = item {
            extract_imports_from_node(imp.syntax(), &mut out);
        }
    }
    out
}

fn extract_imports_from_node(node: &SyntaxNode, out: &mut Vec<ImportTarget>) {
    let text = node.text().to_string();
    let sig: Vec<_> = tokenize(&text)
        .into_iter()
        .filter(|tok| !tok.kind.is_trivia() && tok.kind != SyntaxKind::EOF)
        .collect();
    let mut i = 0usize;
    while i < sig.len() {
        if matches!(sig[i].kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
            && sig
                .get(i + 1)
                .is_some_and(|t| t.kind == SyntaxKind::COLON_COLON)
            && let Some(rhs) = sig.get(i + 2)
        {
            let pkg = clean_text(sig[i].text(&text));
            if rhs.kind == SyntaxKind::STAR {
                out.push(ImportTarget::Wildcard(pkg));
            } else if matches!(rhs.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
                out.push(ImportTarget::Specific(pkg, clean_text(rhs.text(&text))));
            }
            i += 3;
            continue;
        }
        i += 1;
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_module_waveform_info(
    file: FileId,
    _path: &Path,
    module: &ast::ModuleDecl,
    module_name: &str,
    module_offset: usize,
    offsets: &TokenOffsetMapper<'_>,
    file_imports: &[ImportTarget],
    elab_meta: Option<&SvElaboratedWaveformMeta>,
    global_enums: &HashMap<String, SvWaveformEnum>,
    pkg_enums: &HashMap<(String, String), SvWaveformEnum>,
    global_signed_typedefs: &HashSet<String>,
    pkg_signed_typedefs: &HashSet<(String, String)>,
    global_params: &HashMap<String, u64>,
    pkg_params: &HashMap<(String, String), u64>,
) -> Option<SvWaveformModuleInfo> {
    let has_elab = elab_meta.is_some();

    let mut module_imports = Vec::new();
    // Collect header package imports (`module foo import pkg::*; (...)`).
    for child in module.syntax().children() {
        if let Some(imp) = ast::ImportDecl::cast(child) {
            extract_imports_from_node(imp.syntax(), &mut module_imports);
        }
    }
    for item in module.items() {
        if let ast::Item::ImportDecl(imp) = item {
            extract_imports_from_node(imp.syntax(), &mut module_imports);
        }
    }
    let mut imports = file_imports.to_vec();
    imports.extend(module_imports.iter().cloned());

    // Build effective parameter map with `astli` CTFE values authoritative and IEEE-1800
    // precedence: file wildcard imports < `$unit` < file explicit imports < module wildcard
    // imports < module explicit imports < module params.
    let effective_pkg_params = if let Some(meta) = elab_meta {
        meta.package_param_values.clone()
    } else {
        pkg_params.clone()
    };
    let mut local_params: HashMap<String, u64> = HashMap::new();
    for imp in file_imports {
        if let ImportTarget::Wildcard(pkg) = imp {
            for ((p, name), &val) in &effective_pkg_params {
                if p == pkg {
                    local_params.insert(name.clone(), val);
                }
            }
        }
    }
    if let Some(meta) = elab_meta {
        for (k, &v) in &meta.unit_param_values {
            local_params.insert(k.clone(), v);
        }
    } else {
        for (k, &v) in global_params {
            local_params.insert(k.clone(), v);
        }
    }
    for imp in file_imports {
        if let ImportTarget::Specific(pkg, name) = imp
            && let Some(&val) = effective_pkg_params.get(&(pkg.clone(), name.clone()))
        {
            local_params.insert(name.clone(), val);
        }
    }
    for imp in &module_imports {
        if let ImportTarget::Wildcard(pkg) = imp {
            for ((p, name), &val) in &effective_pkg_params {
                if p == pkg {
                    local_params.insert(name.clone(), val);
                }
            }
        }
    }
    for imp in &module_imports {
        if let ImportTarget::Specific(pkg, name) = imp
            && let Some(&val) = effective_pkg_params.get(&(pkg.clone(), name.clone()))
        {
            local_params.insert(name.clone(), val);
        }
    }

    let mut declared_module_params: HashMap<String, u64> = HashMap::new();
    if let Some(meta) = elab_meta {
        for (k, &v) in &meta.param_values {
            local_params.insert(k.clone(), v);
            declared_module_params.insert(k.clone(), v);
        }
    } else {
        for child in module.syntax().children() {
            if child.kind() == SyntaxKind::PARAM_PORT_LIST {
                for param_decl in child.descendants().filter_map(ast::ParamDecl::cast) {
                    collect_param_constants(&param_decl, &mut local_params, &effective_pkg_params);
                    collect_param_constants(
                        &param_decl,
                        &mut declared_module_params,
                        &effective_pkg_params,
                    );
                }
            }
        }
        for item in module.items() {
            if let ast::Item::ParamDecl(param_decl) = item {
                collect_param_constants(&param_decl, &mut local_params, &effective_pkg_params);
                collect_param_constants(
                    &param_decl,
                    &mut declared_module_params,
                    &effective_pkg_params,
                );
            }
        }
    }

    // Build fallback typedef enum and signedness maps only when elaboration was unavailable.
    let mut local_enums = HashMap::new();
    let mut local_signed_typedefs = HashSet::new();
    if !has_elab {
        local_enums = global_enums.clone();
        local_signed_typedefs = global_signed_typedefs.clone();
        for imp in &imports {
            match imp {
                ImportTarget::Wildcard(pkg) => {
                    for ((p, name), table) in pkg_enums {
                        if p == pkg {
                            local_enums.insert(name.clone(), table.clone());
                        }
                    }
                    for (p, name) in pkg_signed_typedefs {
                        if p == pkg {
                            local_signed_typedefs.insert(name.clone());
                        }
                    }
                }
                ImportTarget::Specific(pkg, name) => {
                    if let Some(table) = pkg_enums.get(&(pkg.clone(), name.clone())) {
                        local_enums.insert(name.clone(), table.clone());
                    }
                    if pkg_signed_typedefs.contains(&(pkg.clone(), name.clone())) {
                        local_signed_typedefs.insert(name.clone());
                    }
                }
            }
        }
        let mut dummy_pkg_enums = HashMap::new();
        let mut dummy_pkg_signed = HashSet::new();
        for item in module.items() {
            if let ast::Item::Typedef(td) = item {
                collect_typedef_info(
                    &td,
                    None,
                    &local_params,
                    &effective_pkg_params,
                    &mut local_enums,
                    &mut dummy_pkg_enums,
                    &mut local_signed_typedefs,
                    &mut dummy_pkg_signed,
                );
            }
        }
    }

    let mut declarations: Vec<SvWaveformDecl> = Vec::new();
    let mut decl_index: HashMap<String, usize> = HashMap::new();
    let mut instances: Vec<SvWaveformInstance> = Vec::new();
    let mut fsm_map: BTreeMap<String, SvWaveformEnum> = BTreeMap::new();
    let mut signed_set: HashSet<String> = HashSet::new();

    if let Some(meta) = elab_meta {
        signed_set.extend(meta.signed_signals.iter().cloned());
        for (sig_name, table) in &meta.enum_signals {
            fsm_map.insert(sig_name.clone(), table.clone());
        }
    }

    // 1. ANSI/non-ANSI header ports (exact source offsets; fallback type info only if `!has_elab`).
    if let Some(port_list) = module.port_list() {
        let mut carried_ty: Option<String> = None;
        for port in port_list.ports() {
            let raw_ty = port
                .data_type()
                .map(|d| d.syntax().text().to_string())
                .or_else(|| {
                    let has_dir = port
                        .syntax()
                        .children_with_tokens()
                        .filter_map(|e| e.into_token())
                        .any(|t| {
                            matches!(
                                t.kind(),
                                SyntaxKind::INPUT_KW
                                    | SyntaxKind::OUTPUT_KW
                                    | SyntaxKind::INOUT_KW
                                    | SyntaxKind::REF_KW
                            )
                        });
                    if has_dir { None } else { carried_ty.clone() }
                });
            if port.data_type().is_some() {
                carried_ty = raw_ty.clone();
            } else if raw_ty.is_none() {
                carried_ty = None;
            }
            let Some(name_tok) = port
                .declarator()
                .and_then(|d| d.name())
                .or_else(|| last_direct_ident_token(port.syntax()))
            else {
                continue;
            };
            let name = clean_ident(&name_tok);
            if name.is_empty() {
                continue;
            }
            let signed = if has_elab {
                signed_set.contains(&name)
            } else {
                let s = is_type_signed(
                    raw_ty.as_deref(),
                    &local_signed_typedefs,
                    pkg_signed_typedefs,
                );
                if s {
                    signed_set.insert(name.clone());
                }
                s
            };
            record_decl(
                &mut declarations,
                &mut decl_index,
                &name,
                offsets.offset_of(&name_tok),
                signed,
            );
            if !has_elab
                && !fsm_map.contains_key(&name)
                && let Some(table) = resolve_enum_for_type(
                    port.data_type().as_ref(),
                    raw_ty.as_deref(),
                    &local_enums,
                    pkg_enums,
                    &local_params,
                    &effective_pkg_params,
                )
            {
                fsm_map.insert(name, table);
            }
        }
    }

    // 2. Module body items (declaration offsets, generate prefixes, child instances;
    //    fallback type/enum resolution only when `has_elab == false`).
    let mut ctx = ModuleWalkCtx {
        has_elab,
        offsets,
        local_enums: &mut local_enums,
        pkg_enums,
        local_signed_typedefs: &mut local_signed_typedefs,
        pkg_signed_typedefs,
        local_params: &mut local_params,
        pkg_params: &effective_pkg_params,
        gen_prefix: Vec::new(),
        in_generate: false,
        declarations: &mut declarations,
        decl_index: &mut decl_index,
        instances: &mut instances,
        fsm_map: &mut fsm_map,
        signed_set: &mut signed_set,
    };
    for item in module.items() {
        walk_waveform_item(&item, &mut ctx);
    }

    // Ensure elaborated signedness is reflected on declarations.
    for decl in &mut declarations {
        if signed_set.contains(&decl.name) {
            decl.signed = true;
        }
    }

    // 3. Usage-based `localparam`/`parameter` FSM inference (for non-enum signals).
    let known_signals: HashSet<String> = declarations.iter().map(|d| d.name.clone()).collect();
    infer_localparam_fsm_usage(
        module,
        &known_signals,
        &declared_module_params,
        &local_params,
        &effective_pkg_params,
        &mut fsm_map,
    );

    let mut signed_signals: Vec<String> = signed_set.into_iter().collect();
    signed_signals.sort();

    Some(SvWaveformModuleInfo {
        file,
        name: module_name.to_owned(),
        module_offset,
        declarations,
        instances,
        fsm_signals: fsm_map.into_iter().collect(),
        signed_signals,
    })
}

struct ModuleWalkCtx<'a> {
    has_elab: bool,
    offsets: &'a TokenOffsetMapper<'a>,
    local_enums: &'a mut HashMap<String, SvWaveformEnum>,
    pkg_enums: &'a HashMap<(String, String), SvWaveformEnum>,
    local_signed_typedefs: &'a mut HashSet<String>,
    pkg_signed_typedefs: &'a HashSet<(String, String)>,
    local_params: &'a mut HashMap<String, u64>,
    pkg_params: &'a HashMap<(String, String), u64>,
    gen_prefix: Vec<String>,
    in_generate: bool,
    declarations: &'a mut Vec<SvWaveformDecl>,
    decl_index: &'a mut HashMap<String, usize>,
    instances: &'a mut Vec<SvWaveformInstance>,
    fsm_map: &'a mut BTreeMap<String, SvWaveformEnum>,
    signed_set: &'a mut HashSet<String>,
}

fn record_decl(
    declarations: &mut Vec<SvWaveformDecl>,
    decl_index: &mut HashMap<String, usize>,
    name: &str,
    offset: usize,
    signed: bool,
) {
    if let Some(&idx) = decl_index.get(name) {
        if signed {
            declarations[idx].signed = true;
        }
    } else {
        let idx = declarations.len();
        decl_index.insert(name.to_owned(), idx);
        declarations.push(SvWaveformDecl {
            name: name.to_owned(),
            offset,
            signed,
        });
    }
}

fn walk_waveform_item(item: &ast::Item, ctx: &mut ModuleWalkCtx<'_>) {
    match item {
        ast::Item::PortDecl(port_decl) => {
            let (signed_ty, enum_table) = if ctx.has_elab {
                (false, None)
            } else {
                let raw_ty = port_decl.data_type().map(|d| d.syntax().text().to_string());
                let s = is_type_signed(
                    raw_ty.as_deref(),
                    ctx.local_signed_typedefs,
                    ctx.pkg_signed_typedefs,
                );
                let e = resolve_enum_for_type(
                    port_decl.data_type().as_ref(),
                    raw_ty.as_deref(),
                    ctx.local_enums,
                    ctx.pkg_enums,
                    ctx.local_params,
                    ctx.pkg_params,
                );
                (s, e)
            };
            for decl in port_decl.declarators() {
                let Some(tok) = decl.name() else {
                    continue;
                };
                let name = clean_ident(&tok);
                if name.is_empty() {
                    continue;
                }
                let signed = signed_ty || ctx.signed_set.contains(&name);
                if signed {
                    ctx.signed_set.insert(name.clone());
                }
                record_decl(
                    ctx.declarations,
                    ctx.decl_index,
                    &name,
                    ctx.offsets.offset_of(&tok),
                    signed,
                );
                if let Some(table) = &enum_table
                    && !ctx.fsm_map.contains_key(&name)
                {
                    ctx.fsm_map.insert(name, table.clone());
                }
            }
        }
        ast::Item::VarDecl(var_decl) => {
            if var_decl
                .syntax()
                .children_with_tokens()
                .any(|el| el.kind() == SyntaxKind::GENVAR_KW)
            {
                return;
            }
            let (signed_ty, enum_table) = if ctx.has_elab {
                (false, None)
            } else {
                let raw_ty = var_decl.data_type().map(|d| d.syntax().text().to_string());
                let decl_text = var_decl.syntax().text().to_string();
                let ty_text = raw_ty.as_deref().unwrap_or(decl_text.as_str());
                let s = is_type_signed(
                    Some(ty_text),
                    ctx.local_signed_typedefs,
                    ctx.pkg_signed_typedefs,
                );
                let e = resolve_enum_for_type(
                    var_decl.data_type().as_ref(),
                    Some(ty_text),
                    ctx.local_enums,
                    ctx.pkg_enums,
                    ctx.local_params,
                    ctx.pkg_params,
                );
                (s, e)
            };
            for decl in var_decl.declarators() {
                let Some(tok) = decl.name() else {
                    continue;
                };
                let bare = clean_ident(&tok);
                if bare.is_empty() {
                    continue;
                }
                let offset = ctx.offsets.offset_of(&tok);
                let key = if ctx.gen_prefix.is_empty() {
                    bare
                } else {
                    format!("{}.{bare}", ctx.gen_prefix.join("."))
                };
                let signed = signed_ty || ctx.signed_set.contains(&key);
                if signed {
                    ctx.signed_set.insert(key.clone());
                }
                record_decl(ctx.declarations, ctx.decl_index, &key, offset, signed);
                if let Some(table) = &enum_table {
                    ctx.fsm_map.entry(key).or_insert_with(|| table.clone());
                }
            }
        }
        ast::Item::Instantiation(inst) => {
            let Some(module_name) = inst
                .type_ref()
                .as_ref()
                .and_then(|tr| first_ident_descendant(tr.syntax()))
            else {
                return;
            };
            for instance in inst.instances() {
                let Some(tok) = instance.name() else {
                    continue;
                };
                let inst_name = clean_ident(&tok);
                if inst_name.is_empty() {
                    continue;
                }
                ctx.instances.push(SvWaveformInstance {
                    instance_name: inst_name,
                    module_name: module_name.clone(),
                    gen_prefix: ctx.gen_prefix.clone(),
                });
            }
        }
        ast::Item::Typedef(td) if ctx.in_generate && !ctx.has_elab => {
            let mut dummy_pkg_enums = HashMap::new();
            let mut dummy_pkg_signed = HashSet::new();
            collect_typedef_info(
                td,
                None,
                ctx.local_params,
                ctx.pkg_params,
                ctx.local_enums,
                &mut dummy_pkg_enums,
                ctx.local_signed_typedefs,
                &mut dummy_pkg_signed,
            );
        }
        ast::Item::ParamDecl(param_decl) if ctx.in_generate && !ctx.has_elab => {
            let _ = collect_param_constants(param_decl, ctx.local_params, ctx.pkg_params);
        }
        ast::Item::GenerateRegion(region) => {
            let prev = ctx.in_generate;
            ctx.in_generate = true;
            for child in region.items() {
                walk_waveform_item(&child, ctx);
            }
            ctx.in_generate = prev;
        }
        ast::Item::Block(block) => {
            let prev = ctx.in_generate;
            ctx.in_generate = true;
            let label = block_label(block.syntax());
            let has_local_defs = !ctx.has_elab
                && block
                    .syntax()
                    .descendants()
                    .filter_map(ast::Item::cast)
                    .any(|item| matches!(item, ast::Item::Typedef(_) | ast::Item::ParamDecl(_)));
            let saved = has_local_defs.then(|| {
                (
                    ctx.local_enums.clone(),
                    ctx.local_signed_typedefs.clone(),
                    ctx.local_params.clone(),
                )
            });
            if let Some(label) = label {
                ctx.gen_prefix.push(label);
                for child in block.items() {
                    walk_waveform_item(&child, ctx);
                }
                ctx.gen_prefix.pop();
            } else {
                for child in block.items() {
                    walk_waveform_item(&child, ctx);
                }
            }
            if let Some((saved_enums, saved_signed, saved_params)) = saved {
                *ctx.local_enums = saved_enums;
                *ctx.local_signed_typedefs = saved_signed;
                *ctx.local_params = saved_params;
            }
            ctx.in_generate = prev;
        }
        ast::Item::IfStmt(if_stmt) => {
            let prev = ctx.in_generate;
            ctx.in_generate = true;
            for child in if_stmt.syntax().children().filter_map(ast::Item::cast) {
                walk_waveform_item(&child, ctx);
            }
            ctx.in_generate = prev;
        }
        ast::Item::ForStmt(for_stmt) => {
            let prev = ctx.in_generate;
            ctx.in_generate = true;
            for child in for_stmt.syntax().children().filter_map(ast::Item::cast) {
                walk_waveform_item(&child, ctx);
            }
            ctx.in_generate = prev;
        }
        ast::Item::CaseStmt(case_stmt) => {
            let prev = ctx.in_generate;
            ctx.in_generate = true;
            for case_item in case_stmt.case_items() {
                if let Some(child) = case_item.item() {
                    walk_waveform_item(&child, ctx);
                }
            }
            ctx.in_generate = prev;
        }
        ast::Item::LabeledStmt(labeled) => {
            let prev = ctx.in_generate;
            ctx.in_generate = true;
            let label = labeled.label().map(|t| clean_ident(&t));
            if let Some(child) = labeled.item() {
                if let Some(label) = label.filter(|l| !l.is_empty()) {
                    ctx.gen_prefix.push(label);
                    walk_waveform_item(&child, ctx);
                    ctx.gen_prefix.pop();
                } else {
                    walk_waveform_item(&child, ctx);
                }
            }
            ctx.in_generate = prev;
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_typedef_info(
    td: &ast::Typedef,
    pkg_name: Option<&str>,
    env: &HashMap<String, u64>,
    pkg_env: &HashMap<(String, String), u64>,
    global_enums: &mut HashMap<String, SvWaveformEnum>,
    pkg_enums: &mut HashMap<(String, String), SvWaveformEnum>,
    global_signed_typedefs: &mut HashSet<String>,
    pkg_signed_typedefs: &mut HashSet<(String, String)>,
) {
    let Some(name_tok) = td.declarator().and_then(|d| d.name()) else {
        return;
    };
    let type_name = clean_ident(&name_tok);
    if type_name.is_empty() {
        return;
    }
    let Some(data_ty) = td.data_type() else {
        return;
    };
    let raw_ty = data_ty.syntax().text().to_string();
    if is_syntactically_signed_type(&raw_ty) {
        if let Some(pkg) = pkg_name {
            pkg_signed_typedefs.insert((pkg.to_owned(), type_name.clone()));
        } else {
            global_signed_typedefs.insert(type_name.clone());
        }
    }

    let table_name = match pkg_name {
        Some(pkg) => format!("{pkg}::{type_name}"),
        None => type_name.clone(),
    };
    if let Some(table) = extract_enum_from_data_type(&data_ty, &table_name, env, pkg_env) {
        if let Some(pkg) = pkg_name {
            pkg_enums.insert((pkg.to_owned(), type_name), table);
        } else {
            global_enums.insert(type_name, table);
        }
    }
}

fn resolve_enum_for_type(
    data_type: Option<&ast::DataType>,
    raw_ty: Option<&str>,
    local_enums: &HashMap<String, SvWaveformEnum>,
    pkg_enums: &HashMap<(String, String), SvWaveformEnum>,
    env: &HashMap<String, u64>,
    pkg_env: &HashMap<(String, String), u64>,
) -> Option<SvWaveformEnum> {
    if let Some(dt) = data_type
        && let Some(inline) = extract_enum_from_data_type(dt, "enum", env, pkg_env)
    {
        return Some(inline);
    }
    let raw = raw_ty?;
    if let Some((pkg, ty_name)) = extract_qualified_type_name(raw) {
        return pkg_enums.get(&(pkg, ty_name)).cloned();
    }
    let bare = extract_bare_type_name(raw)?;
    local_enums.get(&bare).cloned()
}

fn extract_enum_from_data_type(
    data_type: &ast::DataType,
    enum_name: &str,
    env: &HashMap<String, u64>,
    pkg_env: &HashMap<(String, String), u64>,
) -> Option<SvWaveformEnum> {
    let raw_text = data_type.syntax().text().to_string();
    let header = crate::signals::type_header_prefix(&raw_text);
    let mut saw_enum = false;
    for tok in tokenize(header) {
        if matches!(tok.kind, SyntaxKind::STRUCT_KW | SyntaxKind::UNION_KW) {
            return None;
        }
        if tok.kind == SyntaxKind::ENUM_KW {
            saw_enum = true;
        }
    }
    if !saw_enum {
        return None;
    }

    let variants: Vec<ast::EnumVariant> = data_type
        .syntax()
        .descendants()
        .filter_map(ast::EnumVariant::cast)
        .collect();
    if variants.is_empty() {
        return None;
    }

    let mut local_env = env.clone();
    let mut states = Vec::new();
    let mut next_val: Option<u64> = Some(0);

    for variant in variants {
        let Some(name_tok) = variant.name() else {
            continue;
        };
        let base_name = clean_ident(&name_tok);
        if base_name.is_empty() {
            continue;
        }
        let val = if let Some(expr) = variant.expr() {
            let expr_text = expr.syntax().text().to_string();
            let Some(v) = eval_sv_const_expr(&expr_text, &local_env, pkg_env) else {
                next_val = None;
                continue;
            };
            v
        } else {
            let Some(v) = next_val else {
                continue;
            };
            v
        };
        // Support enum range syntax (`S[2] = 0` -> `S0=0, S1=1` or `S[1:2]` -> `S1, S2`).
        if let Some(dim) = variant.dimension() {
            let dim_text = dim.syntax().text().to_string();
            let inner = dim_text
                .trim()
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or("")
                .trim();
            if let Some((lhs, rhs)) = inner.split_once(':') {
                if let (Some(a), Some(b)) = (
                    eval_sv_const_expr(lhs, &local_env, pkg_env),
                    eval_sv_const_expr(rhs, &local_env, pkg_env),
                ) {
                    let count = a.abs_diff(b).saturating_add(1).min(64);
                    let mut cur = val;
                    for step in 0..count {
                        let idx = if a <= b { a + step } else { a - step };
                        let member = format!("{base_name}{idx}");
                        local_env.insert(member.clone(), cur);
                        states.push((cur, member));
                        cur = cur.saturating_add(1);
                    }
                    next_val = Some(cur);
                    continue;
                }
                next_val = None;
                continue;
            } else if let Some(count) = eval_sv_const_expr(inner, &local_env, pkg_env) {
                let count = count.min(64);
                let mut cur = val;
                for idx in 0..count {
                    let member = format!("{base_name}{idx}");
                    local_env.insert(member.clone(), cur);
                    states.push((cur, member));
                    cur = cur.saturating_add(1);
                }
                next_val = Some(cur);
                continue;
            } else {
                next_val = None;
                continue;
            }
        }
        local_env.insert(base_name.clone(), val);
        states.push((val, base_name));
        next_val = Some(val.saturating_add(1));
    }

    (!states.is_empty()).then(|| SvWaveformEnum {
        name: enum_name.to_owned(),
        states,
    })
}

fn is_type_signed(
    raw_ty: Option<&str>,
    local_signed_typedefs: &HashSet<String>,
    pkg_signed_typedefs: &HashSet<(String, String)>,
) -> bool {
    let Some(ty) = raw_ty else {
        return false;
    };
    let header = crate::signals::type_header_prefix(ty);
    if header
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|w| w == "unsigned")
    {
        return false;
    }
    if is_syntactically_signed_type(ty) {
        return true;
    }
    if let Some((pkg, name)) = extract_qualified_type_name(header) {
        return pkg_signed_typedefs.contains(&(pkg, name));
    }
    if let Some(bare) = extract_bare_type_name(header) {
        return local_signed_typedefs.contains(&bare);
    }
    false
}

fn extract_qualified_type_name(raw_ty: &str) -> Option<(String, String)> {
    let sig: Vec<_> = tokenize(raw_ty)
        .into_iter()
        .filter(|tok| !tok.kind.is_trivia() && tok.kind != SyntaxKind::EOF)
        .collect();
    for i in 0..sig.len() {
        if matches!(
            sig[i].kind,
            SyntaxKind::L_BRACK | SyntaxKind::L_PAREN | SyntaxKind::L_BRACE
        ) {
            break;
        }
        if matches!(sig[i].kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
            && sig
                .get(i + 1)
                .is_some_and(|t| t.kind == SyntaxKind::COLON_COLON)
            && let Some(rhs) = sig.get(i + 2)
            && matches!(rhs.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
        {
            return Some((
                clean_text(sig[i].text(raw_ty)),
                clean_text(rhs.text(raw_ty)),
            ));
        }
    }
    None
}

fn extract_bare_type_name(raw_ty: &str) -> Option<String> {
    let sig: Vec<_> = tokenize(raw_ty)
        .into_iter()
        .filter(|tok| !tok.kind.is_trivia() && tok.kind != SyntaxKind::EOF)
        .collect();
    for tok in sig {
        if matches!(
            tok.kind,
            SyntaxKind::L_BRACK | SyntaxKind::L_PAREN | SyntaxKind::L_BRACE
        ) {
            break;
        }
        if matches!(tok.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
            let name = clean_text(tok.text(raw_ty));
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    None
}

pub(super) fn collect_param_constants(
    param: &ast::ParamDecl,
    env: &mut HashMap<String, u64>,
    pkg_env: &HashMap<(String, String), u64>,
) -> Vec<(String, u64)> {
    let mut declared = Vec::new();
    // Skip `parameter type T = ...`.
    if param
        .syntax()
        .children_with_tokens()
        .any(|el| el.kind() == SyntaxKind::TYPE_KW)
    {
        return declared;
    }
    for decl in param.declarators() {
        let Some(name_tok) = decl.name() else {
            continue;
        };
        let name = clean_ident(&name_tok);
        if name.is_empty() {
            continue;
        }
        // Extract initializer text after `=`.
        let Some(eq_tok) = decl.eq_token() else {
            continue;
        };
        let decl_text = decl.syntax().text().to_string();
        let decl_start = usize::from(decl.syntax().text_range().start());
        let eq_end = usize::from(eq_tok.text_range().end()).saturating_sub(decl_start);
        if eq_end >= decl_text.len() {
            continue;
        }
        let rhs = decl_text[eq_end..].trim();
        if let Some(val) = eval_sv_const_expr(rhs, env, pkg_env) {
            env.insert(name.clone(), val);
            declared.push((name, val));
        }
    }
    declared
}
