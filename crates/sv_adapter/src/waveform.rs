use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
};

use alchitry_diagnostics::FileId;
use astli::{
    parse::SyntaxTree,
    syntax::{
        SyntaxKind, SyntaxNode, SyntaxToken,
        ast::{self, AstNode},
        tokenize,
    },
};

use crate::{SvElaborationSession, SvSource, signals::is_syntactically_signed_type};

/// Decoded SystemVerilog enum or usage-inferred `localparam`/`parameter` FSM state table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvWaveformEnum {
    pub name: String,
    pub states: Vec<(u64, String)>,
}

/// Source declaration site and signedness for a SystemVerilog signal/port/variable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvWaveformDecl {
    pub name: String,
    pub offset: usize,
    pub signed: bool,
}

/// Child module instantiation inside a SystemVerilog module (including generate scopes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvWaveformInstance {
    pub instance_name: String,
    pub module_name: String,
    pub gen_prefix: Vec<String>,
}

/// AST + CTFE-extracted waveform metadata for one SystemVerilog module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvWaveformModuleInfo {
    pub file: FileId,
    pub name: String,
    pub module_offset: usize,
    pub declarations: Vec<SvWaveformDecl>,
    pub instances: Vec<SvWaveformInstance>,
    pub fsm_signals: Vec<(String, SvWaveformEnum)>,
    pub signed_signals: Vec<String>,
}

/// Returns `true` when SystemVerilog source text contains an active `$dumpfile` or `$dumpvars`
/// system task call (ignoring comments and string literals).
pub fn has_dump_calls(text: &str) -> bool {
    tokenize(text).into_iter().any(|tok| {
        tok.kind == SyntaxKind::SYSTEM_IDENT && matches!(tok.text(text), "$dumpfile" | "$dumpvars")
    })
}

/// Extracts the static string path argument from the first `$dumpfile("...")` call in `text`,
/// ignoring comments and non-literal arguments.
pub fn extract_dumpfile_path(text: &str) -> Option<String> {
    let sig: Vec<_> = tokenize(text)
        .into_iter()
        .filter(|tok| !tok.kind.is_trivia() && tok.kind != SyntaxKind::EOF)
        .collect();
    for i in 0..sig.len() {
        if sig[i].kind == SyntaxKind::SYSTEM_IDENT
            && sig[i].text(text) == "$dumpfile"
            && sig
                .get(i + 1)
                .is_some_and(|t| t.kind == SyntaxKind::L_PAREN)
            && let Some(arg) = sig.get(i + 2)
            && arg.kind == SyntaxKind::STRING_LITERAL
            && sig
                .get(i + 3)
                .is_some_and(|t| t.kind == SyntaxKind::R_PAREN)
        {
            let raw = arg.text(text);
            if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                let unescaped = unescape_sv_string(inner);
                if !unescaped.is_empty() {
                    return Some(unescaped);
                }
            }
        }
    }
    None
}

fn unescape_sv_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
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

    // Pass 1: collect compilation-unit and package-level typedef enums, typedef signedness,
    // and scalar `parameter`/`localparam` values across all sources and headers.
    let mut global_enums: HashMap<String, SvWaveformEnum> = HashMap::new();
    let mut pkg_enums: HashMap<(String, String), SvWaveformEnum> = HashMap::new();
    let mut global_signed_typedefs: HashSet<String> = HashSet::new();
    let mut pkg_signed_typedefs: HashSet<(String, String)> = HashSet::new();
    let mut global_params: HashMap<String, u64> = HashMap::new();
    let mut pkg_params: HashMap<(String, String), u64> = HashMap::new();

    for src in headers.iter().chain(sources.iter()) {
        let tree = SyntaxTree::parse(src.path.clone(), src.text.clone());
        let Some(file) = ast::SourceFile::cast(tree.root().clone()) else {
            continue;
        };
        for item in file.items() {
            match item {
                ast::Item::ParamDecl(param) => {
                    collect_param_constants(&param, &mut global_params, &pkg_params);
                }
                ast::Item::Typedef(td) => {
                    collect_typedef_info(
                        &td,
                        None,
                        &global_params,
                        &pkg_params,
                        &mut global_enums,
                        &mut pkg_enums,
                        &mut global_signed_typedefs,
                        &mut pkg_signed_typedefs,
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
                                let declared = collect_param_constants(
                                    &param,
                                    &mut local_pkg_params,
                                    &pkg_params,
                                );
                                for (k, v) in declared {
                                    pkg_params.insert((pkg_name.clone(), k), v);
                                }
                            }
                            ast::Item::Typedef(td) => {
                                collect_typedef_info(
                                    &td,
                                    Some(&pkg_name),
                                    &local_pkg_params,
                                    &pkg_params,
                                    &mut global_enums,
                                    &mut pkg_enums,
                                    &mut global_signed_typedefs,
                                    &mut pkg_signed_typedefs,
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

    // Pass 2: index every module declaration in `sources`.
    let mut modules = Vec::new();
    for src in sources {
        let tree = SyntaxTree::parse(src.path.clone(), src.text.clone());
        let Some(file) = ast::SourceFile::cast(tree.root().clone()) else {
            continue;
        };
        let file_imports = collect_imports(file.items());
        for item in file.items() {
            if let ast::Item::ModuleDecl(module) = item
                && let Some(info) = extract_module_waveform_info(
                    src.file,
                    &src.path,
                    &module,
                    &file_imports,
                    session.as_ref(),
                    &global_enums,
                    &pkg_enums,
                    &global_signed_typedefs,
                    &pkg_signed_typedefs,
                    &global_params,
                    &pkg_params,
                )
            {
                modules.push(info);
            }
        }
    }

    modules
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
    file_imports: &[ImportTarget],
    session: Option<&SvElaborationSession>,
    global_enums: &HashMap<String, SvWaveformEnum>,
    pkg_enums: &HashMap<(String, String), SvWaveformEnum>,
    global_signed_typedefs: &HashSet<String>,
    pkg_signed_typedefs: &HashSet<(String, String)>,
    global_params: &HashMap<String, u64>,
    pkg_params: &HashMap<(String, String), u64>,
) -> Option<SvWaveformModuleInfo> {
    let name_tok = module.name()?;
    let module_name = clean_ident(&name_tok);
    if module_name.is_empty() {
        return None;
    }
    let module_offset = usize::from(name_tok.text_range().start());

    let elab_meta = session.and_then(|s| s.waveform_module_metadata(&module_name));

    let mut imports = file_imports.to_vec();
    for item in module.items() {
        if let ast::Item::ImportDecl(imp) = item {
            extract_imports_from_node(imp.syntax(), &mut imports);
        }
    }
    // Also collect header package imports (`module foo import pkg::*; (...)`).
    for child in module.syntax().children() {
        if let Some(imp) = ast::ImportDecl::cast(child) {
            extract_imports_from_node(imp.syntax(), &mut imports);
        }
    }

    // Build effective parameter map (CTFE values take priority over CST fallback).
    let mut local_params = global_params.clone();
    let mut effective_pkg_params = pkg_params.clone();
    if let Some(meta) = &elab_meta {
        for (k, v) in &meta.package_param_values {
            effective_pkg_params.insert(k.clone(), *v);
        }
    }
    for imp in &imports {
        match imp {
            ImportTarget::Wildcard(pkg) => {
                for ((p, name), &val) in &effective_pkg_params {
                    if p == pkg {
                        local_params.insert(name.clone(), val);
                    }
                }
            }
            ImportTarget::Specific(pkg, name) => {
                if let Some(&val) = effective_pkg_params.get(&(pkg.clone(), name.clone())) {
                    local_params.insert(name.clone(), val);
                }
            }
        }
    }

    // Collect module header parameters (`module m #(parameter P = ...)`) and body params/localparams.
    let mut declared_module_params: HashMap<String, u64> = HashMap::new();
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
    if let Some(meta) = &elab_meta {
        for (k, &v) in &meta.param_values {
            local_params.insert(k.clone(), v);
            declared_module_params.insert(k.clone(), v);
        }
    }

    // Build effective typedef enum map and typedef signedness map.
    let mut local_enums = global_enums.clone();
    let mut local_signed_typedefs = global_signed_typedefs.clone();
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

    let mut declarations: Vec<SvWaveformDecl> = Vec::new();
    let mut decl_index: HashMap<String, usize> = HashMap::new();
    let mut instances: Vec<SvWaveformInstance> = Vec::new();
    let mut fsm_map: BTreeMap<String, SvWaveformEnum> = BTreeMap::new();
    let mut signed_set: HashSet<String> = HashSet::new();

    if let Some(meta) = &elab_meta {
        signed_set.extend(meta.signed_signals.iter().cloned());
        for (sig_name, table) in &meta.enum_signals {
            fsm_map.insert(sig_name.clone(), table.clone());
        }
    }

    // 1. ANSI/non-ANSI header ports (supports multi-port declarations and typedef/pkg types).
    if let Some(port_list) = module.port_list() {
        let mut carried_ty: Option<String> = None;
        for port in port_list.ports() {
            let raw_ty = port
                .data_type()
                .map(|d| d.syntax().text().to_string())
                .or_else(|| {
                    // Inherit previous port's type when omitted on comma-separated ANSI ports
                    // (`input logic [7:0] a, b, c`) unless a new direction keyword appears.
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
                .or_else(|| last_ident_token(port.syntax()))
            else {
                continue;
            };
            let name = clean_ident(&name_tok);
            if name.is_empty() {
                continue;
            }
            let signed = is_type_signed(
                raw_ty.as_deref(),
                &local_signed_typedefs,
                pkg_signed_typedefs,
            ) || signed_set.contains(&name);
            if signed {
                signed_set.insert(name.clone());
            }
            record_decl(
                &mut declarations,
                &mut decl_index,
                &name,
                usize::from(name_tok.text_range().start()),
                signed,
            );
            if !fsm_map.contains_key(&name)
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

    // 2. Module body items (including generate blocks, multi-var lines, typedef vars, multi-instances).
    let mut ctx = ModuleWalkCtx {
        local_enums: &mut local_enums,
        pkg_enums,
        local_signed_typedefs: &mut local_signed_typedefs,
        pkg_signed_typedefs,
        local_params: &mut local_params,
        pkg_params: &effective_pkg_params,
        gen_prefix: Vec::new(),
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
        name: module_name,
        module_offset,
        declarations,
        instances,
        fsm_signals: fsm_map.into_iter().collect(),
        signed_signals,
    })
}

struct ModuleWalkCtx<'a> {
    local_enums: &'a mut HashMap<String, SvWaveformEnum>,
    pkg_enums: &'a HashMap<(String, String), SvWaveformEnum>,
    local_signed_typedefs: &'a mut HashSet<String>,
    pkg_signed_typedefs: &'a HashSet<(String, String)>,
    local_params: &'a mut HashMap<String, u64>,
    pkg_params: &'a HashMap<(String, String), u64>,
    gen_prefix: Vec<String>,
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
            let raw_ty = port_decl.data_type().map(|d| d.syntax().text().to_string());
            let signed_ty = is_type_signed(
                raw_ty.as_deref(),
                ctx.local_signed_typedefs,
                ctx.pkg_signed_typedefs,
            );
            let enum_table = resolve_enum_for_type(
                port_decl.data_type().as_ref(),
                raw_ty.as_deref(),
                ctx.local_enums,
                ctx.pkg_enums,
                ctx.local_params,
                ctx.pkg_params,
            );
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
                    usize::from(tok.text_range().start()),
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
            let raw_ty = var_decl.data_type().map(|d| d.syntax().text().to_string());
            let decl_text = var_decl.syntax().text().to_string();
            let ty_text = raw_ty.as_deref().unwrap_or(decl_text.as_str());
            let signed_ty = is_type_signed(
                Some(ty_text),
                ctx.local_signed_typedefs,
                ctx.pkg_signed_typedefs,
            );
            let enum_table = resolve_enum_for_type(
                var_decl.data_type().as_ref(),
                Some(ty_text),
                ctx.local_enums,
                ctx.pkg_enums,
                ctx.local_params,
                ctx.pkg_params,
            );
            for decl in var_decl.declarators() {
                let Some(tok) = decl.name() else {
                    continue;
                };
                let bare = clean_ident(&tok);
                if bare.is_empty() {
                    continue;
                }
                let offset = usize::from(tok.text_range().start());
                if ctx.gen_prefix.is_empty() {
                    let signed = signed_ty || ctx.signed_set.contains(&bare);
                    if signed {
                        ctx.signed_set.insert(bare.clone());
                    }
                    record_decl(ctx.declarations, ctx.decl_index, &bare, offset, signed);
                    if let Some(table) = &enum_table {
                        ctx.fsm_map.entry(bare).or_insert_with(|| table.clone());
                    }
                } else {
                    let scoped = format!("{}.{bare}", ctx.gen_prefix.join("."));
                    let signed = signed_ty || ctx.signed_set.contains(&scoped);
                    if signed {
                        ctx.signed_set.insert(scoped.clone());
                    }
                    record_decl(ctx.declarations, ctx.decl_index, &scoped, offset, signed);
                    if let Some(table) = &enum_table {
                        ctx.fsm_map.entry(scoped).or_insert_with(|| table.clone());
                    }
                }
            }
        }
        ast::Item::Instantiation(inst) => {
            let Some(module_name) = inst.type_ref().as_ref().and_then(type_ref_name) else {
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
        ast::Item::Typedef(td) if !ctx.gen_prefix.is_empty() => {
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
        ast::Item::ParamDecl(param_decl) if !ctx.gen_prefix.is_empty() => {
            let _ = collect_param_constants(param_decl, ctx.local_params, ctx.pkg_params);
        }
        ast::Item::GenerateRegion(region) => {
            for child in region.items() {
                walk_waveform_item(&child, ctx);
            }
        }
        ast::Item::Block(block) => {
            let label = block_label(block.syntax());
            let has_local_defs = block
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
        }
        ast::Item::IfStmt(if_stmt) => {
            for child in if_stmt.syntax().children().filter_map(ast::Item::cast) {
                walk_waveform_item(&child, ctx);
            }
        }
        ast::Item::ForStmt(for_stmt) => {
            for child in for_stmt.syntax().children().filter_map(ast::Item::cast) {
                walk_waveform_item(&child, ctx);
            }
        }
        ast::Item::CaseStmt(case_stmt) => {
            for case_item in case_stmt.case_items() {
                if let Some(child) = case_item.item() {
                    walk_waveform_item(&child, ctx);
                }
            }
        }
        ast::Item::LabeledStmt(labeled) => {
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
        }
        _ => {}
    }
}

fn block_label(block: &SyntaxNode) -> Option<String> {
    let mut saw_begin = false;
    let mut saw_colon = false;
    for el in block.children_with_tokens() {
        let Some(tok) = el.into_token() else {
            continue;
        };
        if tok.kind().is_trivia() {
            continue;
        }
        if !saw_begin {
            if tok.kind() == SyntaxKind::BEGIN_KW {
                saw_begin = true;
            }
            continue;
        }
        if !saw_colon {
            if tok.kind() == SyntaxKind::COLON {
                saw_colon = true;
                continue;
            }
            return None;
        }
        if matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
            let name = clean_ident(&tok);
            return (!name.is_empty()).then_some(name);
        }
        return None;
    }
    None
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
    // Only extract variants when the outer type itself is an `enum` (not a `struct`/`union`
    // containing an inline enum member).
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
    let mut next_val: u64 = 0;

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
            eval_sv_const_expr(&expr_text, &local_env, pkg_env)?
        } else {
            next_val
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
                    next_val = cur;
                    continue;
                }
            } else if let Some(count) = eval_sv_const_expr(inner, &local_env, pkg_env) {
                let count = count.min(64);
                let mut cur = val;
                for idx in 0..count {
                    let member = format!("{base_name}{idx}");
                    local_env.insert(member.clone(), cur);
                    states.push((cur, member));
                    cur = cur.saturating_add(1);
                }
                next_val = cur;
                continue;
            }
        }
        local_env.insert(base_name.clone(), val);
        states.push((val, base_name));
        next_val = val.saturating_add(1);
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

fn collect_param_constants(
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

fn infer_localparam_fsm_usage(
    module: &ast::ModuleDecl,
    known_signals: &HashSet<String>,
    declared_module_params: &HashMap<String, u64>,
    local_params: &HashMap<String, u64>,
    pkg_params: &HashMap<(String, String), u64>,
    fsm_map: &mut BTreeMap<String, SvWaveformEnum>,
) {
    if local_params.is_empty() && pkg_params.is_empty() {
        return;
    }
    // Track per-signal matched constant `(value, label)` pairs and whether any came from a `case`.
    let mut hits: HashMap<String, (BTreeMap<u64, String>, bool)> = HashMap::new();

    let lookup_const = |text: &str| -> Option<(u64, String)> {
        let trimmed = text.trim();
        if let Some((pkg, sym)) = trimmed.split_once("::") {
            let pkg = clean_text(pkg.trim());
            let sym = clean_text(sym.trim());
            let &val = pkg_params.get(&(pkg, sym.clone()))?;
            return Some((val, sym));
        }
        let name = clean_text(trimmed);
        if name.is_empty() || known_signals.contains(&name) {
            return None;
        }
        let &val = declared_module_params
            .get(&name)
            .or_else(|| local_params.get(&name))?;
        Some((val, name))
    };

    let mut record = |sig: &str, val: u64, label: String, from_case: bool| {
        if fsm_map.contains_key(sig) || !known_signals.contains(sig) {
            return;
        }
        if !from_case && is_generic_non_fsm_param(&label) {
            return;
        }
        let entry = hits.entry(sig.to_owned()).or_default();
        entry.0.entry(val).or_insert(label);
        entry.1 |= from_case;
    };

    // 1. Scan `case` / `casez` / `casex` statements (`case (state) S_IDLE: ...`).
    for case_stmt in module
        .syntax()
        .descendants()
        .filter_map(ast::CaseStmt::cast)
    {
        let Some(paren) = case_stmt.paren_expr() else {
            continue;
        };
        let Some(sig_name) = simple_ident_in_parens(&paren.syntax().text().to_string()) else {
            continue;
        };
        if !known_signals.contains(&sig_name) {
            continue;
        }
        for case_item in case_stmt.case_items() {
            for expr in case_item.exprs() {
                let expr_text = expr.syntax().text().to_string();
                if let Some((val, label)) = lookup_const(&expr_text) {
                    record(&sig_name, val, label, true);
                }
            }
        }
    }

    // 2. Scan comparisons (`state == S_IDLE`, `S_IDLE == state`, `state != S_RUN`) and
    //    assignments (`state <= S_NEXT`, `next_state = S_RUN`) via token stream over module body.
    let body_text = module.syntax().text().to_string();
    let sig: Vec<_> = tokenize(&body_text)
        .into_iter()
        .filter(|tok| !tok.kind.is_trivia() && tok.kind != SyntaxKind::EOF)
        .collect();
    for i in 0..sig.len() {
        match sig[i].kind {
            SyntaxKind::EQ_EQ
            | SyntaxKind::BANG_EQ
            | SyntaxKind::EQ_EQ_EQ
            | SyntaxKind::BANG_EQ_EQ => {
                let lhs = simple_ident_before(&sig, i, &body_text);
                let rhs = ident_or_pkg_after(&sig, i, &body_text);
                if let (Some(l), Some(r)) = (lhs, rhs) {
                    if known_signals.contains(&l)
                        && let Some((val, label)) = lookup_const(&r)
                    {
                        record(&l, val, label, false);
                    } else if known_signals.contains(&r)
                        && let Some((val, label)) = lookup_const(&l)
                    {
                        record(&r, val, label, false);
                    }
                }
            }
            SyntaxKind::LT_EQ | SyntaxKind::EQ => {
                // Skip `parameter`/`localparam` initializer `=` and relational `<=` inside `if (...)`
                // by ensuring the RHS is a standalone constant followed by `;`.
                if let Some(lhs) = simple_ident_before(&sig, i, &body_text)
                    && known_signals.contains(&lhs)
                    && let Some((rhs, next_idx)) = ident_or_pkg_after_with_end(&sig, i, &body_text)
                    && sig
                        .get(next_idx)
                        .is_some_and(|t| t.kind == SyntaxKind::SEMICOLON)
                    && let Some((val, label)) = lookup_const(&rhs)
                {
                    record(&lhs, val, label, false);
                }
            }
            _ => {}
        }
    }

    for (sig_name, (states_map, from_case)) in hits {
        if states_map.len() < 2 {
            continue;
        }
        // Without a `case` statement, require at least 2 distinct constants where not all values
        // are just trivial 0/1 boolean flags unless the constant names look state-like.
        if !from_case
            && states_map.len() == 2
            && states_map.contains_key(&0)
            && states_map.contains_key(&1)
            && states_map
                .values()
                .all(|label| !looks_like_state_name(label))
        {
            continue;
        }
        let states: Vec<(u64, String)> = states_map.into_iter().collect();
        fsm_map.insert(
            sig_name.clone(),
            SvWaveformEnum {
                name: format!("{sig_name} states"),
                states,
            },
        );
    }
}

fn is_generic_non_fsm_param(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "WIDTH"
            | "DEPTH"
            | "SIZE"
            | "COUNT"
            | "MAX"
            | "MIN"
            | "LEN"
            | "LENGTH"
            | "BITS"
            | "DATA_WIDTH"
            | "ADDR_WIDTH"
            | "CLK_FREQ"
            | "BAUD"
            | "DIV"
            | "N"
            | "W"
            | "M"
    )
}

fn looks_like_state_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.starts_with("S_")
        || upper.starts_with("ST_")
        || upper.starts_with("STATE_")
        || upper.contains("IDLE")
        || upper.contains("WAIT")
        || upper.contains("RUN")
        || upper.contains("DONE")
        || upper.contains("BUSY")
        || upper.contains("START")
        || upper.contains("STOP")
        || upper.contains("INIT")
}

fn simple_ident_in_parens(text: &str) -> Option<String> {
    let trimmed = text.trim().strip_prefix('(')?.strip_suffix(')')?.trim();
    let sig: Vec<_> = tokenize(trimmed)
        .into_iter()
        .filter(|tok| !tok.kind.is_trivia() && tok.kind != SyntaxKind::EOF)
        .collect();
    if sig.len() == 1 && matches!(sig[0].kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
        Some(clean_text(sig[0].text(trimmed)))
    } else {
        None
    }
}

fn simple_ident_before(
    sig: &[astli::syntax::Token],
    op_idx: usize,
    source: &str,
) -> Option<String> {
    if op_idx == 0 {
        return None;
    }
    let prev = sig[op_idx - 1];
    if !matches!(prev.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
        return None;
    }
    // Reject member/scope/indexed expressions (`a.b == C`, `a[0] == C`).
    if op_idx >= 2
        && matches!(
            sig[op_idx - 2].kind,
            SyntaxKind::DOT | SyntaxKind::COLON_COLON | SyntaxKind::R_BRACK
        )
    {
        return None;
    }
    Some(clean_text(prev.text(source)))
}

fn ident_or_pkg_after(sig: &[astli::syntax::Token], op_idx: usize, source: &str) -> Option<String> {
    ident_or_pkg_after_with_end(sig, op_idx, source).map(|(name, _)| name)
}

fn ident_or_pkg_after_with_end(
    sig: &[astli::syntax::Token],
    op_idx: usize,
    source: &str,
) -> Option<(String, usize)> {
    let first = *sig.get(op_idx + 1)?;
    if !matches!(first.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
        return None;
    }
    if sig
        .get(op_idx + 2)
        .is_some_and(|t| t.kind == SyntaxKind::COLON_COLON)
    {
        let rhs = *sig.get(op_idx + 3)?;
        if !matches!(rhs.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
            return None;
        }
        if sig.get(op_idx + 4).is_some_and(|t| {
            matches!(
                t.kind,
                SyntaxKind::DOT | SyntaxKind::L_BRACK | SyntaxKind::L_PAREN
            )
        }) {
            return None;
        }
        return Some((
            format!(
                "{}::{}",
                clean_text(first.text(source)),
                clean_text(rhs.text(source))
            ),
            op_idx + 4,
        ));
    }
    if sig.get(op_idx + 2).is_some_and(|t| {
        matches!(
            t.kind,
            SyntaxKind::DOT | SyntaxKind::L_BRACK | SyntaxKind::L_PAREN
        )
    }) {
        return None;
    }
    Some((clean_text(first.text(source)), op_idx + 2))
}

fn last_ident_token(node: &SyntaxNode) -> Option<SyntaxToken> {
    node.children_with_tokens()
        .filter_map(|el| el.into_token())
        .filter(|tok| matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT))
        .last()
}

fn type_ref_name(type_ref: &ast::TypeRef) -> Option<String> {
    let token = type_ref
        .syntax()
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| matches!(token.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT))?;
    Some(clean_ident(&token))
}

fn clean_ident(token: &SyntaxToken) -> String {
    clean_text(token.text())
}

fn clean_text(text: &str) -> String {
    let trimmed = text.trim();
    trimmed.strip_prefix('\\').unwrap_or(trimmed).to_owned()
}

// --- SystemVerilog Constant Expression Evaluator (token-based, no regex) ---

/// Evaluates a scalar SystemVerilog constant expression (`1 << 0`, `4'b0001 << 2`,
/// `IDLE | RUN`, `(1 << N) - 1`, `pkg::BASE + 1`, etc.) to a `u64`.
pub(crate) fn eval_sv_const_expr(
    expr: &str,
    env: &HashMap<String, u64>,
    pkg_env: &HashMap<(String, String), u64>,
) -> Option<u64> {
    let tokens: Vec<astli::syntax::Token> = tokenize(expr)
        .into_iter()
        .filter(|tok| !tok.kind.is_trivia() && tok.kind != SyntaxKind::EOF)
        .collect();
    if tokens.is_empty() {
        return None;
    }
    let mut parser = ConstExprParser {
        source: expr,
        tokens: &tokens,
        pos: 0,
        env,
        pkg_env,
    };
    let val = parser.parse_ternary()?;
    if parser.pos != parser.tokens.len() {
        return None;
    }
    Some(val)
}

struct ConstExprParser<'a> {
    source: &'a str,
    tokens: &'a [astli::syntax::Token],
    pos: usize,
    env: &'a HashMap<String, u64>,
    pkg_env: &'a HashMap<(String, String), u64>,
}

impl<'a> ConstExprParser<'a> {
    fn peek(&self) -> Option<SyntaxKind> {
        self.tokens.get(self.pos).map(|t| t.kind)
    }

    fn bump(&mut self) -> Option<astli::syntax::Token> {
        let tok = *self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn parse_ternary(&mut self) -> Option<u64> {
        let cond = self.parse_bitor()?;
        if self.peek() == Some(SyntaxKind::QUESTION) {
            self.bump();
            let then_v = self.parse_ternary()?;
            if self.peek() != Some(SyntaxKind::COLON) {
                return None;
            }
            self.bump();
            let else_v = self.parse_ternary()?;
            return Some(if cond != 0 { then_v } else { else_v });
        }
        Some(cond)
    }

    fn parse_bitor(&mut self) -> Option<u64> {
        let mut lhs = self.parse_bitxor()?;
        while self.peek() == Some(SyntaxKind::PIPE) {
            self.bump();
            let rhs = self.parse_bitxor()?;
            lhs |= rhs;
        }
        Some(lhs)
    }

    fn parse_bitxor(&mut self) -> Option<u64> {
        let mut lhs = self.parse_bitand()?;
        while self.peek() == Some(SyntaxKind::CARET) {
            self.bump();
            let rhs = self.parse_bitand()?;
            lhs ^= rhs;
        }
        Some(lhs)
    }

    fn parse_bitand(&mut self) -> Option<u64> {
        let mut lhs = self.parse_eq()?;
        while self.peek() == Some(SyntaxKind::AMP) {
            self.bump();
            let rhs = self.parse_eq()?;
            lhs &= rhs;
        }
        Some(lhs)
    }

    fn parse_eq(&mut self) -> Option<u64> {
        let mut lhs = self.parse_rel()?;
        loop {
            match self.peek() {
                Some(SyntaxKind::EQ_EQ | SyntaxKind::EQ_EQ_EQ) => {
                    self.bump();
                    let rhs = self.parse_rel()?;
                    lhs = u64::from(lhs == rhs);
                }
                Some(SyntaxKind::BANG_EQ | SyntaxKind::BANG_EQ_EQ) => {
                    self.bump();
                    let rhs = self.parse_rel()?;
                    lhs = u64::from(lhs != rhs);
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_rel(&mut self) -> Option<u64> {
        let mut lhs = self.parse_shift()?;
        loop {
            match self.peek() {
                Some(SyntaxKind::LT) => {
                    self.bump();
                    let rhs = self.parse_shift()?;
                    lhs = u64::from(lhs < rhs);
                }
                Some(SyntaxKind::LT_EQ) => {
                    self.bump();
                    let rhs = self.parse_shift()?;
                    lhs = u64::from(lhs <= rhs);
                }
                Some(SyntaxKind::GT) => {
                    self.bump();
                    let rhs = self.parse_shift()?;
                    lhs = u64::from(lhs > rhs);
                }
                Some(SyntaxKind::GT_EQ) => {
                    self.bump();
                    let rhs = self.parse_shift()?;
                    lhs = u64::from(lhs >= rhs);
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_shift(&mut self) -> Option<u64> {
        let mut lhs = self.parse_add()?;
        loop {
            match self.peek() {
                Some(SyntaxKind::LT_LT | SyntaxKind::LT_LT_LT) => {
                    self.bump();
                    let rhs = self.parse_add()?;
                    lhs = if rhs >= 64 {
                        0
                    } else {
                        lhs.wrapping_shl(rhs as u32)
                    };
                }
                Some(SyntaxKind::GT_GT | SyntaxKind::GT_GT_GT) => {
                    self.bump();
                    let rhs = self.parse_add()?;
                    lhs = if rhs >= 64 {
                        0
                    } else {
                        lhs.wrapping_shr(rhs as u32)
                    };
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_add(&mut self) -> Option<u64> {
        let mut lhs = self.parse_mul()?;
        loop {
            match self.peek() {
                Some(SyntaxKind::PLUS) => {
                    self.bump();
                    let rhs = self.parse_mul()?;
                    lhs = lhs.wrapping_add(rhs);
                }
                Some(SyntaxKind::MINUS) => {
                    self.bump();
                    let rhs = self.parse_mul()?;
                    lhs = lhs.wrapping_sub(rhs);
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_mul(&mut self) -> Option<u64> {
        let mut lhs = self.parse_unary()?;
        loop {
            match self.peek() {
                Some(SyntaxKind::STAR) => {
                    self.bump();
                    let rhs = self.parse_unary()?;
                    lhs = lhs.wrapping_mul(rhs);
                }
                Some(SyntaxKind::SLASH) => {
                    self.bump();
                    let rhs = self.parse_unary()?;
                    if rhs == 0 {
                        return None;
                    }
                    lhs /= rhs;
                }
                Some(SyntaxKind::PERCENT) => {
                    self.bump();
                    let rhs = self.parse_unary()?;
                    if rhs == 0 {
                        return None;
                    }
                    lhs %= rhs;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<u64> {
        match self.peek() {
            Some(SyntaxKind::PLUS) => {
                self.bump();
                self.parse_unary()
            }
            Some(SyntaxKind::MINUS) => {
                self.bump();
                Some(self.parse_unary()?.wrapping_neg())
            }
            Some(SyntaxKind::TILDE) => {
                self.bump();
                Some(!self.parse_unary()?)
            }
            Some(SyntaxKind::BANG) => {
                self.bump();
                Some(u64::from(self.parse_unary()? == 0))
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Option<u64> {
        let tok = self.bump()?;
        match tok.kind {
            SyntaxKind::L_PAREN => {
                let val = self.parse_ternary()?;
                if self.peek() != Some(SyntaxKind::R_PAREN) {
                    return None;
                }
                self.bump();
                Some(val)
            }
            SyntaxKind::INT_LITERAL
            | SyntaxKind::BASED_LITERAL
            | SyntaxKind::UNBASED_UNSIZED_LITERAL => {
                let text = tok.text(self.source);
                // Handle sized based literal tokenized as `INT_LITERAL` + `BASED_LITERAL` (`4'b0001`).
                if tok.kind == SyntaxKind::INT_LITERAL
                    && self.peek() == Some(SyntaxKind::BASED_LITERAL)
                {
                    let base_tok = self.bump()?;
                    return parse_sv_number_literal(base_tok.text(self.source));
                }
                parse_sv_number_literal(text)
            }
            SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT => {
                let name = clean_text(tok.text(self.source));
                if self.peek() == Some(SyntaxKind::COLON_COLON) {
                    self.bump();
                    let rhs = self.bump()?;
                    if !matches!(rhs.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
                        return None;
                    }
                    let sym = clean_text(rhs.text(self.source));
                    return self.pkg_env.get(&(name, sym)).copied();
                }
                self.env.get(&name).copied()
            }
            _ => None,
        }
    }
}

fn parse_sv_number_literal(raw: &str) -> Option<u64> {
    let clean: String = raw.trim().chars().filter(|&ch| ch != '_').collect();
    if clean == "'0" {
        return Some(0);
    }
    if clean == "'1" {
        // Unbased unsized `'1` fills all bits with 1 depending on context width.
        return None;
    }
    if let Some((_, rest)) = clean.split_once('\'') {
        let rest = rest
            .strip_prefix('s')
            .or_else(|| rest.strip_prefix('S'))
            .unwrap_or(rest);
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use alchitry_diagnostics::FileId;

    use super::{extract_dumpfile_path, extract_sv_waveform_index, has_dump_calls};
    use crate::SvSource;

    #[test]
    fn detects_dump_calls_and_extracts_path_ignoring_comments() {
        let commented = r#"
module tb;
    // $dumpfile("ignored.vcd");
    /* $dumpvars(0, tb); */
    initial $display("$dumpfile(\"also_ignored.vcd\")");
endmodule
"#;
        assert!(!has_dump_calls(commented));
        assert_eq!(extract_dumpfile_path(commented), None);

        let active = r#"
module tb;
    initial begin
        $dumpfile("out/my_wave.fst");
        $dumpvars(0, tb);
    end
endmodule
"#;
        assert!(has_dump_calls(active));
        assert_eq!(
            extract_dumpfile_path(active).as_deref(),
            Some("out/my_wave.fst")
        );
    }

    #[test]
    fn extracts_one_hot_enums_pkg_enums_localparam_fsms_multi_decls_and_signedness() {
        let pkg_src = SvSource {
            file: FileId(1),
            path: PathBuf::from("source/fsm_pkg.sv"),
            text: r#"
package fsm_pkg;
    typedef enum logic [3:0] {
        ST_IDLE = 4'b0001 << 0,
        ST_LOAD = 4'b0001 << 1,
        ST_EXEC = 4'b0001 << 2,
        ST_DONE = 4'b0001 << 3
    } state_t;

    typedef struct packed {
        logic valid;
        logic [7:0] data;
    } pkt_t;

    typedef logic signed [15:0] sample_t;
endpackage
"#
            .to_owned(),
        };
        let mod_src = SvSource {
            file: FileId(2),
            path: PathBuf::from("source/controller.sv"),
            text: r#"
module controller (
    input  logic               clk,
    input  logic signed [7:0]  delta,
    input  fsm_pkg::state_t    ext_st,
    output logic [7:0]         out_a, out_b
);
    import fsm_pkg::*;

    localparam logic [1:0] LP_INIT = 2'd0, LP_BUSY = 2'd1, LP_END = 2'd2;
    logic [1:0] lp_state;
    state_t cur_state, next_state;
    pkt_t cur_pkt;
    sample_t acc_s;
    logic [7:0] x, y, z;
    int loop_cnt;

    sub_mod u0 (.clk(clk)), u1 (.clk(clk));

    generate
        if (1) begin : gen_lane
            logic [3:0] lane_sig;
            worker u_work (.clk(clk));
        end
    endgenerate

    always_ff @(posedge clk) begin
        case (lp_state)
            LP_INIT: lp_state <= LP_BUSY;
            LP_BUSY: lp_state <= LP_END;
            default: lp_state <= LP_INIT;
        endcase
    end
endmodule
"#
            .to_owned(),
        };

        let infos = extract_sv_waveform_index(&[pkg_src, mod_src], &[], &[], &[]);
        let ctrl = infos
            .iter()
            .find(|m| m.name == "controller")
            .expect("controller module");

        // 1. One-hot package enum values + package-qualified table name.
        let (_, cur_enum) = ctrl
            .fsm_signals
            .iter()
            .find(|(s, _)| s == "cur_state")
            .expect("cur_state enum");
        assert_eq!(cur_enum.name, "fsm_pkg::state_t");
        assert_eq!(
            cur_enum.states,
            vec![
                (1, "ST_IDLE".to_owned()),
                (2, "ST_LOAD".to_owned()),
                (4, "ST_EXEC".to_owned()),
                (8, "ST_DONE".to_owned()),
            ]
        );
        assert!(ctrl.fsm_signals.iter().any(|(s, _)| s == "next_state"));
        assert!(ctrl.fsm_signals.iter().any(|(s, _)| s == "ext_st"));

        // 2. Localparam usage-inferred FSM states.
        let (_, lp_enum) = ctrl
            .fsm_signals
            .iter()
            .find(|(s, _)| s == "lp_state")
            .expect("lp_state localparam FSM");
        assert_eq!(
            lp_enum.states,
            vec![
                (0, "LP_INIT".to_owned()),
                (1, "LP_BUSY".to_owned()),
                (2, "LP_END".to_owned()),
            ]
        );

        // 3. Multi-var lines, typedef variables, generate-scoped signals, and multi-instances.
        let decl_names: Vec<&str> = ctrl.declarations.iter().map(|d| d.name.as_str()).collect();
        for expected in [
            "clk",
            "delta",
            "ext_st",
            "out_a",
            "out_b",
            "cur_state",
            "next_state",
            "cur_pkt",
            "acc_s",
            "x",
            "y",
            "z",
            "loop_cnt",
            "gen_lane.lane_sig",
        ] {
            assert!(
                decl_names.contains(&expected),
                "missing decl {expected:?} in {decl_names:?}"
            );
        }

        assert!(
            ctrl.instances
                .iter()
                .any(|i| i.instance_name == "u0" && i.module_name == "sub_mod")
        );
        assert!(
            ctrl.instances
                .iter()
                .any(|i| i.instance_name == "u1" && i.module_name == "sub_mod")
        );
        assert!(ctrl.instances.iter().any(|i| {
            i.instance_name == "u_work"
                && i.module_name == "worker"
                && i.gen_prefix == vec!["gen_lane".to_owned()]
        }));

        // 4. Signedness for explicit `signed`, signed typedef (`sample_t`), and `int`.
        for expected_signed in ["delta", "acc_s", "loop_cnt"] {
            assert!(
                ctrl.signed_signals.iter().any(|s| s == expected_signed),
                "expected {expected_signed:?} in signed_signals: {:?}",
                ctrl.signed_signals
            );
        }
        assert!(!ctrl.signed_signals.iter().any(|s| s == "x"));
    }

    #[test]
    fn isolates_generate_block_signedness_and_enums_and_preserves_shadowed_pkg_params() {
        let src = r#"
localparam int WIDTH = 4;

package my_pkg;
    localparam int WIDTH = 8;
    typedef enum logic [3:0] {
        P_ZERO = 0,
        P_VAL  = WIDTH
    } pkg_mode_t;
endpackage

module gen_iso (
    input logic clk
);
    logic [7:0] tmp;
    my_pkg::pkg_mode_t mode;

    generate
        if (1) begin : gen_a
            logic signed [7:0] tmp;
            typedef enum logic [1:0] { GA_0, GA_1 } ga_t;
            ga_t st;
        end
        if (1) begin : gen_b
            logic [7:0] tmp;
            logic [1:0] st;
        end
    endgenerate
endmodule
"#;
        let modules = extract_sv_waveform_index(
            &[SvSource {
                file: FileId(1),
                path: PathBuf::from("gen_iso.sv"),
                text: src.to_owned(),
            }],
            &[],
            &[],
            &[],
        );
        let m = modules.iter().find(|m| m.name == "gen_iso").unwrap();

        // Package parameter `my_pkg::WIDTH` shadowing global `WIDTH` resolves to 8.
        let (_, mode_enum) = m
            .fsm_signals
            .iter()
            .find(|(s, _)| s == "mode")
            .expect("pkg_mode_t enum");
        assert_eq!(
            mode_enum.states,
            vec![(0, "P_ZERO".to_owned()), (8, "P_VAL".to_owned())]
        );

        // `gen_a.tmp` is signed, while `gen_b.tmp` and module-scope `tmp` remain unsigned!
        assert!(m.signed_signals.iter().any(|s| s == "gen_a.tmp"));
        assert!(!m.signed_signals.iter().any(|s| s == "gen_b.tmp"));
        assert!(!m.signed_signals.iter().any(|s| s == "tmp"));

        // `gen_a.st` has its enum table, without leaking onto bare `st` or `gen_b.st`!
        assert!(m.fsm_signals.iter().any(|(s, _)| s == "gen_a.st"));
        assert!(!m.fsm_signals.iter().any(|(s, _)| s == "gen_b.st"));
        assert!(!m.fsm_signals.iter().any(|(s, _)| s == "st"));
    }

    #[test]
    fn packed_struct_member_and_dimension_casts_do_not_override_outer_signedness() {
        let src = r#"
package p_sign;
    typedef logic signed [7:0] psigned_t;
endpackage

module struct_sign #(parameter int W = 8) (
    input logic clk
);
    typedef logic signed [7:0] signed_t;
    typedef enum logic [1:0] { ST_A = 2'd0, ST_B = 2'd1 } state_t;

    typedef struct packed {
        int count;
        logic signed [7:0] x;
    } unsigned_pkt_t;

    typedef struct packed signed {
        int unsigned u;
        logic [7:0] a;
    } signed_pkt_t;

    typedef struct packed {
        enum logic [1:0] { E_A = 2'd0, E_B = 2'd1 } st;
        logic [5:0] d;
    } inline_enum_struct_t;

    unsigned_pkt_t u_pkt;
    signed_pkt_t s_pkt;
    inline_enum_struct_t s_inline_enum;
    struct packed { signed_t x; logic [7:0] y; } inline_signed_member;
    struct packed { p_sign::psigned_t x; logic [7:0] y; } inline_pkg_signed_member;
    struct packed { state_t st; logic [5:0] d; } inline_enum_typedef_member;
    logic [int'(W)-1:0] u_vec;
    logic signed [int'(W)-1:0] s_vec;
    state_t real_state;
endmodule
"#;
        let modules = extract_sv_waveform_index(
            &[SvSource {
                file: FileId(1),
                path: PathBuf::from("struct_sign.sv"),
                text: src.to_owned(),
            }],
            &[],
            &[],
            &[],
        );
        let m = modules.iter().find(|m| m.name == "struct_sign").unwrap();
        assert!(
            !m.signed_signals.iter().any(|s| s == "u_pkt"),
            "struct packed with signed members is unsigned unless `struct packed signed`"
        );
        assert!(
            m.signed_signals.iter().any(|s| s == "s_pkt"),
            "struct packed signed must remain signed even with unsigned members"
        );
        assert!(
            !m.signed_signals.iter().any(|s| s == "inline_signed_member"),
            "inline struct packed with signed typedef member must remain unsigned"
        );
        assert!(
            !m.signed_signals
                .iter()
                .any(|s| s == "inline_pkg_signed_member"),
            "inline struct packed with pkg signed typedef member must remain unsigned"
        );
        assert!(
            !m.signed_signals.iter().any(|s| s == "u_vec"),
            "logic [int'(W)-1:0] must remain unsigned"
        );
        assert!(
            m.signed_signals.iter().any(|s| s == "s_vec"),
            "logic signed [int'(W)-1:0] must remain signed"
        );
        assert!(
            !m.fsm_signals.iter().any(|(s, _)| s == "s_inline_enum"),
            "struct containing an inline enum member must not be registered as an enum"
        );
        assert!(
            !m.fsm_signals
                .iter()
                .any(|(s, _)| s == "inline_enum_typedef_member"),
            "inline struct containing an enum typedef member must not inherit the enum table"
        );
        assert!(
            m.fsm_signals.iter().any(|(s, _)| s == "real_state"),
            "actual enum variable `real_state` must still have its enum table"
        );
    }
}
