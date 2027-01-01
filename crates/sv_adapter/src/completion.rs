use std::borrow::Cow;
use std::collections::{HashMap, HashSet, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use astli::{
    parse::SyntaxTree,
    syntax::{SyntaxElement, SyntaxKind, SyntaxNode, Token, tokenize},
};
use text_size::TextSize;

use crate::{SvDirection, SvModule, SvSource};

/// Semantic category for a SystemVerilog completion suggestion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvCompletionKind {
    Keyword,
    Module,
    Interface,
    Package,
    Port,
    Param,
    Signal,
    Constant,
    Typedef,
    Struct,
    Enum,
    EnumMember,
    Field,
    Function,
    Instance,
    Macro,
    Attribute,
    Directive,
}

/// A single context-aware SystemVerilog completion item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvCompletionItem {
    pub label: String,
    pub kind: SvCompletionKind,
    pub detail: Option<String>,
    pub insert_text: Option<String>,
}

/// External (e.g. Lucid) module signature exposed to SV completion for `.port(` and `#(`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvExternalModuleCompletion {
    pub name: String,
    /// `(param_name, optional default summary)`
    pub params: Vec<(String, Option<String>)>,
    /// `(port_name, direction_label, optional width summary)`
    pub ports: Vec<(String, String, Option<String>)>,
}

/// Inputs required to compute context- and scope-aware SystemVerilog completions.
pub struct SvCompletionContext<'a> {
    pub file: FileId,
    pub text: &'a str,
    pub offset: usize,
    pub sources: &'a [SvSource],
    pub headers: &'a [SvSource],
    pub extra_sources: &'a [SvSource],
    pub defines: &'a [(String, String)],
    pub modules: &'a [SvModule],
    pub external_modules: &'a [SvExternalModuleCompletion],
    pub primitive_modules: &'a [String],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SyntacticContext {
    TopLevel,
    HeaderTopLevel,
    PortOrParamHeader,
    ModuleBody,
    ModuleStmtStart,
    Procedural,
    PackageBody,
    InterfaceBody,
}

/// `(field_name, field_type_name, field_array_dims)` for struct/union member completions.
type StructField = (String, String, usize);

#[derive(Clone, Debug)]
struct LocalEntry {
    name: String,
    kind: SvCompletionKind,
    detail: Option<String>,
    /// Resolved or syntactic type name (e.g. `pkt_t`, `pkg::pkt_t`, `bus_if`, `bus_if.master`)
    /// or module name for instances, used to power `<expr>.` completions.
    type_name: Option<String>,
    /// Inline struct/union fields if declared anonymously (e.g. `struct packed { ... } pkt;`).
    inline_fields: Vec<StructField>,
    /// Number of packed + unpacked array dimensions on this declaration (excluding builtin scalar vectors).
    array_dims: usize,
}

#[derive(Clone, Debug, Default)]
struct WorkspaceSvIndex {
    packages: HashMap<String, Vec<LocalEntry>>,
    interfaces: HashMap<String, InterfaceInfo>,
    typedef_fields: HashMap<String, Vec<StructField>>,
    typedef_aliases: HashMap<String, String>,
    macros: Vec<(String, Option<String>)>,
    global_typedefs: Vec<LocalEntry>,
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
    merged: WorkspaceSvIndex,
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

    fn matches_file(&self, file: FileId, text: &str) -> bool {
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

#[derive(Clone, Debug, Default)]
struct InterfaceInfo {
    params: Vec<(String, Option<String>)>,
    members: Vec<LocalEntry>,
    modports: HashMap<String, Vec<String>>,
}

/// Computes context- and scope-aware SystemVerilog completions at `ctx.offset`.
pub fn sv_completions(ctx: &SvCompletionContext<'_>) -> Vec<SvCompletionItem> {
    sv_completions_with_index(ctx, None)
}

/// Like [`sv_completions`], reusing a cached [`SvCompletionIndex`] when available so
/// unchanged workspace files are not re-lexed or re-parsed on every completion request.
pub fn sv_completions_with_index(
    ctx: &SvCompletionContext<'_>,
    cached_index: Option<&SvCompletionIndex>,
) -> Vec<SvCompletionItem> {
    let cursor = floor_char_boundary(ctx.text, ctx.offset);
    let tokens = tokenize(ctx.text);

    // 1. Suppress completions inside comments and string literals (including unclosed ones).
    if cursor_in_comment_or_string(ctx.text, &tokens, cursor) {
        return Vec::new();
    }

    // Extract current identifier / `$system` / `` `macro `` prefix ending at `cursor`.
    let (prefix_start, prefix) = extract_prefix(ctx.text, cursor);

    // Tokens strictly before `prefix_start` (ignoring trivia).
    let sig_before: Vec<Token> = tokens
        .iter()
        .copied()
        .filter(|tok| {
            !tok.kind.is_trivia()
                && tok.kind != SyntaxKind::EOF
                && (tok.end as usize) <= prefix_start
        })
        .collect();

    // 2. Attribute context `(* ... *)`.
    if is_attribute_name_context(&sig_before) {
        return filter_and_sort(attribute_completions(), prefix);
    }

    let get_index = || -> Cow<'_, WorkspaceSvIndex> {
        if let Some(cached) = cached_index
            && cached.matches_file(ctx.file, ctx.text)
        {
            Cow::Borrowed(&cached.merged)
        } else {
            Cow::Owned(build_workspace_index(ctx))
        }
    };

    // 3. Preprocessor directive / macro context (`` ` `` or bare macro after `` `ifdef ``/`` `undef ``).
    if prefix.starts_with('`') {
        let index = get_index();
        let mut items = directive_completions();
        push_macro_completions(&mut items, &index.macros, ctx.defines, true);
        return filter_and_sort(items, prefix);
    }
    if is_macro_name_directive_context(&sig_before, ctx.text) {
        let index = get_index();
        let mut items = Vec::new();
        push_macro_completions(&mut items, &index.macros, ctx.defines, false);
        return filter_and_sort(items, prefix);
    }

    // 4. System task / function context `$`.
    if prefix.starts_with('$') {
        return filter_and_sort(system_function_completions(), prefix);
    }

    // 5. Package scope resolution `<pkg>::[prefix]`.
    if let Some(pkg_name) = package_scope_before(&sig_before, ctx.text) {
        let index = get_index();
        if let Some(members) = index.packages.get(pkg_name) {
            let items: Vec<SvCompletionItem> = members
                .iter()
                .map(|entry| SvCompletionItem {
                    label: entry.name.clone(),
                    kind: entry.kind,
                    detail: entry.detail.clone(),
                    insert_text: None,
                })
                .collect();
            return filter_and_sort(items, prefix);
        }
        return Vec::new();
    }

    // 6. Named parameter override `#(...)` or named port connection `mod inst (...)`.
    let index = get_index();
    if let Some(conn_ctx) =
        detect_connection_list_context(&tokens, ctx.text, prefix_start, ctx, &index)
    {
        match conn_ctx {
            ConnectionContext::Param {
                target_module,
                already_used,
                dot_typed,
            } => {
                let mut items = param_connection_completions(
                    ctx,
                    &index,
                    &target_module,
                    &already_used,
                    dot_typed,
                );
                if !dot_typed && !prefix.is_empty() {
                    let scope = collect_enclosing_scope(ctx.text, cursor);
                    push_expression_scope_completions(&mut items, &scope, &index);
                }
                return filter_and_sort(items, prefix);
            }
            ConnectionContext::Port {
                target_module,
                already_used,
                dot_typed,
            } => {
                let mut items = port_connection_completions(
                    ctx,
                    &index,
                    &target_module,
                    &already_used,
                    dot_typed,
                );
                if !dot_typed && !prefix.is_empty() {
                    let scope = collect_enclosing_scope(ctx.text, cursor);
                    push_expression_scope_completions(&mut items, &scope, &index);
                }
                return filter_and_sort(items, prefix);
            }
        }
    }

    // 7. Member access `<expr>.[prefix]` (struct/union fields, interface members/modports, instance ports).
    if let Some(chain) = member_access_chain(&sig_before, ctx.text) {
        let scope = collect_enclosing_scope(ctx.text, cursor);
        let items = resolve_member_completions(&chain, &scope, ctx, &index);
        return filter_and_sort(items, prefix);
    }

    // Empty prefix in general context does not pop up an unsolicited list.
    if prefix.is_empty() {
        return Vec::new();
    }

    // 8. General scope- and syntactic-context-aware completions.
    let mut syn_ctx = classify_syntactic_context(&sig_before, ctx.text);
    if syn_ctx == SyntacticContext::TopLevel && ctx.headers.iter().any(|h| h.file == ctx.file) {
        syn_ctx = SyntacticContext::HeaderTopLevel;
    }
    let scope = collect_enclosing_scope(ctx.text, cursor);

    let mut items = Vec::new();

    // Local symbols strictly within the enclosing scope.
    for entry in &scope.locals {
        items.push(SvCompletionItem {
            label: entry.name.clone(),
            kind: entry.kind,
            detail: entry.detail.clone(),
            insert_text: None,
        });
    }

    // Imported package symbols in scope (`import pkg::*;` or `import pkg::sym;`).
    for (pkg, specific) in &scope.imports {
        if let Some(members) = index.packages.get(pkg) {
            for entry in members {
                if specific.as_deref().is_none_or(|sym| sym == entry.name) {
                    items.push(SvCompletionItem {
                        label: entry.name.clone(),
                        kind: entry.kind,
                        detail: Some(
                            entry
                                .detail
                                .as_deref()
                                .map(|d| format!("{d} (from {pkg})"))
                                .unwrap_or_else(|| format!("from {pkg}")),
                        ),
                        insert_text: None,
                    });
                }
            }
        }
    }

    // File-level / global typedefs (e.g. from headers or compilation unit scope).
    for entry in &index.global_typedefs {
        items.push(SvCompletionItem {
            label: entry.name.clone(),
            kind: entry.kind,
            detail: entry.detail.clone(),
            insert_text: None,
        });
    }

    // Workspace packages (available for `pkg::` in any context).
    for pkg_name in index.packages.keys() {
        items.push(SvCompletionItem {
            label: pkg_name.clone(),
            kind: SvCompletionKind::Package,
            detail: Some("Package".to_owned()),
            insert_text: None,
        });
    }

    // Workspace interfaces (available in port headers, module bodies, top-level).
    if matches!(
        syn_ctx,
        SyntacticContext::TopLevel
            | SyntacticContext::HeaderTopLevel
            | SyntacticContext::PortOrParamHeader
            | SyntacticContext::ModuleBody
            | SyntacticContext::ModuleStmtStart
    ) {
        for iface_name in index.interfaces.keys() {
            items.push(SvCompletionItem {
                label: iface_name.clone(),
                kind: SvCompletionKind::Interface,
                detail: Some("Interface".to_owned()),
                insert_text: None,
            });
        }
    }

    // SV & Lucid modules (instantiation / module body / top-level).
    if matches!(
        syn_ctx,
        SyntacticContext::ModuleBody
            | SyntacticContext::ModuleStmtStart
            | SyntacticContext::TopLevel
            | SyntacticContext::HeaderTopLevel
    ) {
        for module in ctx.modules {
            items.push(SvCompletionItem {
                label: module.name.clone(),
                kind: SvCompletionKind::Module,
                detail: Some("Module".to_owned()),
                insert_text: None,
            });
        }
        for ext in ctx.external_modules {
            items.push(SvCompletionItem {
                label: ext.name.clone(),
                kind: SvCompletionKind::Module,
                detail: Some("Lucid module".to_owned()),
                insert_text: None,
            });
        }
    }

    // Restrict FPGA primitive modules strictly to instantiation-statement-start positions
    // inside a module body so they never pollute expressions, ports, or procedural blocks.
    if syn_ctx == SyntacticContext::ModuleStmtStart {
        for prim in ctx.primitive_modules {
            items.push(SvCompletionItem {
                label: prim.clone(),
                kind: SvCompletionKind::Module,
                detail: Some("FPGA primitive".to_owned()),
                insert_text: None,
            });
        }
    }

    // Syntactic-context-filtered SV-2017/2023 keywords.
    for kw in keywords_for_context(syn_ctx) {
        items.push(SvCompletionItem {
            label: (*kw).to_owned(),
            kind: SvCompletionKind::Keyword,
            detail: Some("Keyword".to_owned()),
            insert_text: None,
        });
    }

    filter_and_sort(items, prefix)
}

fn cursor_in_comment_or_string(text: &str, tokens: &[Token], cursor: usize) -> bool {
    for tok in tokens {
        let start = tok.start as usize;
        let end = tok.end as usize;
        match tok.kind {
            SyntaxKind::LINE_COMMENT => {
                if cursor > start && cursor <= end {
                    return true;
                }
            }
            SyntaxKind::BLOCK_COMMENT | SyntaxKind::STRING_LITERAL | SyntaxKind::ENVELOPE => {
                if cursor > start && cursor < end {
                    return true;
                }
            }
            SyntaxKind::LEX_ERROR => {
                let slice = &text[start..end];
                if (slice.starts_with("/*") || slice.starts_with('"'))
                    && cursor > start
                    && cursor <= end
                {
                    return true;
                }
            }
            _ => {}
        }
        if start > cursor {
            break;
        }
    }
    false
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn extract_prefix(text: &str, cursor: usize) -> (usize, &str) {
    let cursor = floor_char_boundary(text, cursor);
    let before = &text[..cursor];
    let mut start = before
        .char_indices()
        .rev()
        .take_while(|(_, ch)| ch.is_alphanumeric() || matches!(ch, '_' | '$'))
        .last()
        .map(|(idx, _)| idx)
        .unwrap_or(before.len());
    // Include a leading `` ` `` trigger character in the prefix.
    if start > 0 && before.as_bytes()[start - 1] == b'`' {
        start -= 1;
    }
    (start, &before[start..])
}

fn is_attribute_name_context(sig_before: &[Token]) -> bool {
    // Walk backwards to find an unclosed `(*` before any `*)`, `;`, or unit end.
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut i = sig_before.len();
    while i > 0 {
        i -= 1;
        let tok = sig_before[i];
        match tok.kind {
            SyntaxKind::STAR
                if i > 0 && paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 =>
            {
                let prev = sig_before[i - 1];
                if prev.kind == SyntaxKind::L_PAREN && prev.end == tok.start {
                    // Reject `@(*`.
                    let before_open = i.checked_sub(2).map(|k| sig_before[k].kind);
                    if before_open == Some(SyntaxKind::AT) {
                        return false;
                    }
                    // Attribute name position is right after `(*`, or right after a
                    // top-level `,` inside the attribute block.
                    if i + 1 == sig_before.len() {
                        return true;
                    }
                    if sig_before.last().map(|t| t.kind) != Some(SyntaxKind::COMMA) {
                        return false;
                    }
                    let mut p = 0usize;
                    let mut b = 0usize;
                    let mut c = 0usize;
                    for inner in &sig_before[(i + 1)..sig_before.len() - 1] {
                        match inner.kind {
                            SyntaxKind::L_PAREN => p += 1,
                            SyntaxKind::R_PAREN => p = p.saturating_sub(1),
                            SyntaxKind::L_BRACK => b += 1,
                            SyntaxKind::R_BRACK => b = b.saturating_sub(1),
                            SyntaxKind::L_BRACE => c += 1,
                            SyntaxKind::R_BRACE => c = c.saturating_sub(1),
                            _ => {}
                        }
                    }
                    return p == 0 && b == 0 && c == 0;
                }
            }
            SyntaxKind::R_PAREN if i > 0 => {
                let prev = sig_before[i - 1];
                if prev.kind == SyntaxKind::STAR && prev.end == tok.start {
                    return false;
                }
                paren_depth += 1;
            }
            SyntaxKind::L_PAREN => {
                paren_depth = paren_depth.saturating_sub(1);
            }
            SyntaxKind::R_BRACK => bracket_depth += 1,
            SyntaxKind::L_BRACK => bracket_depth = bracket_depth.saturating_sub(1),
            SyntaxKind::R_BRACE => brace_depth += 1,
            SyntaxKind::L_BRACE => brace_depth = brace_depth.saturating_sub(1),
            SyntaxKind::SEMICOLON
            | SyntaxKind::ENDMODULE_KW
            | SyntaxKind::ENDINTERFACE_KW
            | SyntaxKind::ENDPACKAGE_KW => return false,
            _ => {}
        }
    }
    false
}

fn package_scope_before<'a>(sig_before: &[Token], text: &'a str) -> Option<&'a str> {
    if sig_before.len() < 2 {
        return None;
    }
    let last = sig_before[sig_before.len() - 1];
    let prev = sig_before[sig_before.len() - 2];
    if last.kind == SyntaxKind::COLON_COLON
        && matches!(prev.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
    {
        Some(prev.text(text).trim())
    } else {
        None
    }
}

enum ConnectionContext {
    Param {
        target_module: String,
        already_used: HashSet<String>,
        dot_typed: bool,
    },
    Port {
        target_module: String,
        already_used: HashSet<String>,
        dot_typed: bool,
    },
}

fn detect_connection_list_context(
    tokens: &[Token],
    text: &str,
    prefix_start: usize,
    ctx: &SvCompletionContext<'_>,
    index: &WorkspaceSvIndex,
) -> Option<ConnectionContext> {
    let sig: Vec<Token> = tokens
        .iter()
        .copied()
        .filter(|t| !t.kind.is_trivia() && t.kind != SyntaxKind::EOF)
        .collect();

    // Find index of first significant token at or after `prefix_start`.
    let cursor_sig_idx = sig.partition_point(|t| (t.end as usize) <= prefix_start);

    // Find the innermost unmatched `(` before `cursor_sig_idx`.
    let mut depth = 0usize;
    let mut open_idx = None;
    for idx in (0..cursor_sig_idx).rev() {
        match sig[idx].kind {
            SyntaxKind::R_PAREN => depth += 1,
            SyntaxKind::L_PAREN => {
                if depth == 0 {
                    open_idx = Some(idx);
                    break;
                }
                depth -= 1;
            }
            SyntaxKind::SEMICOLON | SyntaxKind::BEGIN_KW | SyntaxKind::END_KW => break,
            _ => {}
        }
    }
    let open_idx = open_idx?;

    // Determine whether we are at formal-name position inside this `(...)`:
    // right after `(`, `,`, or `.` (at depth 0 inside this `(...)`).
    let prev_tok = cursor_sig_idx.checked_sub(1).map(|i| sig[i]);
    let (dot_typed, at_entry_start) = match prev_tok.map(|t| t.kind) {
        Some(SyntaxKind::DOT) => {
            // Confirm the token right before `.` is `(` or `,` (NOT an expression like `foo.`).
            let before_dot = cursor_sig_idx.checked_sub(2).map(|i| sig[i].kind);
            if matches!(before_dot, Some(SyntaxKind::L_PAREN | SyntaxKind::COMMA)) {
                (true, true)
            } else {
                return None;
            }
        }
        Some(SyntaxKind::L_PAREN | SyntaxKind::COMMA) => (false, true),
        _ => (false, false),
    };
    if !at_entry_start {
        return None;
    }

    // Collect already-used `.name(...)` formals inside this paren list, excluding the active token.
    let already_used = collect_named_formals_in_parens(&sig, text, open_idx, prefix_start);

    // Case A: `#(` parameter override list -> `<mod_name> #(` (not a `module`/`interface` header!).
    if open_idx >= 2 && sig[open_idx - 1].kind == SyntaxKind::HASH {
        let mod_tok = sig[open_idx - 2];
        if !matches!(mod_tok.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
            return None;
        }
        // Reject module/interface/class/program declarations (`module foo #(`).
        if open_idx >= 3
            && matches!(
                sig[open_idx - 3].kind,
                SyntaxKind::MODULE_KW
                    | SyntaxKind::MACROMODULE_KW
                    | SyntaxKind::INTERFACE_KW
                    | SyntaxKind::CLASS_KW
                    | SyntaxKind::PROGRAM_KW
                    | SyntaxKind::AUTOMATIC_KW
                    | SyntaxKind::STATIC_KW
            )
        {
            return None;
        }
        let target_module = mod_tok.text(text).trim().to_owned();
        if is_known_instantiable(&target_module, ctx, index) {
            return Some(ConnectionContext::Param {
                target_module,
                already_used,
                dot_typed,
            });
        }
        return None;
    }

    // Case B: `<mod_name> [#(...)] <inst_name> [[...]] (` port connection list.
    let mut scan = open_idx;
    // Skip optional instance array dimensions `[...]` before `(`.
    while scan > 0 && sig[scan - 1].kind == SyntaxKind::R_BRACK {
        let mut bdepth = 1usize;
        scan -= 1;
        while scan > 0 && bdepth > 0 {
            scan -= 1;
            match sig[scan].kind {
                SyntaxKind::R_BRACK => bdepth += 1,
                SyntaxKind::L_BRACK => bdepth -= 1,
                _ => {}
            }
        }
    }
    // Must have an instance name IDENT immediately before `(`.
    if scan == 0
        || !matches!(
            sig[scan - 1].kind,
            SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT
        )
    {
        return None;
    }
    scan -= 1;

    // Skip optional `#(...)` parameter override list before instance name.
    if scan > 0 && sig[scan - 1].kind == SyntaxKind::R_PAREN {
        let mut pdepth = 1usize;
        scan -= 1;
        while scan > 0 && pdepth > 0 {
            scan -= 1;
            match sig[scan].kind {
                SyntaxKind::R_PAREN => pdepth += 1,
                SyntaxKind::L_PAREN => pdepth -= 1,
                _ => {}
            }
        }
        if scan > 0 && sig[scan - 1].kind == SyntaxKind::HASH {
            scan -= 1;
        } else {
            return None;
        }
    }

    // Must have a module/interface type name IDENT before that.
    if scan == 0
        || !matches!(
            sig[scan - 1].kind,
            SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT
        )
    {
        return None;
    }
    let target_module = sig[scan - 1].text(text).trim().to_owned();
    if is_known_instantiable(&target_module, ctx, index) {
        return Some(ConnectionContext::Port {
            target_module,
            already_used,
            dot_typed,
        });
    }
    None
}

fn collect_named_formals_in_parens(
    sig: &[Token],
    text: &str,
    open_idx: usize,
    prefix_start: usize,
) -> HashSet<String> {
    let mut used = HashSet::new();
    let mut depth = 0usize;
    let mut i = open_idx + 1;
    while i < sig.len() {
        match sig[i].kind {
            SyntaxKind::L_PAREN => depth += 1,
            SyntaxKind::R_PAREN => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            SyntaxKind::DOT if depth == 0 => {
                if let Some(name_tok) = sig.get(i + 1)
                    && matches!(name_tok.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
                {
                    let tok_start = name_tok.start as usize;
                    let tok_end = name_tok.end as usize;
                    if tok_start <= prefix_start && prefix_start <= tok_end {
                        i += 1;
                        continue;
                    }
                    // Only count as already connected if followed by `(` or `,` or `)` (not the incomplete prefix being typed).
                    if let Some(after) = sig.get(i + 2)
                        && matches!(
                            after.kind,
                            SyntaxKind::L_PAREN | SyntaxKind::COMMA | SyntaxKind::R_PAREN
                        )
                    {
                        used.insert(name_tok.text(text).trim().to_owned());
                    }
                }
            }
            SyntaxKind::SEMICOLON if depth == 0 => break,
            _ => {}
        }
        i += 1;
    }
    used
}

fn is_known_instantiable(
    name: &str,
    ctx: &SvCompletionContext<'_>,
    index: &WorkspaceSvIndex,
) -> bool {
    ctx.modules.iter().any(|m| m.name == name)
        || ctx.external_modules.iter().any(|m| m.name == name)
        || index.interfaces.contains_key(name)
}

fn param_connection_completions(
    ctx: &SvCompletionContext<'_>,
    index: &WorkspaceSvIndex,
    target_module: &str,
    already_used: &HashSet<String>,
    dot_typed: bool,
) -> Vec<SvCompletionItem> {
    let mut items = Vec::new();
    if let Some(module) = ctx.modules.iter().find(|m| m.name == target_module) {
        for param in module.params.iter().filter(|p| !p.local) {
            if already_used.contains(&param.name) {
                continue;
            }
            let detail = if param.is_type {
                "type parameter".to_owned()
            } else if param.has_default {
                "parameter (has default)".to_owned()
            } else {
                "required parameter".to_owned()
            };
            items.push(make_connection_item(
                &param.name,
                SvCompletionKind::Param,
                detail,
                dot_typed,
            ));
        }
    } else if let Some(ext) = ctx
        .external_modules
        .iter()
        .find(|m| m.name == target_module)
    {
        for (name, default) in &ext.params {
            if already_used.contains(name) {
                continue;
            }
            let detail = default
                .as_deref()
                .map(|d| format!("parameter = {d}"))
                .unwrap_or_else(|| "parameter".to_owned());
            items.push(make_connection_item(
                name,
                SvCompletionKind::Param,
                detail,
                dot_typed,
            ));
        }
    } else if let Some(iface) = index.interfaces.get(target_module) {
        for (name, default) in &iface.params {
            if already_used.contains(name) {
                continue;
            }
            let detail = default
                .as_deref()
                .map(|d| format!("parameter = {d}"))
                .unwrap_or_else(|| "interface parameter".to_owned());
            items.push(make_connection_item(
                name,
                SvCompletionKind::Param,
                detail,
                dot_typed,
            ));
        }
    }
    items
}

fn port_connection_completions(
    ctx: &SvCompletionContext<'_>,
    index: &WorkspaceSvIndex,
    target_module: &str,
    already_used: &HashSet<String>,
    dot_typed: bool,
) -> Vec<SvCompletionItem> {
    let mut items = Vec::new();
    if let Some(module) = ctx.modules.iter().find(|m| m.name == target_module) {
        for port in &module.ports {
            if already_used.contains(&port.name) {
                continue;
            }
            let dir = match port.direction {
                SvDirection::Input => "input",
                SvDirection::Output => "output",
                SvDirection::InOut => "inout",
                SvDirection::Ref => "ref",
                SvDirection::Unspecified => "port",
            };
            let dims = port.packed_ranges.join("") + &port.unpacked_ranges.join("");
            let detail = if dims.is_empty() {
                dir.to_owned()
            } else {
                format!("{dir} {dims}")
            };
            items.push(make_connection_item(
                &port.name,
                SvCompletionKind::Port,
                detail,
                dot_typed,
            ));
        }
        for iface in &module.interface_ports {
            if already_used.contains(&iface.name) {
                continue;
            }
            let detail = match &iface.modport {
                Some(mp) => format!("{}.{mp}", iface.interface_name),
                None => iface.interface_name.clone(),
            };
            items.push(make_connection_item(
                &iface.name,
                SvCompletionKind::Port,
                detail,
                dot_typed,
            ));
        }
    } else if let Some(ext) = ctx
        .external_modules
        .iter()
        .find(|m| m.name == target_module)
    {
        for (name, dir, width) in &ext.ports {
            if already_used.contains(name) {
                continue;
            }
            let detail = match width {
                Some(w) if !w.is_empty() => format!("{dir} {w}"),
                _ => dir.clone(),
            };
            items.push(make_connection_item(
                name,
                SvCompletionKind::Port,
                detail,
                dot_typed,
            ));
        }
    } else if let Some(iface) = index.interfaces.get(target_module) {
        for member in &iface.members {
            if already_used.contains(&member.name) {
                continue;
            }
            items.push(make_connection_item(
                &member.name,
                SvCompletionKind::Port,
                member
                    .detail
                    .clone()
                    .unwrap_or_else(|| "interface port".to_owned()),
                dot_typed,
            ));
        }
    }
    items
}

fn make_connection_item(
    name: &str,
    kind: SvCompletionKind,
    detail: String,
    dot_typed: bool,
) -> SvCompletionItem {
    if dot_typed {
        SvCompletionItem {
            label: name.to_owned(),
            kind,
            detail: Some(detail),
            insert_text: Some(format!("{name}()")),
        }
    } else {
        SvCompletionItem {
            label: format!(".{name}"),
            kind,
            detail: Some(detail),
            insert_text: Some(format!(".{name}()")),
        }
    }
}

fn is_macro_name_directive_context(sig_before: &[Token], text: &str) -> bool {
    sig_before.last().is_some_and(|tok| {
        tok.kind == SyntaxKind::TICK_IDENT
            && matches!(tok.text(text), "`ifdef" | "`ifndef" | "`elsif" | "`undef")
    })
}

fn push_macro_completions(
    items: &mut Vec<SvCompletionItem>,
    macros: &[(String, Option<String>)],
    defines: &[(String, String)],
    with_backtick: bool,
) {
    for (macro_name, detail) in macros {
        let label = if with_backtick {
            format!("`{macro_name}")
        } else {
            macro_name.clone()
        };
        items.push(SvCompletionItem {
            label,
            kind: SvCompletionKind::Macro,
            detail: detail.clone(),
            insert_text: None,
        });
    }
    for (name, val) in defines {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            let detail = if val.is_empty() {
                Some("Project define".to_owned())
            } else {
                Some(format!("define = {val}"))
            };
            let label = if with_backtick {
                format!("`{trimmed}")
            } else {
                trimmed.to_owned()
            };
            items.push(SvCompletionItem {
                label,
                kind: SvCompletionKind::Macro,
                detail,
                insert_text: None,
            });
        }
    }
}

fn push_expression_scope_completions(
    items: &mut Vec<SvCompletionItem>,
    scope: &EnclosingScope,
    index: &WorkspaceSvIndex,
) {
    for entry in &scope.locals {
        items.push(SvCompletionItem {
            label: entry.name.clone(),
            kind: entry.kind,
            detail: entry.detail.clone(),
            insert_text: None,
        });
    }
    for (pkg, specific) in &scope.imports {
        if let Some(members) = index.packages.get(pkg) {
            for entry in members {
                if specific.as_deref().is_none_or(|sym| sym == entry.name) {
                    items.push(SvCompletionItem {
                        label: entry.name.clone(),
                        kind: entry.kind,
                        detail: Some(
                            entry
                                .detail
                                .as_deref()
                                .map(|d| format!("{d} (from {pkg})"))
                                .unwrap_or_else(|| format!("from {pkg}")),
                        ),
                        insert_text: None,
                    });
                }
            }
        }
    }
    for entry in &index.global_typedefs {
        items.push(SvCompletionItem {
            label: entry.name.clone(),
            kind: entry.kind,
            detail: entry.detail.clone(),
            insert_text: None,
        });
    }
    for pkg_name in index.packages.keys() {
        items.push(SvCompletionItem {
            label: pkg_name.clone(),
            kind: SvCompletionKind::Package,
            detail: Some("Package".to_owned()),
            insert_text: None,
        });
    }
}

fn member_access_chain(sig_before: &[Token], text: &str) -> Option<Vec<(String, usize)>> {
    if sig_before.last().map(|t| t.kind) != Some(SyntaxKind::DOT) {
        return None;
    }
    let mut chain = Vec::new();
    let mut idx = sig_before.len() - 1;
    loop {
        if idx == 0 {
            break;
        }
        // Skip optional `[...]` index expressions before `.`, counting scalar element subscripts
        // (ignoring part-select slices like `[1:0]`, `[i+:4]`, `[i-:4]` which keep array rank,
        // while allowing ternary expressions like `[sel ? 1 : 0]`).
        let mut scalar_indices = 0usize;
        while idx > 0 && sig_before[idx - 1].kind == SyntaxKind::R_BRACK {
            let mut depth = 1usize;
            let mut is_indexed_part_select = false;
            let mut colon_count = 0usize;
            let mut question_count = 0usize;
            idx -= 1;
            while idx > 0 && depth > 0 {
                idx -= 1;
                match sig_before[idx].kind {
                    SyntaxKind::R_BRACK => depth += 1,
                    SyntaxKind::L_BRACK => depth -= 1,
                    SyntaxKind::PLUS_COLON | SyntaxKind::MINUS_COLON if depth == 1 => {
                        is_indexed_part_select = true;
                    }
                    SyntaxKind::COLON if depth == 1 => {
                        colon_count += 1;
                    }
                    SyntaxKind::QUESTION if depth == 1 => {
                        question_count += 1;
                    }
                    _ => {}
                }
            }
            let is_slice = is_indexed_part_select || colon_count > question_count;
            if !is_slice {
                scalar_indices += 1;
            }
        }
        if idx == 0 {
            break;
        }
        let tok = sig_before[idx - 1];
        if !matches!(tok.kind, SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
            break;
        }
        chain.push((tok.text(text).trim().to_owned(), scalar_indices));
        idx -= 1;
        if idx > 0 && sig_before[idx - 1].kind == SyntaxKind::DOT {
            idx -= 1;
        } else {
            break;
        }
    }
    chain.reverse();
    (!chain.is_empty()).then_some(chain)
}

fn resolve_member_completions(
    chain: &[(String, usize)],
    scope: &EnclosingScope,
    ctx: &SvCompletionContext<'_>,
    index: &WorkspaceSvIndex,
) -> Vec<SvCompletionItem> {
    let Some(((first, first_indices), rest)) = chain.split_first() else {
        return Vec::new();
    };

    // 1. Direct interface name (e.g. `bus_if.` in a module port list -> modports!).
    if rest.is_empty()
        && *first_indices == 0
        && let Some(iface) = index.interfaces.get(first)
    {
        return iface
            .modports
            .keys()
            .map(|mp| SvCompletionItem {
                label: mp.clone(),
                kind: SvCompletionKind::Port,
                detail: Some(format!("modport of {first}")),
                insert_text: None,
            })
            .collect();
    }

    // 2. Look up `first` in the enclosing scope (reverse order so non-ANSI port declarations
    //    and inner shadowed declarations take precedence over outer/untyped entries).
    let Some(local) = scope.locals.iter().rev().find(|entry| entry.name == *first) else {
        return Vec::new();
    };

    // 2a. Submodule / interface instance (`u0.` -> ports or interface members).
    if local.kind == SvCompletionKind::Instance
        && let Some(target) = &local.type_name
    {
        if *first_indices < local.array_dims {
            return Vec::new();
        }
        if rest.is_empty() {
            if let Some(iface) = index.interfaces.get(target) {
                return interface_member_completions(iface, None);
            }
            return module_member_completions(ctx, target);
        }
        return Vec::new();
    }

    // 2b. Interface port (`bus.` where `bus_if.master bus` or `bus_if bus`).
    if let Some(type_name) = &local.type_name {
        let (base_iface, modport) = match type_name.split_once('.') {
            Some((i, mp)) => (i, Some(mp)),
            None => (type_name.as_str(), None),
        };
        if let Some(iface) = index.interfaces.get(base_iface) {
            if *first_indices < local.array_dims {
                return Vec::new();
            }
            if rest.is_empty() {
                return interface_member_completions(iface, modport);
            }
            // Nested member inside an interface signal (e.g. `bus.pkt.`)
            if let Some(sig) = iface.members.iter().find(|m| m.name == rest[0].0) {
                return resolve_fields_chain(sig, rest[0].1, &rest[1..], scope, index);
            }
            return Vec::new();
        }
    }

    // 2c. Struct / union typed variable or port (including nested `a.b.` chains).
    resolve_fields_chain(local, *first_indices, rest, scope, index)
}

fn resolve_fields_chain(
    entry: &LocalEntry,
    root_indices: usize,
    rest: &[(String, usize)],
    scope: &EnclosingScope,
    index: &WorkspaceSvIndex,
) -> Vec<SvCompletionItem> {
    if root_indices < entry.array_dims {
        return Vec::new();
    }
    let (mut fields, mut owner_pkg): (Vec<StructField>, Option<String>) =
        if !entry.inline_fields.is_empty() {
            (entry.inline_fields.clone(), None)
        } else if let Some(ty) = &entry.type_name {
            lookup_struct_fields(ty, None, scope, index)
        } else {
            (Vec::new(), None)
        };

    for (segment, seg_indices) in rest {
        let Some((_, field_ty, field_dims)) = fields.iter().find(|(fname, _, _)| fname == segment)
        else {
            return Vec::new();
        };
        if *seg_indices < *field_dims {
            return Vec::new();
        }
        let next_ty = field_ty.clone();
        let (next_fields, next_pkg) =
            lookup_struct_fields(&next_ty, owner_pkg.as_deref(), scope, index);
        fields = next_fields;
        owner_pkg = next_pkg;
    }

    fields
        .into_iter()
        .map(|(fname, fty, _)| SvCompletionItem {
            label: fname,
            kind: SvCompletionKind::Field,
            detail: (!fty.is_empty()).then_some(fty),
            insert_text: None,
        })
        .collect()
}

fn lookup_struct_fields(
    type_name: &str,
    owner_pkg: Option<&str>,
    scope: &EnclosingScope,
    index: &WorkspaceSvIndex,
) -> (Vec<StructField>, Option<String>) {
    let mut cur = type_name.trim().to_owned();
    let mut cur_pkg = owner_pkg.map(str::to_owned);
    let mut visited = HashSet::new();
    for _ in 0..8 {
        if !visited.insert((cur.clone(), cur_pkg.clone())) {
            break;
        }
        // 1. If we're traversing a field defined inside a package `cur_pkg`, check that
        //    package's own typedefs first for unqualified field types.
        if !cur.contains("::")
            && let Some(pkg) = cur_pkg.as_deref()
        {
            let qualified = format!("{pkg}::{cur}");
            if let Some(fields) = index.typedef_fields.get(&qualified) {
                return (fields.clone(), Some(pkg.to_owned()));
            }
            if let Some(alias) = index.typedef_aliases.get(&qualified) {
                cur = if alias.contains("::") {
                    alias.clone()
                } else {
                    format!("{pkg}::{alias}")
                };
                continue;
            }
        }
        // 2. Local typedef in enclosing scope always wins over imports/globals.
        if let Some(fields) = scope.typedef_fields.get(&cur) {
            return (fields.clone(), None);
        }
        // 3. For unqualified names, check explicitly imported and wildcard-imported packages.
        if !cur.contains("::") {
            for (pkg, imported) in &scope.imports {
                if imported.as_deref().is_none_or(|item| item == cur) {
                    let qualified = format!("{pkg}::{cur}");
                    if let Some(fields) = index.typedef_fields.get(&qualified) {
                        return (fields.clone(), Some(pkg.clone()));
                    }
                }
            }
        }
        // 4. Exact match in workspace index (`pkg::type_t` or compilation-unit typedef).
        if let Some(fields) = index.typedef_fields.get(&cur) {
            let pkg = cur.split_once("::").map(|(p, _)| p.to_owned());
            return (fields.clone(), pkg);
        }
        // 5. Resolve typedef aliases (local -> imported package -> workspace index).
        if let Some(alias) = scope.typedef_aliases.get(&cur) {
            cur = alias.clone();
            cur_pkg = None;
            continue;
        }
        if !cur.contains("::") {
            let imported_alias = scope.imports.iter().find_map(|(pkg, imported)| {
                if imported.as_deref().is_none_or(|item| item == cur) {
                    let qualified = format!("{pkg}::{cur}");
                    index.typedef_aliases.get(&qualified).map(|target| {
                        let next = if target.contains("::") {
                            target.clone()
                        } else {
                            format!("{pkg}::{target}")
                        };
                        (next, Some(pkg.clone()))
                    })
                } else {
                    None
                }
            });
            if let Some((alias, pkg)) = imported_alias {
                cur = alias;
                cur_pkg = pkg;
                continue;
            }
        }
        if let Some(alias) = index.typedef_aliases.get(&cur) {
            if let Some((pkg, _)) = cur.split_once("::") {
                cur_pkg = Some(pkg.to_owned());
                cur = if alias.contains("::") {
                    alias.clone()
                } else {
                    format!("{pkg}::{alias}")
                };
            } else {
                cur = alias.clone();
                cur_pkg = None;
            }
            continue;
        }
        break;
    }
    (Vec::new(), None)
}

fn interface_member_completions(
    iface: &InterfaceInfo,
    modport: Option<&str>,
) -> Vec<SvCompletionItem> {
    let allowed: Option<HashSet<&str>> = modport.and_then(|mp| {
        iface
            .modports
            .get(mp)
            .map(|names| names.iter().map(String::as_str).collect())
    });
    let mut items = Vec::new();
    for member in &iface.members {
        if let Some(allowed) = &allowed
            && !allowed.contains(member.name.as_str())
        {
            continue;
        }
        items.push(SvCompletionItem {
            label: member.name.clone(),
            kind: member.kind,
            detail: member.detail.clone(),
            insert_text: None,
        });
    }
    if modport.is_none() {
        for mp in iface.modports.keys() {
            items.push(SvCompletionItem {
                label: mp.clone(),
                kind: SvCompletionKind::Port,
                detail: Some("modport".to_owned()),
                insert_text: None,
            });
        }
    }
    items
}

fn module_member_completions(
    ctx: &SvCompletionContext<'_>,
    target_module: &str,
) -> Vec<SvCompletionItem> {
    let mut items = Vec::new();
    if let Some(module) = ctx.modules.iter().find(|m| m.name == target_module) {
        for port in &module.ports {
            items.push(SvCompletionItem {
                label: port.name.clone(),
                kind: SvCompletionKind::Port,
                detail: Some(format!("port of {target_module}")),
                insert_text: None,
            });
        }
        for iface in &module.interface_ports {
            items.push(SvCompletionItem {
                label: iface.name.clone(),
                kind: SvCompletionKind::Port,
                detail: Some(format!("interface port of {target_module}")),
                insert_text: None,
            });
        }
    } else if let Some(ext) = ctx
        .external_modules
        .iter()
        .find(|m| m.name == target_module)
    {
        for (name, dir, _) in &ext.ports {
            items.push(SvCompletionItem {
                label: name.clone(),
                kind: SvCompletionKind::Port,
                detail: Some(format!("{dir} port of {target_module}")),
                insert_text: None,
            });
        }
    }
    items
}

#[derive(Default)]
struct EnclosingScope {
    locals: Vec<LocalEntry>,
    imports: Vec<(String, Option<String>)>,
    typedef_fields: HashMap<String, Vec<StructField>>,
    typedef_aliases: HashMap<String, String>,
}

/// Parses `text` with `astli::parse::SyntaxTree` and extracts ONLY symbols visible inside
/// the design unit and nested procedural/generate/subroutine blocks enclosing `cursor`.
fn collect_enclosing_scope(text: &str, cursor: usize) -> EnclosingScope {
    let tree = SyntaxTree::parse(PathBuf::from("__completion.sv"), text.to_owned());
    let root = tree.root();
    let cursor_pos = TextSize::from(cursor.min(u32::MAX as usize) as u32);

    let mut scope = EnclosingScope::default();

    // Always include compilation-unit items (top-level imports, typedefs, params).
    for item in root.children() {
        match item.kind() {
            SyntaxKind::IMPORT_DECL => collect_import_decl(&item, &mut scope.imports),
            SyntaxKind::TYPEDEF => collect_typedef(
                &item,
                None,
                &mut scope.locals,
                &mut scope.typedef_fields,
                &mut scope.typedef_aliases,
            ),
            SyntaxKind::PARAM_DECL => {
                let _ = collect_param_decl(&item, None, &mut scope.locals);
            }
            _ => {}
        }
    }

    // Find the enclosing design unit (`MODULE_DECL`, `INTERFACE_DECL`, `PACKAGE_DECL`, `CLASS_DECL`, `PROGRAM_DECL`).
    let enclosing_unit = root.children().find(|child| {
        matches!(
            child.kind(),
            SyntaxKind::MODULE_DECL
                | SyntaxKind::INTERFACE_DECL
                | SyntaxKind::PACKAGE_DECL
                | SyntaxKind::CLASS_DECL
                | SyntaxKind::PROGRAM_DECL
        ) && child.text_range().start() <= cursor_pos
            && cursor_pos <= child.text_range().end()
    });

    if let Some(unit) = enclosing_unit {
        collect_scope_node(&unit, cursor_pos, &mut scope);
    }

    scope
}

fn collect_scope_node(node: &SyntaxNode, cursor: TextSize, scope: &mut EnclosingScope) {
    for child in node.children() {
        match child.kind() {
            SyntaxKind::PARAM_PORT_LIST => {
                let mut sticky_local = false;
                for p in child
                    .children()
                    .filter(|n| n.kind() == SyntaxKind::PARAM_DECL)
                {
                    sticky_local = collect_param_decl(&p, Some(sticky_local), &mut scope.locals);
                }
            }
            SyntaxKind::PORT_LIST => {
                for p in child.children().filter(|n| n.kind() == SyntaxKind::PORT) {
                    collect_port_node(&p, &mut scope.locals);
                }
            }
            SyntaxKind::PORT_DECL => collect_port_decl(&child, &mut scope.locals),
            SyntaxKind::PARAM_DECL => {
                let _ = collect_param_decl(&child, None, &mut scope.locals);
            }
            SyntaxKind::VAR_DECL => collect_var_decl(&child, &mut scope.locals),
            SyntaxKind::TYPEDEF => collect_typedef(
                &child,
                None,
                &mut scope.locals,
                &mut scope.typedef_fields,
                &mut scope.typedef_aliases,
            ),
            SyntaxKind::IMPORT_DECL => collect_import_decl(&child, &mut scope.imports),
            SyntaxKind::INSTANTIATION => collect_instantiation(&child, &mut scope.locals),
            SyntaxKind::FUNCTION_DECL => {
                if let Some(name) = subroutine_name(&child) {
                    scope.locals.push(LocalEntry {
                        name,
                        kind: SvCompletionKind::Function,
                        detail: Some("Function".to_owned()),
                        type_name: None,
                        inline_fields: Vec::new(),
                        array_dims: 0,
                    });
                }
                if child.text_range().start() <= cursor && cursor <= child.text_range().end() {
                    collect_scope_node(&child, cursor, scope);
                }
            }
            SyntaxKind::TASK_DECL => {
                if let Some(name) = subroutine_name(&child) {
                    scope.locals.push(LocalEntry {
                        name,
                        kind: SvCompletionKind::Function,
                        detail: Some("Task".to_owned()),
                        type_name: None,
                        inline_fields: Vec::new(),
                        array_dims: 0,
                    });
                }
                if child.text_range().start() <= cursor && cursor <= child.text_range().end() {
                    collect_scope_node(&child, cursor, scope);
                }
            }
            SyntaxKind::MODPORT_DECL => {
                for mp in child.children().filter(|n| n.kind() == SyntaxKind::MODPORT) {
                    if let Some(name) = first_ident(&mp) {
                        scope.locals.push(LocalEntry {
                            name,
                            kind: SvCompletionKind::Port,
                            detail: Some("Modport".to_owned()),
                            type_name: None,
                            inline_fields: Vec::new(),
                            array_dims: 0,
                        });
                    }
                }
            }
            // Descend into enclosing blocks (`PROCEDURAL_BLOCK`, `BLOCK`, `GENERATE_REGION`, `FOR_STMT`, `IF_STMT`, etc.).
            _ if child.text_range().start() <= cursor && cursor <= child.text_range().end() => {
                collect_scope_node(&child, cursor, scope);
            }
            _ => {}
        }
    }
}

fn build_workspace_index(ctx: &SvCompletionContext<'_>) -> WorkspaceSvIndex {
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
                names.push(tok.text().trim().to_owned());
            }
            _ => {}
        }
    }
    names
}

fn collect_import_decl(node: &SyntaxNode, out: &mut Vec<(String, Option<String>)>) {
    let tokens: Vec<_> = node
        .descendants_with_tokens()
        .filter_map(|el| match el {
            SyntaxElement::Token(tok) if !tok.kind().is_trivia() => Some(tok),
            _ => None,
        })
        .collect();
    let mut i = 0;
    while i + 2 < tokens.len() {
        if tokens[i + 1].kind() == SyntaxKind::COLON_COLON
            && matches!(
                tokens[i].kind(),
                SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT
            )
        {
            let pkg = tokens[i].text().trim().to_owned();
            let item = match tokens[i + 2].kind() {
                SyntaxKind::STAR => None,
                SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT => {
                    Some(tokens[i + 2].text().trim().to_owned())
                }
                _ => {
                    i += 1;
                    continue;
                }
            };
            out.push((pkg, item));
            i += 3;
        } else {
            i += 1;
        }
    }
}

fn collect_typedef(
    node: &SyntaxNode,
    pkg_prefix: Option<&str>,
    locals: &mut Vec<LocalEntry>,
    typedef_fields: &mut HashMap<String, Vec<StructField>>,
    typedef_aliases: &mut HashMap<String, String>,
) {
    let name = node
        .children()
        .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
        .last()
        .and_then(|decl| first_ident(&decl))
        .or_else(|| {
            let mut last_ident = None;
            for el in node.children_with_tokens() {
                if let SyntaxElement::Token(tok) = el
                    && matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
                {
                    last_ident = Some(tok.text().trim().to_owned());
                }
            }
            last_ident
        });
    let Some(name) = name else {
        return;
    };

    if let Some(st) = node
        .descendants()
        .find(|n| matches!(n.kind(), SyntaxKind::STRUCT_TYPE | SyntaxKind::UNION_TYPE))
    {
        let fields = extract_struct_fields(&st);
        let key = match pkg_prefix {
            Some(pkg) => format!("{pkg}::{name}"),
            None => name.clone(),
        };
        typedef_fields.insert(key, fields);
        locals.push(LocalEntry {
            name,
            kind: SvCompletionKind::Struct,
            detail: Some(if st.kind() == SyntaxKind::STRUCT_TYPE {
                "Struct typedef".to_owned()
            } else {
                "Union typedef".to_owned()
            }),
            type_name: None,
            inline_fields: Vec::new(),
            array_dims: 0,
        });
        return;
    }

    if let Some(en) = node
        .descendants()
        .find(|n| n.kind() == SyntaxKind::ENUM_TYPE)
    {
        for variant in en
            .children()
            .filter(|n| n.kind() == SyntaxKind::ENUM_VARIANT)
        {
            if let Some(vname) = first_ident(&variant) {
                locals.push(LocalEntry {
                    name: vname,
                    kind: SvCompletionKind::EnumMember,
                    detail: Some(format!("enum {name}")),
                    type_name: None,
                    inline_fields: Vec::new(),
                    array_dims: 0,
                });
            }
        }
        locals.push(LocalEntry {
            name,
            kind: SvCompletionKind::Enum,
            detail: Some("Enum typedef".to_owned()),
            type_name: None,
            inline_fields: Vec::new(),
            array_dims: 0,
        });
        return;
    }

    if let Some(type_ref) = node.children().find(|n| n.kind() == SyntaxKind::TYPE_REF)
        && let Some(target_ty) = extract_named_type(&type_ref)
    {
        let key = match pkg_prefix {
            Some(pkg) => format!("{pkg}::{name}"),
            None => name.clone(),
        };
        typedef_aliases.insert(key, target_ty);
    }

    locals.push(LocalEntry {
        name,
        kind: SvCompletionKind::Typedef,
        detail: Some("Typedef".to_owned()),
        type_name: None,
        inline_fields: Vec::new(),
        array_dims: 0,
    });
}

fn count_direct_dims(node: &SyntaxNode) -> usize {
    node.children()
        .filter(|n| n.kind() == SyntaxKind::DIMENSION)
        .count()
}

fn count_aggregate_type_dims(node: &SyntaxNode) -> usize {
    let mut dims = 0usize;
    let mut has_named_or_struct = false;
    for child in node.children() {
        match child.kind() {
            SyntaxKind::TYPE_REF | SyntaxKind::STRUCT_TYPE | SyntaxKind::UNION_TYPE => {
                has_named_or_struct = true;
                dims += count_direct_dims(&child);
            }
            _ => {}
        }
    }
    if has_named_or_struct {
        dims += count_direct_dims(node);
    }
    dims
}

fn extract_struct_fields(struct_node: &SyntaxNode) -> Vec<StructField> {
    let mut fields = Vec::new();
    for member in struct_node
        .children()
        .filter(|n| n.kind() == SyntaxKind::STRUCT_MEMBER)
    {
        let ty_name = member
            .children()
            .find(|n| n.kind() == SyntaxKind::TYPE_REF)
            .and_then(|tr| extract_named_type(&tr))
            .unwrap_or_else(|| compact_type_prefix(&member));
        let base_dims = count_aggregate_type_dims(&member);
        for decl in member
            .children()
            .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
        {
            if let Some(fname) = first_ident(&decl) {
                let dims = base_dims + count_direct_dims(&decl);
                fields.push((fname, ty_name.clone(), dims));
            }
        }
    }
    fields
}

fn resolve_param_is_local(node: &SyntaxNode, sticky_local: Option<bool>) -> bool {
    let mut keyword = None;
    for el in node.children_with_tokens() {
        if let SyntaxElement::Token(tok) = el
            && matches!(
                tok.kind(),
                SyntaxKind::LOCALPARAM_KW | SyntaxKind::PARAMETER_KW | SyntaxKind::SPECPARAM_KW
            )
        {
            keyword = Some(tok.kind());
        }
    }
    match keyword {
        Some(SyntaxKind::LOCALPARAM_KW | SyntaxKind::SPECPARAM_KW) => true,
        Some(SyntaxKind::PARAMETER_KW) => false,
        _ => sticky_local.unwrap_or(false),
    }
}

fn collect_param_decl(
    node: &SyntaxNode,
    sticky_local: Option<bool>,
    locals: &mut Vec<LocalEntry>,
) -> bool {
    let is_local = resolve_param_is_local(node, sticky_local);
    let kind = if is_local {
        SvCompletionKind::Constant
    } else {
        SvCompletionKind::Param
    };
    let detail = if is_local {
        "Localparam".to_owned()
    } else {
        "Parameter".to_owned()
    };
    for decl in node
        .children()
        .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
    {
        if let Some(name) = first_ident(&decl) {
            locals.push(LocalEntry {
                name,
                kind,
                detail: Some(detail.clone()),
                type_name: None,
                inline_fields: Vec::new(),
                array_dims: 0,
            });
        }
    }
    is_local
}

fn collect_param_names(
    node: &SyntaxNode,
    sticky_local: bool,
    out: &mut Vec<(String, Option<String>)>,
) -> bool {
    let is_local = resolve_param_is_local(node, Some(sticky_local));
    if is_local {
        return true;
    }
    for decl in node
        .children()
        .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
    {
        if let Some(name) = first_ident(&decl) {
            out.push((name, None));
        }
    }
    false
}

fn collect_port_node(node: &SyntaxNode, locals: &mut Vec<LocalEntry>) {
    let type_ref = node.children().find(|n| n.kind() == SyntaxKind::TYPE_REF);
    let type_name = type_ref
        .as_ref()
        .and_then(extract_named_type)
        .or_else(|| extract_interface_port_from_port(node));
    let inline_fields = node
        .descendants()
        .find(|n| matches!(n.kind(), SyntaxKind::STRUCT_TYPE | SyntaxKind::UNION_TYPE))
        .map(|st| extract_struct_fields(&st))
        .unwrap_or_default();
    let base_dims = count_aggregate_type_dims(node);

    let mut found_decl = false;
    for decl in node
        .children()
        .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
    {
        if let Some(name) = first_ident(&decl) {
            found_decl = true;
            locals.push(LocalEntry {
                name,
                kind: SvCompletionKind::Port,
                detail: Some(compact_type_prefix(node)),
                type_name: type_name.clone(),
                inline_fields: inline_fields.clone(),
                array_dims: base_dims + count_direct_dims(&decl),
            });
        }
    }
    if !found_decl {
        // Handle interface ports like `bus_if.master bus` or non-ANSI port names `a`.
        let mut last_ident = None;
        for el in node.children_with_tokens() {
            if let SyntaxElement::Token(tok) = el
                && matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
            {
                last_ident = Some(tok.text().trim().to_owned());
            }
        }
        if let Some(name) = last_ident {
            locals.push(LocalEntry {
                name,
                kind: SvCompletionKind::Port,
                detail: type_name
                    .as_ref()
                    .map(|t| format!("port ({t})"))
                    .or_else(|| Some("Port".to_owned())),
                type_name,
                inline_fields,
                array_dims: count_direct_dims(node),
            });
        }
    }
}

fn extract_interface_port_from_port(port: &SyntaxNode) -> Option<String> {
    // Pattern: `iface_name [. modport_name] port_name`
    let sig: Vec<_> = port
        .descendants_with_tokens()
        .filter_map(|el| match el {
            SyntaxElement::Token(tok) if !tok.kind().is_trivia() => Some(tok),
            _ => None,
        })
        .collect();
    if sig.len() >= 4
        && matches!(sig[0].kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
        && sig[1].kind() == SyntaxKind::DOT
        && matches!(sig[2].kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
    {
        return Some(format!("{}.{}", sig[0].text().trim(), sig[2].text().trim()));
    }
    if sig.len() >= 2
        && matches!(sig[0].kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
        && matches!(sig[1].kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
    {
        return Some(sig[0].text().trim().to_owned());
    }
    None
}

fn collect_port_decl(node: &SyntaxNode, locals: &mut Vec<LocalEntry>) {
    let type_name = node
        .children()
        .find(|n| n.kind() == SyntaxKind::TYPE_REF)
        .and_then(|tr| extract_named_type(&tr));
    let inline_fields = node
        .descendants()
        .find(|n| matches!(n.kind(), SyntaxKind::STRUCT_TYPE | SyntaxKind::UNION_TYPE))
        .map(|st| extract_struct_fields(&st))
        .unwrap_or_default();
    let base_dims = count_aggregate_type_dims(node);
    let detail = compact_type_prefix(node);
    for decl in node
        .children()
        .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
    {
        if let Some(name) = first_ident(&decl) {
            locals.push(LocalEntry {
                name,
                kind: SvCompletionKind::Port,
                detail: Some(detail.clone()),
                type_name: type_name.clone(),
                inline_fields: inline_fields.clone(),
                array_dims: base_dims + count_direct_dims(&decl),
            });
        }
    }
}

fn collect_var_decl(node: &SyntaxNode, locals: &mut Vec<LocalEntry>) {
    let type_name = node
        .children()
        .find(|n| n.kind() == SyntaxKind::TYPE_REF)
        .and_then(|tr| extract_named_type(&tr));
    let inline_fields = node
        .descendants()
        .find(|n| matches!(n.kind(), SyntaxKind::STRUCT_TYPE | SyntaxKind::UNION_TYPE))
        .map(|st| extract_struct_fields(&st))
        .unwrap_or_default();
    let base_dims = count_aggregate_type_dims(node);
    if let Some(en) = node
        .descendants()
        .find(|n| n.kind() == SyntaxKind::ENUM_TYPE)
    {
        for variant in en
            .children()
            .filter(|n| n.kind() == SyntaxKind::ENUM_VARIANT)
        {
            if let Some(vname) = first_ident(&variant) {
                locals.push(LocalEntry {
                    name: vname,
                    kind: SvCompletionKind::EnumMember,
                    detail: Some("Enum variant".to_owned()),
                    type_name: None,
                    inline_fields: Vec::new(),
                    array_dims: 0,
                });
            }
        }
    }
    let detail = compact_type_prefix(node);
    for decl in node
        .children()
        .filter(|n| n.kind() == SyntaxKind::DECLARATOR)
    {
        if let Some(name) = first_ident(&decl) {
            locals.push(LocalEntry {
                name,
                kind: SvCompletionKind::Signal,
                detail: (!detail.is_empty()).then_some(detail.clone()),
                type_name: type_name.clone(),
                inline_fields: inline_fields.clone(),
                array_dims: base_dims + count_direct_dims(&decl),
            });
        }
    }
}

fn collect_instantiation(node: &SyntaxNode, locals: &mut Vec<LocalEntry>) {
    let Some(target) = node
        .children()
        .find(|n| n.kind() == SyntaxKind::TYPE_REF)
        .and_then(|tr| first_ident_descendant(&tr))
        .or_else(|| first_ident(node))
    else {
        return;
    };
    for inst in node.children().filter(|n| n.kind() == SyntaxKind::INSTANCE) {
        if let Some(name) = first_ident(&inst) {
            locals.push(LocalEntry {
                name,
                kind: SvCompletionKind::Instance,
                detail: Some(format!("instance of {target}")),
                type_name: Some(target.clone()),
                inline_fields: Vec::new(),
                array_dims: count_direct_dims(&inst),
            });
        }
    }
}

fn first_ident_descendant(node: &SyntaxNode) -> Option<String> {
    node.descendants_with_tokens().find_map(|el| {
        let SyntaxElement::Token(tok) = el else {
            return None;
        };
        matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
            .then(|| tok.text().trim().to_owned())
    })
}

fn extract_named_type(type_ref: &SyntaxNode) -> Option<String> {
    let sig: Vec<_> = type_ref
        .descendants_with_tokens()
        .filter_map(|el| match el {
            SyntaxElement::Token(tok) if !tok.kind().is_trivia() => Some(tok),
            _ => None,
        })
        .collect();
    // Look for `pkg::type_name` or `iface.modport` or bare `type_name` before any `[`.
    if sig.len() >= 3
        && matches!(sig[0].kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
        && sig[1].kind() == SyntaxKind::COLON_COLON
        && matches!(sig[2].kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
    {
        return Some(format!(
            "{}::{}",
            sig[0].text().trim(),
            sig[2].text().trim()
        ));
    }
    if sig.len() >= 3
        && matches!(sig[0].kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
        && sig[1].kind() == SyntaxKind::DOT
        && matches!(sig[2].kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
    {
        return Some(format!("{}.{}", sig[0].text().trim(), sig[2].text().trim()));
    }
    if let Some(first) = sig.first()
        && matches!(first.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
    {
        return Some(first.text().trim().to_owned());
    }
    None
}

fn compact_type_prefix(node: &SyntaxNode) -> String {
    let mut parts = Vec::new();
    for el in node.children_with_tokens() {
        match el {
            SyntaxElement::Node(child) if child.kind() == SyntaxKind::DECLARATOR => break,
            SyntaxElement::Node(child) => {
                let s: String = child
                    .descendants_with_tokens()
                    .filter_map(|inner| match inner {
                        SyntaxElement::Token(tok) if !tok.kind().is_trivia() => {
                            Some(tok.text().trim().to_owned())
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                if !s.is_empty() {
                    parts.push(s);
                }
            }
            SyntaxElement::Token(tok) if !tok.kind().is_trivia() => {
                parts.push(tok.text().trim().to_owned());
            }
            _ => {}
        }
    }
    parts.join(" ")
}

fn unit_name(node: &SyntaxNode) -> Option<String> {
    let mut saw_kw = false;
    for el in node.children_with_tokens() {
        let SyntaxElement::Token(tok) = el else {
            continue;
        };
        if tok.kind().is_trivia() {
            continue;
        }
        if !saw_kw {
            if matches!(
                tok.kind(),
                SyntaxKind::MODULE_KW
                    | SyntaxKind::MACROMODULE_KW
                    | SyntaxKind::INTERFACE_KW
                    | SyntaxKind::PACKAGE_KW
                    | SyntaxKind::CLASS_KW
                    | SyntaxKind::PROGRAM_KW
            ) {
                saw_kw = true;
            }
            continue;
        }
        if matches!(tok.kind(), SyntaxKind::AUTOMATIC_KW | SyntaxKind::STATIC_KW) {
            continue;
        }
        if matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
            return Some(tok.text().trim().to_owned());
        }
    }
    None
}

fn subroutine_name(node: &SyntaxNode) -> Option<String> {
    // Find the last IDENT before `(` or `;` in the function/task header.
    let mut last_ident = None;
    for el in node.children_with_tokens() {
        let SyntaxElement::Token(tok) = el else {
            continue;
        };
        match tok.kind() {
            SyntaxKind::L_PAREN | SyntaxKind::SEMICOLON => break,
            SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT => {
                last_ident = Some(tok.text().trim().to_owned());
            }
            _ => {}
        }
    }
    last_ident
}

fn first_ident(node: &SyntaxNode) -> Option<String> {
    node.children_with_tokens().find_map(|el| {
        let SyntaxElement::Token(tok) = el else {
            return None;
        };
        matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT)
            .then(|| tok.text().trim().to_owned())
    })
}

fn classify_syntactic_context(sig_before: &[Token], _text: &str) -> SyntacticContext {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Unit {
        Module,
        Interface,
        Package,
        Class,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ProcBlock {
        Begin,
        Case,
        Fork,
    }

    let mut unit_stack: Vec<Unit> = Vec::new();
    let mut in_header = false;
    let mut header_paren_depth = 0usize;
    let mut proc_blocks: Vec<ProcBlock> = Vec::new();
    let mut pending_proc_stmt = false;
    let mut proc_if_depth = 0usize;
    let mut awaiting_else = false;
    let mut in_subroutine = false;
    let mut paren_depth = 0usize;
    let mut stmt_is_prototype = false;
    let mut stmt_is_typedef = false;

    for (idx, tok) in sig_before.iter().enumerate() {
        let prev = idx.checked_sub(1).map(|i| sig_before[i].kind);
        let next = sig_before.get(idx + 1).map(|t| t.kind);
        if awaiting_else && tok.kind != SyntaxKind::ELSE_KW {
            awaiting_else = false;
            proc_if_depth = 0;
        }
        match tok.kind {
            SyntaxKind::EXTERN_KW
            | SyntaxKind::PURE_KW
            | SyntaxKind::IMPORT_KW
            | SyntaxKind::EXPORT_KW => {
                stmt_is_prototype = true;
            }
            SyntaxKind::TYPEDEF_KW => {
                stmt_is_typedef = true;
            }
            SyntaxKind::MODULE_KW | SyntaxKind::MACROMODULE_KW if !stmt_is_prototype => {
                unit_stack.push(Unit::Module);
                in_header = true;
                header_paren_depth = 0;
            }
            SyntaxKind::ENDMODULE_KW => {
                unit_stack.pop();
                in_header = false;
                proc_blocks.clear();
                pending_proc_stmt = false;
                proc_if_depth = 0;
                awaiting_else = false;
                in_subroutine = false;
                stmt_is_prototype = false;
                stmt_is_typedef = false;
            }
            SyntaxKind::INTERFACE_KW
                if !stmt_is_prototype
                    && !stmt_is_typedef
                    && !in_header
                    && paren_depth == 0
                    && prev != Some(SyntaxKind::VIRTUAL_KW)
                    && next != Some(SyntaxKind::CLASS_KW)
                    && next != Some(SyntaxKind::DOT) =>
            {
                unit_stack.push(Unit::Interface);
                in_header = true;
                header_paren_depth = 0;
            }
            SyntaxKind::ENDINTERFACE_KW => {
                unit_stack.pop();
                in_header = false;
                proc_blocks.clear();
                pending_proc_stmt = false;
                proc_if_depth = 0;
                awaiting_else = false;
                stmt_is_prototype = false;
                stmt_is_typedef = false;
            }
            SyntaxKind::PACKAGE_KW => {
                unit_stack.push(Unit::Package);
                in_header = false;
            }
            SyntaxKind::ENDPACKAGE_KW => {
                unit_stack.pop();
                stmt_is_prototype = false;
                stmt_is_typedef = false;
            }
            SyntaxKind::CLASS_KW if !stmt_is_typedef => {
                unit_stack.push(Unit::Class);
                in_header = false;
            }
            SyntaxKind::ENDCLASS_KW => {
                unit_stack.pop();
                stmt_is_prototype = false;
                stmt_is_typedef = false;
            }
            SyntaxKind::L_PAREN => {
                paren_depth += 1;
                if in_header {
                    header_paren_depth += 1;
                }
            }
            SyntaxKind::R_PAREN => {
                paren_depth = paren_depth.saturating_sub(1);
                if in_header {
                    header_paren_depth = header_paren_depth.saturating_sub(1);
                }
            }
            SyntaxKind::L_BRACE | SyntaxKind::R_BRACE => {
                stmt_is_prototype = false;
                stmt_is_typedef = false;
            }
            SyntaxKind::SEMICOLON => {
                if in_header && header_paren_depth == 0 {
                    in_header = false;
                }
                if pending_proc_stmt && proc_blocks.is_empty() && paren_depth == 0 {
                    pending_proc_stmt = false;
                    if proc_if_depth > 0 {
                        awaiting_else = true;
                    }
                }
                stmt_is_prototype = false;
                stmt_is_typedef = false;
            }
            SyntaxKind::ALWAYS_KW
            | SyntaxKind::ALWAYS_COMB_KW
            | SyntaxKind::ALWAYS_FF_KW
            | SyntaxKind::ALWAYS_LATCH_KW
            | SyntaxKind::INITIAL_KW
            | SyntaxKind::FINAL_KW => {
                pending_proc_stmt = true;
                proc_if_depth = 0;
                awaiting_else = false;
            }
            SyntaxKind::IF_KW if pending_proc_stmt && proc_blocks.is_empty() => {
                proc_if_depth += 1;
            }
            SyntaxKind::ELSE_KW if awaiting_else => {
                awaiting_else = false;
                proc_if_depth = proc_if_depth.saturating_sub(1);
                pending_proc_stmt = true;
            }
            SyntaxKind::FUNCTION_KW | SyntaxKind::TASK_KW if !stmt_is_prototype => {
                in_subroutine = true;
            }
            SyntaxKind::ENDFUNCTION_KW | SyntaxKind::ENDTASK_KW => {
                in_subroutine = false;
            }
            SyntaxKind::BEGIN_KW => {
                stmt_is_prototype = false;
                stmt_is_typedef = false;
                if pending_proc_stmt || !proc_blocks.is_empty() || in_subroutine {
                    proc_blocks.push(ProcBlock::Begin);
                    pending_proc_stmt = false;
                }
            }
            SyntaxKind::END_KW => {
                stmt_is_prototype = false;
                stmt_is_typedef = false;
                if proc_blocks.last() == Some(&ProcBlock::Begin) {
                    proc_blocks.pop();
                    if proc_blocks.is_empty() && proc_if_depth > 0 {
                        awaiting_else = true;
                    }
                }
            }
            SyntaxKind::CASE_KW | SyntaxKind::CASEX_KW | SyntaxKind::CASEZ_KW
                if pending_proc_stmt || !proc_blocks.is_empty() || in_subroutine =>
            {
                proc_blocks.push(ProcBlock::Case);
                pending_proc_stmt = false;
            }
            SyntaxKind::ENDCASE_KW if proc_blocks.last() == Some(&ProcBlock::Case) => {
                proc_blocks.pop();
                if proc_blocks.is_empty() && proc_if_depth > 0 {
                    awaiting_else = true;
                }
            }
            SyntaxKind::FORK_KW
                if pending_proc_stmt || !proc_blocks.is_empty() || in_subroutine =>
            {
                proc_blocks.push(ProcBlock::Fork);
                pending_proc_stmt = false;
            }
            SyntaxKind::JOIN_KW | SyntaxKind::JOIN_ANY_KW | SyntaxKind::JOIN_NONE_KW
                if proc_blocks.last() == Some(&ProcBlock::Fork) =>
            {
                proc_blocks.pop();
                if proc_blocks.is_empty() && proc_if_depth > 0 {
                    awaiting_else = true;
                }
            }
            _ => {}
        }
    }

    let in_proc_block = !proc_blocks.is_empty();
    match unit_stack.last().copied() {
        None => SyntacticContext::TopLevel,
        Some(Unit::Package) => {
            if in_subroutine || in_proc_block {
                SyntacticContext::Procedural
            } else {
                SyntacticContext::PackageBody
            }
        }
        Some(Unit::Interface) => {
            if in_header {
                SyntacticContext::PortOrParamHeader
            } else if in_subroutine || in_proc_block || pending_proc_stmt {
                SyntacticContext::Procedural
            } else {
                SyntacticContext::InterfaceBody
            }
        }
        Some(Unit::Class) => SyntacticContext::Procedural,
        Some(Unit::Module) => {
            if in_header {
                SyntacticContext::PortOrParamHeader
            } else if in_subroutine || in_proc_block || pending_proc_stmt {
                SyntacticContext::Procedural
            } else {
                // Determine if we are at statement-start inside a module body (where
                // module/primitive instantiation starts: after `;`, `generate`, `begin`, `end`, `)` of module header).
                let stmt_start = paren_depth == 0
                    && matches!(
                        sig_before.last().map(|t| t.kind),
                        Some(
                            SyntaxKind::SEMICOLON
                                | SyntaxKind::GENERATE_KW
                                | SyntaxKind::ENDGENERATE_KW
                                | SyntaxKind::BEGIN_KW
                                | SyntaxKind::END_KW
                                | SyntaxKind::ENDFUNCTION_KW
                                | SyntaxKind::ENDTASK_KW
                                | SyntaxKind::ENDCASE_KW
                        )
                    );
                if stmt_start {
                    SyntacticContext::ModuleStmtStart
                } else {
                    SyntacticContext::ModuleBody
                }
            }
        }
    }
}

fn filter_and_sort(items: Vec<SvCompletionItem>, prefix: &str) -> Vec<SvCompletionItem> {
    let mut seen = HashSet::new();
    let mut scored: Vec<(u8, SvCompletionItem)> = items
        .into_iter()
        .filter(|item| seen.insert((item.label.clone(), item.insert_text.clone())))
        .filter_map(|item| {
            let tier = match_tier(&item.label, prefix)?;
            Some((tier, item))
        })
        .collect();
    scored.sort_by(|(tier_a, a), (tier_b, b)| {
        tier_a
            .cmp(tier_b)
            .then_with(|| kind_priority(a.kind).cmp(&kind_priority(b.kind)))
            .then_with(|| a.label.cmp(&b.label))
    });
    scored.into_iter().map(|(_, item)| item).collect()
}

fn match_tier(label: &str, prefix: &str) -> Option<u8> {
    if prefix.is_empty() {
        return Some(0);
    }
    if label.starts_with(prefix) {
        return Some(0);
    }
    let label_lower = label.to_ascii_lowercase();
    let prefix_lower = prefix.to_ascii_lowercase();
    if label_lower.starts_with(&prefix_lower) {
        return Some(1);
    }
    if label_lower.contains(&prefix_lower) {
        return Some(2);
    }
    // Subsequence match.
    let mut chars = prefix_lower.chars();
    let mut current = chars.next()?;
    for ch in label_lower.chars() {
        if ch == current {
            match chars.next() {
                Some(next) => current = next,
                None => return Some(3),
            }
        }
    }
    None
}

const fn kind_priority(kind: SvCompletionKind) -> u8 {
    match kind {
        SvCompletionKind::Field | SvCompletionKind::Port | SvCompletionKind::Param => 0,
        SvCompletionKind::Signal | SvCompletionKind::Constant | SvCompletionKind::Instance => 1,
        SvCompletionKind::EnumMember | SvCompletionKind::Function | SvCompletionKind::Macro => 2,
        SvCompletionKind::Typedef | SvCompletionKind::Struct | SvCompletionKind::Enum => 3,
        SvCompletionKind::Module | SvCompletionKind::Interface | SvCompletionKind::Package => 4,
        SvCompletionKind::Attribute | SvCompletionKind::Directive => 1,
        SvCompletionKind::Keyword => 5,
    }
}

fn attribute_completions() -> Vec<SvCompletionItem> {
    const ATTRS: &[(&str, &str)] = &[
        (
            "astli_allow",
            "Suppress an astli lint rule (`astli_allow = \"rule\"`)",
        ),
        (
            "astli_fmt_skip",
            "Skip formatting on the following item or statement",
        ),
        (
            "ASYNC_REG",
            "Mark synchronizer flip-flops for CDC placement (`ASYNC_REG = \"TRUE\"`)",
        ),
        (
            "alchitry_cdc_max_delay",
            "Emit scoped CDC max-delay constraint (`alchitry_cdc_max_delay = \"src -> dst, 5ns\"`)",
        ),
        (
            "alchitry_false_path",
            "Emit scoped false-path constraint (`alchitry_false_path = \"src -> dst\"` or bare on signal/port)",
        ),
        (
            "keep",
            "Prevent synthesis optimization from removing a net (`keep = \"true\"`)",
        ),
        (
            "mark_debug",
            "Preserve a net for hardware debug/ILA (`mark_debug = \"true\"`)",
        ),
        (
            "ram_style",
            "Control RAM inference (`\"block\"`, `\"distributed\"`, `\"registers\"`)",
        ),
        (
            "rom_style",
            "Control ROM inference (`\"block\"`, `\"distributed\"`)",
        ),
        (
            "fsm_encoding",
            "Select FSM encoding (`\"one_hot\"`, `\"sequential\"`, `\"gray\"`, `\"auto\"`)",
        ),
        ("full_case", "Declare all reachable case items covered"),
        ("parallel_case", "Declare case items mutually exclusive"),
        (
            "DONT_TOUCH",
            "Prevent synthesis and implementation optimization",
        ),
        (
            "SHREG_EXTRACT",
            "Enable/disable shift-register LUT inference (`\"yes\"`/`\"no\"`)",
        ),
    ];
    ATTRS
        .iter()
        .map(|(name, detail)| SvCompletionItem {
            label: (*name).to_owned(),
            kind: SvCompletionKind::Attribute,
            detail: Some((*detail).to_owned()),
            insert_text: None,
        })
        .collect()
}

fn directive_completions() -> Vec<SvCompletionItem> {
    const DIRECTIVES: &[(&str, &str)] = &[
        ("`define", "Define a preprocessor macro"),
        ("`undef", "Undefine a preprocessor macro"),
        ("`include", "Include a SystemVerilog header file"),
        ("`ifdef", "Conditional compilation if macro is defined"),
        ("`ifndef", "Conditional compilation if macro is not defined"),
        ("`elsif", "Else-if branch of conditional compilation"),
        ("`else", "Else branch of conditional compilation"),
        ("`endif", "End conditional compilation region"),
        ("`timescale", "Specify simulation time unit and precision"),
        (
            "`default_nettype",
            "Set default implicit net type (`none` or `wire`)",
        ),
        ("`celldefine", "Mark start of cell modules"),
        ("`endcelldefine", "Mark end of cell modules"),
        ("`line", "Override source line and filename"),
        ("`pragma", "Tool pragma directive"),
    ];
    DIRECTIVES
        .iter()
        .map(|(name, detail)| SvCompletionItem {
            label: (*name).to_owned(),
            kind: SvCompletionKind::Directive,
            detail: Some((*detail).to_owned()),
            insert_text: None,
        })
        .collect()
}

fn system_function_completions() -> Vec<SvCompletionItem> {
    const FUNCS: &[(&str, &str)] = &[
        ("$clog2", "$clog2(expr) — ceiling log2"),
        ("$bits", "$bits(expr) — bit width of type or expression"),
        (
            "$size",
            "$size(array, dim) — number of elements in dimension",
        ),
        ("$signed", "$signed(expr) — reinterpret as signed"),
        ("$unsigned", "$unsigned(expr) — reinterpret as unsigned"),
        ("$isunknown", "$isunknown(expr) — true if any bit is X or Z"),
        ("$countones", "$countones(expr) — population count"),
        ("$onehot", "$onehot(expr) — true if exactly one bit is 1"),
        ("$onehot0", "$onehot0(expr) — true if at most one bit is 1"),
        ("$left", "$left(array, dim) — left bound of dimension"),
        ("$right", "$right(array, dim) — right bound of dimension"),
        ("$high", "$high(array, dim) — highest index of dimension"),
        ("$low", "$low(array, dim) — lowest index of dimension"),
        (
            "$dimensions",
            "$dimensions(array) — total number of dimensions",
        ),
        (
            "$unpacked_dimensions",
            "$unpacked_dimensions(array) — number of unpacked dimensions",
        ),
        ("$typename", "$typename(expr) — type name as string"),
        ("$cast", "$cast(dest, src) — dynamic / enum type cast"),
        (
            "$display",
            "$display(fmt, args...) — print line to simulation output",
        ),
        (
            "$write",
            "$write(fmt, args...) — print without trailing newline",
        ),
        (
            "$strobe",
            "$strobe(fmt, args...) — print at end of time step",
        ),
        (
            "$monitor",
            "$monitor(fmt, args...) — print on signal change",
        ),
        ("$sformatf", "$sformatf(fmt, args...) — format string"),
        ("$finish", "$finish([level]) — end simulation"),
        ("$stop", "$stop([level]) — pause simulation"),
        ("$time", "$time — current integer simulation time"),
        ("$realtime", "$realtime — current real simulation time"),
        ("$stime", "$stime — lower 32 bits of simulation time"),
        ("$error", "$error(fmt, args...) — report simulation error"),
        (
            "$warning",
            "$warning(fmt, args...) — report simulation warning",
        ),
        (
            "$fatal",
            "$fatal([n,] fmt, args...) — report fatal error and exit",
        ),
        (
            "$info",
            "$info(fmt, args...) — report informational message",
        ),
        (
            "$readmemh",
            "$readmemh(file, mem[, start[, end]]) — load hex memory",
        ),
        (
            "$readmemb",
            "$readmemb(file, mem[, start[, end]]) — load binary memory",
        ),
        ("$fopen", "$fopen(file[, mode]) — open file handle"),
        ("$fclose", "$fclose(fd) — close file handle"),
        ("$dumpfile", "$dumpfile(file) — set VCD output path"),
        (
            "$dumpvars",
            "$dumpvars([levels[, scopes...]]) — record VCD signals",
        ),
        (
            "$random",
            "$random([seed]) — signed 32-bit pseudo-random integer",
        ),
        (
            "$urandom",
            "$urandom([seed]) — unsigned 32-bit pseudo-random integer",
        ),
        (
            "$urandom_range",
            "$urandom_range(max[, min]) — random integer in range",
        ),
        (
            "$past",
            "$past(expr[, ticks]) — sampled value from previous cycle",
        ),
        ("$rose", "$rose(expr) — true on 0->1 transition"),
        ("$fell", "$fell(expr) — true on 1->0 transition"),
        ("$stable", "$stable(expr) — true when value did not change"),
        ("$ceil", "$ceil(x) — ceiling of real value"),
        ("$floor", "$floor(x) — floor of real value"),
        ("$itor", "$itor(i) — convert integer to real"),
        ("$rtoi", "$rtoi(r) — truncate real to integer"),
        (
            "$value$plusargs",
            "$value$plusargs(fmt, var) — read plusarg value",
        ),
        (
            "$test$plusargs",
            "$test$plusargs(str) — test plusarg presence",
        ),
    ];
    FUNCS
        .iter()
        .map(|(name, detail)| SvCompletionItem {
            label: (*name).to_owned(),
            kind: SvCompletionKind::Function,
            detail: Some((*detail).to_owned()),
            insert_text: None,
        })
        .collect()
}

fn keywords_for_context(ctx: SyntacticContext) -> &'static [&'static str] {
    match ctx {
        SyntacticContext::TopLevel => &[
            "automatic",
            "bind",
            "class",
            "config",
            "const",
            "enum",
            "export",
            "extern",
            "function",
            "import",
            "interface",
            "localparam",
            "logic",
            "macromodule",
            "module",
            "package",
            "packed",
            "parameter",
            "primitive",
            "program",
            "signed",
            "static",
            "struct",
            "task",
            "timeprecision",
            "timeunit",
            "typedef",
            "union",
            "unsigned",
            "virtual",
        ],
        SyntacticContext::HeaderTopLevel => &[
            "alias",
            "always",
            "always_comb",
            "always_ff",
            "always_latch",
            "assert",
            "assign",
            "assume",
            "automatic",
            "begin",
            "bind",
            "bit",
            "byte",
            "case",
            "casex",
            "casez",
            "class",
            "clocking",
            "config",
            "const",
            "cover",
            "covergroup",
            "default",
            "defparam",
            "edge",
            "else",
            "end",
            "endcase",
            "endclass",
            "endclocking",
            "endfunction",
            "endgenerate",
            "endgroup",
            "endinterface",
            "endmodule",
            "endpackage",
            "endprogram",
            "endproperty",
            "endsequence",
            "endspecify",
            "endtask",
            "enum",
            "event",
            "export",
            "extern",
            "final",
            "for",
            "foreach",
            "function",
            "generate",
            "genvar",
            "if",
            "import",
            "initial",
            "inout",
            "input",
            "inside",
            "int",
            "integer",
            "interface",
            "let",
            "localparam",
            "logic",
            "longint",
            "macromodule",
            "modport",
            "module",
            "negedge",
            "output",
            "package",
            "packed",
            "parameter",
            "posedge",
            "primitive",
            "priority",
            "program",
            "property",
            "real",
            "realtime",
            "ref",
            "reg",
            "sequence",
            "shortint",
            "shortreal",
            "signed",
            "specify",
            "specparam",
            "static",
            "string",
            "struct",
            "supply0",
            "supply1",
            "task",
            "time",
            "timeprecision",
            "timeunit",
            "tri",
            "tri0",
            "tri1",
            "type",
            "typedef",
            "union",
            "unique",
            "unique0",
            "unsigned",
            "uwire",
            "var",
            "virtual",
            "void",
            "wand",
            "wire",
            "wor",
        ],
        SyntacticContext::PortOrParamHeader => &[
            "bit",
            "byte",
            "const",
            "enum",
            "inout",
            "input",
            "int",
            "integer",
            "interface",
            "localparam",
            "logic",
            "longint",
            "output",
            "packed",
            "parameter",
            "real",
            "ref",
            "reg",
            "shortint",
            "shortreal",
            "signed",
            "string",
            "struct",
            "tri",
            "type",
            "union",
            "unsigned",
            "uwire",
            "var",
            "wire",
        ],
        SyntacticContext::PackageBody => &[
            "automatic",
            "bit",
            "byte",
            "class",
            "const",
            "endclass",
            "endfunction",
            "endpackage",
            "endtask",
            "enum",
            "export",
            "extern",
            "function",
            "import",
            "int",
            "integer",
            "localparam",
            "logic",
            "longint",
            "packed",
            "parameter",
            "real",
            "shortint",
            "shortreal",
            "signed",
            "static",
            "string",
            "struct",
            "task",
            "time",
            "timeprecision",
            "timeunit",
            "type",
            "typedef",
            "union",
            "unsigned",
            "virtual",
            "void",
        ],
        SyntacticContext::InterfaceBody => &[
            "always",
            "always_comb",
            "always_ff",
            "always_latch",
            "assert",
            "assign",
            "assume",
            "automatic",
            "begin",
            "bit",
            "byte",
            "clocking",
            "const",
            "cover",
            "default",
            "else",
            "end",
            "endclocking",
            "endfunction",
            "endgenerate",
            "endinterface",
            "endproperty",
            "endsequence",
            "endtask",
            "enum",
            "for",
            "function",
            "generate",
            "genvar",
            "if",
            "import",
            "inout",
            "input",
            "int",
            "integer",
            "localparam",
            "logic",
            "longint",
            "modport",
            "negedge",
            "output",
            "packed",
            "parameter",
            "posedge",
            "property",
            "real",
            "ref",
            "reg",
            "sequence",
            "shortint",
            "signed",
            "static",
            "string",
            "struct",
            "task",
            "typedef",
            "union",
            "unsigned",
            "var",
            "void",
            "wire",
        ],
        SyntacticContext::ModuleBody | SyntacticContext::ModuleStmtStart => &[
            "alias",
            "always",
            "always_comb",
            "always_ff",
            "always_latch",
            "assert",
            "assign",
            "assume",
            "automatic",
            "begin",
            "bind",
            "bit",
            "byte",
            "case",
            "casex",
            "casez",
            "clocking",
            "const",
            "cover",
            "covergroup",
            "default",
            "defparam",
            "edge",
            "else",
            "end",
            "endcase",
            "endclocking",
            "endfunction",
            "endgenerate",
            "endgroup",
            "endmodule",
            "endproperty",
            "endsequence",
            "endspecify",
            "endtask",
            "enum",
            "event",
            "export",
            "extern",
            "final",
            "for",
            "foreach",
            "function",
            "generate",
            "genvar",
            "if",
            "import",
            "initial",
            "inout",
            "input",
            "inside",
            "int",
            "integer",
            "let",
            "localparam",
            "logic",
            "longint",
            "negedge",
            "output",
            "packed",
            "parameter",
            "posedge",
            "priority",
            "property",
            "real",
            "realtime",
            "ref",
            "reg",
            "sequence",
            "shortint",
            "shortreal",
            "signed",
            "specify",
            "specparam",
            "static",
            "string",
            "struct",
            "supply0",
            "supply1",
            "task",
            "time",
            "timeprecision",
            "timeunit",
            "tri",
            "tri0",
            "tri1",
            "type",
            "typedef",
            "union",
            "unique",
            "unique0",
            "unsigned",
            "uwire",
            "var",
            "void",
            "wand",
            "wire",
            "wor",
        ],
        SyntacticContext::Procedural => &[
            "assert",
            "assume",
            "automatic",
            "begin",
            "bit",
            "break",
            "byte",
            "case",
            "casex",
            "casez",
            "const",
            "continue",
            "cover",
            "default",
            "disable",
            "do",
            "edge",
            "else",
            "end",
            "endcase",
            "endfunction",
            "endtask",
            "enum",
            "for",
            "force",
            "foreach",
            "forever",
            "fork",
            "if",
            "iff",
            "inside",
            "int",
            "integer",
            "join",
            "join_any",
            "join_none",
            "localparam",
            "logic",
            "longint",
            "matches",
            "negedge",
            "new",
            "null",
            "packed",
            "posedge",
            "priority",
            "randcase",
            "real",
            "realtime",
            "release",
            "repeat",
            "return",
            "shortint",
            "shortreal",
            "signed",
            "static",
            "string",
            "struct",
            "super",
            "tagged",
            "this",
            "time",
            "type",
            "typedef",
            "union",
            "unique",
            "unique0",
            "unsigned",
            "var",
            "void",
            "wait",
            "while",
            "with",
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SvOptions, analyze};

    fn labels(items: &[SvCompletionItem]) -> Vec<&str> {
        items.iter().map(|i| i.label.as_str()).collect()
    }

    #[test]
    fn suppresses_inside_comments_and_strings() {
        let src = "module top;\n    // log\n    /* wire */\n    localparam string S = \"log\";\nendmodule\n";
        let comment_pos = src.find("log").unwrap() + 3;
        let block_pos = src.find("wire").unwrap() + 4;
        let string_pos = src.rfind("log").unwrap() + 3;

        for pos in [comment_pos, block_pos, string_pos] {
            let items = sv_completions(&SvCompletionContext {
                file: FileId(1),
                text: src,
                offset: pos,
                sources: &[],
                headers: &[],
                extra_sources: &[],
                defines: &[],
                modules: &[],
                external_modules: &[],
                primitive_modules: &[],
            });
            assert!(
                items.is_empty(),
                "expected no completions at {pos}, got {items:?}"
            );
        }
    }

    #[test]
    fn scopes_locals_and_triggers_empty_prefix_contexts() {
        let pkg_src = r#"package demo_pkg;
    typedef struct packed {
        logic       valid;
        logic [7:0] payload;
    } frame_t;
    localparam int MAGIC = 42;
endpackage

interface bus_if;
    logic req;
    logic ack;
    modport master (output req, input ack);
endinterface

module child #(
    parameter int WIDTH = 8,
    parameter int DEPTH = 4
) (
    input  logic clk,
    input  logic [WIDTH-1:0] din,
    output logic [WIDTH-1:0] dout
);
    logic child_only_secret;
    assign dout = din;
endmodule
"#;
        let top_src = r#"`define MY_CONST 8'hAA
module top (
    input  logic clk,
    bus_if.master bus
);
    import demo_pkg::*;
    frame_t pkt;
    logic top_sig;

    child #(.WIDTH(8), .) u_param (.clk(clk), .);
    always_comb begin
        top_sig = pkt.;
        top_sig = bus.;
        top_sig = demo_pkg::;
        top_sig = `;
        top_sig = $;
        (*  *)
        top_sig = child_o;
    end
endmodule
"#;
        let pkg_file = SvSource {
            file: FileId(1),
            path: PathBuf::from("pkg.sv"),
            text: pkg_src.to_owned(),
        };
        let top_file = SvSource {
            file: FileId(2),
            path: PathBuf::from("top.sv"),
            text: top_src.to_owned(),
        };
        let sources = vec![pkg_file, top_file];
        let analysis = analyze(&sources, &[], &SvOptions::default());

        let run = |needle: &str| {
            let pos = top_src.find(needle).expect(needle) + needle.len();
            sv_completions(&SvCompletionContext {
                file: FileId(2),
                text: top_src,
                offset: pos,
                sources: &sources,
                headers: &[],
                extra_sources: &[],
                defines: &[("PROJ_DEF".to_owned(), "1".to_owned())],
                modules: &analysis.modules,
                external_modules: &[],
                primitive_modules: &["BUFG".to_owned()],
            })
        };

        // 1. `#(.WIDTH(8), .|` offers DEPTH and filters already-set WIDTH.
        let param_items = run("#(.WIDTH(8), .");
        let p_labels = labels(&param_items);
        assert!(p_labels.contains(&"DEPTH"), "{p_labels:?}");
        assert!(!p_labels.contains(&"WIDTH"), "{p_labels:?}");

        // 2. `(.clk(clk), .|` offers din and dout, filtering already-connected clk.
        let port_items = run("(.clk(clk), .");
        let port_labels = labels(&port_items);
        assert!(
            port_labels.contains(&"din") && port_labels.contains(&"dout"),
            "{port_labels:?}"
        );
        assert!(!port_labels.contains(&"clk"), "{port_labels:?}");

        // 3. `pkt.|` offers struct fields valid and payload.
        let field_items = run("pkt.");
        let f_labels = labels(&field_items);
        assert!(
            f_labels.contains(&"valid") && f_labels.contains(&"payload"),
            "{f_labels:?}"
        );

        // 4. `bus.|` offers interface modport members req and ack.
        let iface_items = run("bus.");
        let i_labels = labels(&iface_items);
        assert!(
            i_labels.contains(&"req") && i_labels.contains(&"ack"),
            "{i_labels:?}"
        );

        // 5. `demo_pkg::|` offers frame_t and MAGIC.
        let pkg_items = run("demo_pkg::");
        let pkg_labels = labels(&pkg_items);
        assert!(
            pkg_labels.contains(&"frame_t") && pkg_labels.contains(&"MAGIC"),
            "{pkg_labels:?}"
        );

        // 6. `` `| `` offers MY_CONST, PROJ_DEF, and directives like `define.
        let macro_items = run("= `");
        let m_labels = labels(&macro_items);
        assert!(m_labels.contains(&"`MY_CONST"), "{m_labels:?}");
        assert!(m_labels.contains(&"`PROJ_DEF"), "{m_labels:?}");
        assert!(m_labels.contains(&"`define"), "{m_labels:?}");

        // 7. `$|` offers $clog2 and $bits.
        let sys_items = run("= $");
        let s_labels = labels(&sys_items);
        assert!(
            s_labels.contains(&"$clog2") && s_labels.contains(&"$bits"),
            "{s_labels:?}"
        );

        // 8. `(* |` offers astli_allow and ASYNC_REG.
        let attr_items = run("(* ");
        let a_labels = labels(&attr_items);
        assert!(
            a_labels.contains(&"astli_allow") && a_labels.contains(&"ASYNC_REG"),
            "{a_labels:?}"
        );

        // 9. Local scoping: `child_only_secret` from `child` does NOT leak into `top`,
        //    and FPGA primitive `BUFG` does NOT appear inside `always_comb`.
        let leak_items = run("child_o");
        assert!(
            !labels(&leak_items).contains(&"child_only_secret"),
            "unrelated module local leaked: {leak_items:?}"
        );
        let prim_in_proc = sv_completions(&SvCompletionContext {
            file: FileId(2),
            text: top_src,
            offset: top_src.find("top_sig =").unwrap() + 1,
            sources: &sources,
            headers: &[],
            extra_sources: &[],
            defines: &[],
            modules: &analysis.modules,
            external_modules: &[],
            primitive_modules: &["BUFG".to_owned()],
        });
        assert!(!labels(&prim_in_proc).contains(&"BUFG"), "{prim_in_proc:?}");
    }

    #[test]
    fn handles_multi_dollar_prefixes_utf8_boundaries_and_active_formals() {
        let src = r#"module sub (input logic clk, input logic din, output logic dout);
    assign dout = clk & din;
endmodule

module top (input logic clk);
    // café note
    logic sig$bar;
    logic y;
    sub u0 (.clk(clk), .d);
    sub u1 (.clk(clk), .din);
    always_comb begin
        y = $value$p;
        y = sig$b;
        (* keep = sig$bar *
        (* attr = (1,
    end
endmodule
"#;
        let file = SvSource {
            file: FileId(1),
            path: PathBuf::from("top.sv"),
            text: src.to_owned(),
        };
        let sources = vec![file];
        let analysis = analyze(&sources, &[], &SvOptions::default());
        let run_at = |offset: usize| {
            sv_completions(&SvCompletionContext {
                file: FileId(1),
                text: src,
                offset,
                sources: &sources,
                headers: &[],
                extra_sources: &[],
                defines: &[],
                modules: &analysis.modules,
                external_modules: &[],
                primitive_modules: &[],
            })
        };

        // 1. `$value$p` must match `$value$plusargs`.
        let dollar_pos = src.find("$value$p").unwrap() + "$value$p".len();
        let dollar_items = run_at(dollar_pos);
        assert!(
            labels(&dollar_items).contains(&"$value$plusargs"),
            "expected $value$plusargs for `$value$p`: {dollar_items:?}"
        );

        // 2. `sig$b` must complete local signal `sig$bar` and NOT `$bits` / system functions.
        let sig_pos = src.find("sig$b;").unwrap() + "sig$b".len();
        let sig_items = run_at(sig_pos);
        assert!(
            labels(&sig_items).contains(&"sig$bar"),
            "expected sig$bar for `sig$b`: {sig_items:?}"
        );
        assert!(
            !labels(&sig_items).iter().any(|l| l.starts_with('$')),
            "must not emit system functions for `sig$b`: {sig_items:?}"
        );

        // 3. Mid-UTF-8-char cursor inside `café` must not panic.
        let cafe_e = src.find('é').unwrap();
        let _ = run_at(cafe_e + 1);

        // 4. Active formal `.d` and `.din` must NOT be hidden by already_used filtering.
        let d_pos = src.find(".d)").unwrap() + ".d".len();
        let d_items = run_at(d_pos);
        assert!(
            labels(&d_items).contains(&"din") && labels(&d_items).contains(&"dout"),
            "expected din/dout for `.d`: {d_items:?}"
        );
        let din_pos = src.find(".din)").unwrap() + ".din".len();
        let din_items = run_at(din_pos);
        assert!(
            labels(&din_items).contains(&"din"),
            "expected active formal `din` for `.din`: {din_items:?}"
        );

        // 5. Attribute value expressions (`(* keep = a *`, `(* attr = (1,`) must not suggest attribute names.
        let mul_pos = src.find("keep = sig$bar *").unwrap() + "keep = sig$bar *".len();
        assert!(
            !labels(&run_at(mul_pos)).contains(&"ASYNC_REG"),
            "multiplication `*` inside attribute value must not trigger attribute names"
        );
        let tup_pos = src.find("attr = (1,").unwrap() + "attr = (1,".len();
        assert!(
            !labels(&run_at(tup_pos)).contains(&"ASYNC_REG"),
            "nested `,` inside attribute value parens must not trigger attribute names"
        );
    }

    #[test]
    fn prototypes_typedef_interface_class_non_ansi_shadowing_and_imports() {
        let pkg_a = r#"package pkg_a;
    typedef struct packed { logic from_a; } shared_t;
    typedef shared_t alias_a_t;
endpackage
"#;
        let pkg_b = r#"package pkg_b;
    typedef struct packed { logic from_b; } shared_t;
endpackage
"#;
        let iface_src = r#"/* `define FAKE_MACRO 1 */
`define REAL_MACRO 2
interface expr_if;
    logic a, b, real_port;
    modport mp (input .real_port(a + b));
endinterface
"#;
        let top_src = r#"typedef interface class ifoo_c;
module top(pkt, bus);
    import pkg_a::*;
    input alias_a_t pkt;
    expr_if.mp bus;
    import "DPI-C" function int dpi_fn(int x);
    extern virtual task ext_t();
    pure virtual function void pv_f();
    logic x;
    always_comb begin
        shared_t x;
        x.;
        pkt.;
        bus.;
        y = `;
    end
    OBUF
endmodule
"#;
        let sources = vec![
            SvSource {
                file: FileId(1),
                path: PathBuf::from("pkg_a.sv"),
                text: pkg_a.to_owned(),
            },
            SvSource {
                file: FileId(2),
                path: PathBuf::from("pkg_b.sv"),
                text: pkg_b.to_owned(),
            },
            SvSource {
                file: FileId(3),
                path: PathBuf::from("iface.sv"),
                text: iface_src.to_owned(),
            },
            SvSource {
                file: FileId(4),
                path: PathBuf::from("top.sv"),
                text: top_src.to_owned(),
            },
        ];
        let analysis = analyze(&sources, &[], &SvOptions::default());
        let run = |needle: &str| {
            let pos = top_src.find(needle).expect(needle) + needle.len();
            sv_completions(&SvCompletionContext {
                file: FileId(4),
                text: top_src,
                offset: pos,
                sources: &sources,
                headers: &[],
                extra_sources: &[],
                defines: &[],
                modules: &analysis.modules,
                external_modules: &[],
                primitive_modules: &["OBUFDS".to_owned()],
            })
        };

        // 1. Non-ANSI port `pkt` (typed via imported alias `alias_a_t` -> `pkg_a::shared_t`) resolves `from_a`.
        let pkt_items = run("pkt.");
        assert!(
            labels(&pkt_items).contains(&"from_a") && !labels(&pkt_items).contains(&"from_b"),
            "expected pkg_a::shared_t field `from_a`, got: {pkt_items:?}"
        );

        // 2. Inner shadowed `shared_t x;` overrides outer `logic x;`.
        let shadow_items = run("x.");
        assert!(
            labels(&shadow_items).contains(&"from_a"),
            "expected inner shadowed struct field `from_a`, got: {shadow_items:?}"
        );

        // 3. Modport `.real_port(a + b)` exposes `real_port`, NOT `a` or `b`.
        let bus_items = run("bus.");
        assert!(
            labels(&bus_items).contains(&"real_port"),
            "expected modport formal `real_port`, got: {bus_items:?}"
        );
        assert!(
            !labels(&bus_items).contains(&"a") && !labels(&bus_items).contains(&"b"),
            "modport expression identifiers must not leak: {bus_items:?}"
        );

        // 4. Block-commented `` `define FAKE_MACRO `` must be ignored while `` `define REAL_MACRO `` appears.
        let macro_items = run("y = `");
        assert!(
            labels(&macro_items).contains(&"`REAL_MACRO"),
            "{macro_items:?}"
        );
        assert!(
            !labels(&macro_items).contains(&"`FAKE_MACRO"),
            "commented macro leaked: {macro_items:?}"
        );

        // 5. DPI / extern / pure virtual prototypes and `typedef interface class` must not break
        //    module-body statement-start context (FPGA primitives must still be offered at `OBUF`).
        let prim_items = run("    OBUF");
        assert!(
            labels(&prim_items).contains(&"OBUFDS"),
            "expected OBUFDS at module statement start after prototypes: {prim_items:?}"
        );
    }

    #[test]
    fn instance_member_and_package_scoped_typedef_completions() {
        let pkg_a = r#"package pkg_a;
    typedef struct packed { logic inner_bit; } inner_t;
    typedef struct packed { inner_t hdr; logic flag; } outer_t;
endpackage
"#;
        let pkg_unimported = r#"package pkg_secret;
    typedef struct packed { logic hidden_field; } secret_t;
endpackage
"#;
        let iface_src = r#"interface link_if;
    logic valid;
    logic ready;
    modport tx (output valid, input ready);
endinterface

module sv_sub (
    input  logic clk,
    input  logic data_in,
    output logic data_out
);
    assign data_out = clk & data_in;
endmodule
"#;
        let top_src = r#"module top (input logic clk);
    pkg_a::outer_t qualified_pkt;
    secret_t leaked_pkt;
    link_if u_if ();
    sv_sub u_sv (.clk(clk), .data_in(1'b0), .data_out());
    lucid_sub u_luc (.clk(clk), .din(1'b0), .dout());
    logic y;
    always_comb begin
        y = u_sv.;
        y = u_luc.;
        y = u_if.;
        y = u_;
        y = qualified_pkt.hdr.;
        y = leaked_pkt.;
    end
endmodule
"#;
        let sources = vec![
            SvSource {
                file: FileId(1),
                path: PathBuf::from("pkg_a.sv"),
                text: pkg_a.to_owned(),
            },
            SvSource {
                file: FileId(2),
                path: PathBuf::from("pkg_secret.sv"),
                text: pkg_unimported.to_owned(),
            },
            SvSource {
                file: FileId(3),
                path: PathBuf::from("iface.sv"),
                text: iface_src.to_owned(),
            },
            SvSource {
                file: FileId(4),
                path: PathBuf::from("top.sv"),
                text: top_src.to_owned(),
            },
        ];
        let analysis = analyze(&sources, &[], &SvOptions::default());
        let external_modules = vec![SvExternalModuleCompletion {
            name: "lucid_sub".to_owned(),
            params: vec![("DIV".to_owned(), Some("4".to_owned()))],
            ports: vec![
                ("clk".to_owned(), "input".to_owned(), None),
                ("din".to_owned(), "input".to_owned(), None),
                ("dout".to_owned(), "output".to_owned(), None),
            ],
        }];
        let run = |needle: &str| {
            let pos = top_src.find(needle).expect(needle) + needle.len();
            sv_completions(&SvCompletionContext {
                file: FileId(4),
                text: top_src,
                offset: pos,
                sources: &sources,
                headers: &[],
                extra_sources: &[],
                defines: &[],
                modules: &analysis.modules,
                external_modules: &external_modules,
                primitive_modules: &[],
            })
        };

        // 1. Local instance names appear in general completions (`u_`).
        let local_insts = run("y = u_");
        let inst_labels = labels(&local_insts);
        assert!(
            inst_labels.contains(&"u_sv")
                && inst_labels.contains(&"u_luc")
                && inst_labels.contains(&"u_if"),
            "expected local instances u_sv/u_luc/u_if: {inst_labels:?}"
        );

        // 2. `<sv_instance>.` completes SV module ports.
        let sv_inst = run("y = u_sv.");
        assert!(
            labels(&sv_inst).contains(&"data_in") && labels(&sv_inst).contains(&"data_out"),
            "expected sv_sub ports on u_sv.: {sv_inst:?}"
        );

        // 3. `<lucid_instance>.` completes Lucid external module ports.
        let luc_inst = run("y = u_luc.");
        assert!(
            labels(&luc_inst).contains(&"din") && labels(&luc_inst).contains(&"dout"),
            "expected lucid_sub ports on u_luc.: {luc_inst:?}"
        );

        // 4. `<iface_instance>.` completes interface signals and modports.
        let if_inst = run("y = u_if.");
        let if_labels = labels(&if_inst);
        assert!(
            if_labels.contains(&"valid")
                && if_labels.contains(&"ready")
                && if_labels.contains(&"tx"),
            "expected link_if members & modport on u_if.: {if_labels:?}"
        );

        // 5. Nested struct chain inside `pkg_a::outer_t` resolves `inner_t` within `pkg_a`
        //    even without `import pkg_a::*;`.
        let nested = run("qualified_pkt.hdr.");
        assert!(
            labels(&nested).contains(&"inner_bit"),
            "expected pkg_a::inner_t field `inner_bit`: {nested:?}"
        );

        // 6. Unimported package `pkg_secret::secret_t` must NOT leak into unqualified `secret_t`.
        let unimported = run("leaked_pkt.");
        assert!(
            unimported.is_empty(),
            "unimported package typedef leaked into unqualified lookup: {unimported:?}"
        );
    }

    #[test]
    fn macro_completion_after_ifdef_and_undef() {
        let top_src = r#"
`define USE_FAST 1
module top;
    `ifdef US
    `endif
    `undef US
endmodule
"#;
        let sources = vec![SvSource {
            file: FileId(1),
            path: PathBuf::from("top.sv"),
            text: top_src.to_owned(),
        }];
        let run = |needle: &str| {
            let pos = top_src.find(needle).expect(needle) + needle.len();
            sv_completions(&SvCompletionContext {
                file: FileId(1),
                text: top_src,
                offset: pos,
                sources: &sources,
                headers: &[],
                extra_sources: &[],
                defines: &[("PROJ_FLAG".to_owned(), "1".to_owned())],
                modules: &[],
                external_modules: &[],
                primitive_modules: &[],
            })
        };

        let ifdef_items = run("`ifdef US");
        assert!(
            labels(&ifdef_items).contains(&"USE_FAST"),
            "expected USE_FAST after `ifdef: {ifdef_items:?}"
        );
        let undef_items = run("`undef US");
        assert!(
            labels(&undef_items).contains(&"USE_FAST"),
            "expected USE_FAST after `undef: {undef_items:?}"
        );
    }

    #[test]
    fn positional_param_and_port_connections_offer_enclosing_scope_symbols() {
        let sub_src = r#"
module worker #(parameter int W = 8) (
    input logic clk,
    output logic done
);
endmodule
"#;
        let top_src = r#"
module top (
    input logic clk,
    interface.slave raw_bus
);
    localparam int MY_WIDTH = 16;
    logic my_clk;
    worker #(MY_W) u0 (my_c);
endmodule
"#;
        let sources = vec![
            SvSource {
                file: FileId(1),
                path: PathBuf::from("worker.sv"),
                text: sub_src.to_owned(),
            },
            SvSource {
                file: FileId(2),
                path: PathBuf::from("top.sv"),
                text: top_src.to_owned(),
            },
        ];
        let analysis = analyze(&sources, &[], &SvOptions::default());
        let run = |needle: &str| {
            let pos = top_src.find(needle).expect(needle) + needle.len();
            sv_completions(&SvCompletionContext {
                file: FileId(2),
                text: top_src,
                offset: pos,
                sources: &sources,
                headers: &[],
                extra_sources: &[],
                defines: &[],
                modules: &analysis.modules,
                external_modules: &[],
                primitive_modules: &[],
            })
        };

        let pos_param = run("worker #(MY_W");
        assert!(
            labels(&pos_param).contains(&"MY_WIDTH"),
            "expected MY_WIDTH in positional #(...): {pos_param:?}"
        );
        let pos_port = run("u0 (my_c");
        assert!(
            labels(&pos_port).contains(&"my_clk"),
            "expected my_clk in positional port list: {pos_port:?}"
        );
    }

    #[test]
    fn interface_port_and_single_stmt_procedural_contexts_classify_properly() {
        let cases: &[(&str, &str, &str)] = &[
            (
                "module top (input logic clk, interface.slave raw_bus); logic y; always_comb if (clk) y = 1'b1; else ca",
                "else ca",
                "case",
            ),
            (
                "module top (input logic clk, interface.slave raw_bus); always_comb case (clk) 1'b1: if",
                "1'b1: if",
                "if",
            ),
            (
                "module top (input logic clk, interface.slave raw_bus); logic y; initial fork y = 1'b0; cas",
                "y = 1'b0; cas",
                "case",
            ),
        ];

        for (src, needle, expected) in cases {
            let sources = vec![SvSource {
                file: FileId(1),
                path: PathBuf::from("top.sv"),
                text: (*src).to_owned(),
            }];
            let pos = src.find(needle).expect(needle) + needle.len();
            let items = sv_completions(&SvCompletionContext {
                file: FileId(1),
                text: src,
                offset: pos,
                sources: &sources,
                headers: &[],
                extra_sources: &[],
                defines: &[],
                modules: &[],
                external_modules: &[],
                primitive_modules: &[],
            });
            assert!(
                labels(&items).contains(expected),
                "expected Procedural keyword `{expected}` for `{needle}`: {items:?}"
            );
        }
    }

    #[test]
    fn struct_array_member_completion_requires_scalar_indexing() {
        let top_src = r#"
module top;
    typedef struct packed {
        logic [7:0] tag;
        logic [7:0] data;
    } pkt_t;
    pkt_t pkt_arr [3:0];
    pkt_t [1:0] packed_arr;

    always_comb begin
        logic sel;
        logic [7:0] a, b, c;
        a = pkt_arr.
        b = pkt_arr[0].
        c = packed_arr.
        a = packed_arr[1].
        b = pkt_arr[1:0].
        c = pkt_arr[sel ? 1 : 0].
    end
endmodule
"#;
        let sources = vec![SvSource {
            file: FileId(1),
            path: PathBuf::from("top.sv"),
            text: top_src.to_owned(),
        }];
        let run = |needle: &str| {
            let pos = top_src.find(needle).expect(needle) + needle.len();
            sv_completions(&SvCompletionContext {
                file: FileId(1),
                text: top_src,
                offset: pos,
                sources: &sources,
                headers: &[],
                extra_sources: &[],
                defines: &[],
                modules: &[],
                external_modules: &[],
                primitive_modules: &[],
            })
        };

        assert!(
            run("a = pkt_arr.").is_empty(),
            "unindexed unpacked struct array must not offer fields"
        );
        assert!(
            run("c = packed_arr.").is_empty(),
            "unindexed packed struct array must not offer fields"
        );
        assert!(
            run("b = pkt_arr[1:0].").is_empty(),
            "sliced struct array must not offer fields"
        );
        let indexed_unpacked = run("b = pkt_arr[0].");
        assert!(
            labels(&indexed_unpacked).contains(&"tag")
                && labels(&indexed_unpacked).contains(&"data"),
            "expected struct fields on pkt_arr[0].: {indexed_unpacked:?}"
        );
        let indexed_packed = run("a = packed_arr[1].");
        assert!(
            labels(&indexed_packed).contains(&"tag") && labels(&indexed_packed).contains(&"data"),
            "expected struct fields on packed_arr[1].: {indexed_packed:?}"
        );
        let indexed_ternary = run("c = pkt_arr[sel ? 1 : 0].");
        assert!(
            labels(&indexed_ternary).contains(&"tag") && labels(&indexed_ternary).contains(&"data"),
            "expected struct fields on pkt_arr[sel ? 1 : 0].: {indexed_ternary:?}"
        );
    }
}
