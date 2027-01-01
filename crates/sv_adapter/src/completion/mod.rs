mod context;
mod index;
mod scope;
mod tables;

use std::borrow::Cow;
use std::collections::HashSet;

use alchitry_diagnostics::FileId;
use astli::syntax::{SyntaxKind, Token, tokenize};

use crate::{SvDirection, SvElaborationSession, SvModule, SvSource};

pub use context::sv_completion_uses_semantic_session;
pub use index::SvCompletionIndex;
pub use tables::{
    SV_ATTRIBUTES, SV_SYSTEM_FUNCTIONS, SvAttributeDoc, SvSystemFunctionDoc, sv_attribute_doc,
    sv_system_function_doc,
};

use context::{
    ConnectionContext, SyntacticContext, classify_syntactic_context, cursor_in_comment_or_string,
    detect_connection_list_context, extract_prefix, floor_char_boundary, is_attribute_name_context,
    is_macro_name_directive_context, member_access_chain, package_scope_before,
};
use index::{WorkspaceSvIndex, build_workspace_index};
use scope::{EnclosingScope, collect_enclosing_scope, resolve_member_completions};
use tables::{
    attribute_completions, directive_completions, keywords_for_context, system_function_completions,
};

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

/// Computes context- and scope-aware SystemVerilog completions at `ctx.offset`.
pub fn sv_completions(ctx: &SvCompletionContext<'_>) -> Vec<SvCompletionItem> {
    sv_completions_with_index_and_session(ctx, None, None)
}

/// Like [`sv_completions`], reusing a cached [`SvCompletionIndex`] when available so
/// unchanged workspace files are not re-lexed or re-parsed on every completion request.
pub fn sv_completions_with_index(
    ctx: &SvCompletionContext<'_>,
    cached_index: Option<&SvCompletionIndex>,
) -> Vec<SvCompletionItem> {
    sv_completions_with_index_and_session(ctx, cached_index, None)
}

/// Like [`sv_completions_with_index`], also querying a cached [`SvElaborationSession`] for
/// semantic `pkg::` and `<expr>.` resolution before falling back to the CST index.
pub fn sv_completions_with_index_and_session(
    ctx: &SvCompletionContext<'_>,
    cached_index: Option<&SvCompletionIndex>,
    session: Option<&SvElaborationSession>,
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

    // 5. Package scope resolution `<pkg>::[prefix]` (prefer `astli` Design/HIR when available).
    if let Some(pkg_name) = package_scope_before(&sig_before, ctx.text) {
        if let Some(session) = session
            && session.matches_source(ctx.file, ctx.text)
            && let Some(members) = session.completion_package_members(pkg_name)
        {
            let items: Vec<SvCompletionItem> = members
                .into_iter()
                .map(|m| SvCompletionItem {
                    label: m.name,
                    kind: m.kind,
                    detail: m.detail,
                    insert_text: None,
                })
                .collect();
            return filter_and_sort(items, prefix);
        }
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
        let items = resolve_member_completions(&chain, &scope, ctx, &index, session, cursor);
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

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
        let session = SvElaborationSession::new(&sources, &[], &[]);

        let run = |needle: &str| {
            let pos = top_src.find(needle).expect(needle) + needle.len();
            sv_completions_with_index_and_session(
                &SvCompletionContext {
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
                },
                None,
                session.as_ref(),
            )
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
        let session = SvElaborationSession::new(&sources, &[], &[]);
        let run = |needle: &str| {
            let pos = top_src.find(needle).expect(needle) + needle.len();
            sv_completions_with_index_and_session(
                &SvCompletionContext {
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
                },
                None,
                session.as_ref(),
            )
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
        let session = SvElaborationSession::new(&sources, &[], &[]);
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
            sv_completions_with_index_and_session(
                &SvCompletionContext {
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
                },
                None,
                session.as_ref(),
            )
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
        let session = SvElaborationSession::new(&sources, &[], &[]);
        let run = |needle: &str| {
            let pos = top_src.find(needle).expect(needle) + needle.len();
            sv_completions_with_index_and_session(
                &SvCompletionContext {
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
                },
                None,
                session.as_ref(),
            )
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

    #[test]
    fn sibling_scopes_modports_and_duplicate_modules_resolve_lexically() {
        let iface_src = r#"
interface bus_if;
    typedef struct packed {
        logic [7:0] vis_field;
    } vis_t;
    typedef struct packed {
        logic [7:0] hid_field;
    } hid_t;
    vis_t vis_pkt;
    hid_t hid_pkt;
    modport master (output vis_pkt);
endinterface
"#;
        let top_src = r#"
module top(bus_if.master bus);
    typedef struct packed { logic [7:0] top_f; } pkt_top_t;
    typedef struct packed { logic [7:0] alpha; } pkt_a_t;
    typedef struct packed { logic [7:0] beta;  } pkt_b_t;

    pkt_top_t x;
    logic [7:0] out_a, out_b, out_c, out_d, out_g, out_v, out_h;

    always_comb begin
        pkt_a_t x;
        out_a = x.
    end

    always_comb begin
        pkt_b_t x;
        out_b = x.
    end

    always_comb begin
        out_c = x.
    end

    always_comb begin
        out_d = x.
        pkt_a_t x;
    end

    generate
        if (1) begin : g1
            pkt_a_t x;
        end else begin : g2
            assign out_g = x.
        end
    endgenerate

    assign out_v = bus.vis_pkt.
    assign out_h = bus.hid_pkt.
endmodule
"#;
        let tb1_src = r#"
module tb;
    typedef struct packed { logic [7:0] from_tb1; } t1_t;
    t1_t sig;
endmodule
"#;
        let tb2_src = r#"
module tb;
    typedef struct packed { logic [7:0] from_tb2; } t2_t;
    t2_t sig;
    logic [7:0] y;
    assign y = sig.
endmodule
"#;
        let sources = vec![
            SvSource {
                file: FileId(1),
                path: PathBuf::from("bus_if.sv"),
                text: iface_src.to_owned(),
            },
            SvSource {
                file: FileId(2),
                path: PathBuf::from("top.sv"),
                text: top_src.to_owned(),
            },
            SvSource {
                file: FileId(3),
                path: PathBuf::from("tb1.sv"),
                text: tb1_src.to_owned(),
            },
            SvSource {
                file: FileId(4),
                path: PathBuf::from("tb2.sv"),
                text: tb2_src.to_owned(),
            },
        ];
        let session = SvElaborationSession::new(&sources, &[], &[]);
        let run_in = |file: FileId, text: &str, needle: &str| {
            let pos = text.find(needle).expect(needle) + needle.len();
            sv_completions_with_index_and_session(
                &SvCompletionContext {
                    file,
                    text,
                    offset: pos,
                    sources: &sources,
                    headers: &[],
                    extra_sources: &[],
                    defines: &[],
                    modules: &[],
                    external_modules: &[],
                    primitive_modules: &[],
                },
                None,
                session.as_ref(),
            )
        };

        // Block 1 sees local `pkt_a_t x` -> `alpha`.
        let block_a = run_in(FileId(2), top_src, "out_a = x.");
        assert_eq!(labels(&block_a), vec!["alpha"]);

        // Block 2 sees its own local `pkt_b_t x` -> `beta`, not Block 1's `alpha`.
        let block_b = run_in(FileId(2), top_src, "out_b = x.");
        assert_eq!(labels(&block_b), vec!["beta"]);

        // Block 3 has no local `x`, so it sees module-level `pkt_top_t x` -> `top_f`
        // (sibling locals from Blocks 1 and 2 must NOT leak).
        let block_c = run_in(FileId(2), top_src, "out_c = x.");
        assert_eq!(labels(&block_c), vec!["top_f"]);

        // Block 4 references `x.` before declaring local `pkt_a_t x;`, so outer `top_f` wins.
        let block_d = run_in(FileId(2), top_src, "out_d = x.");
        assert_eq!(labels(&block_d), vec!["top_f"]);

        // Generate `else` branch `g2` must NOT see `g1`'s local `x`; module-level `top_f` wins.
        let gen_g2 = run_in(FileId(2), top_src, "out_g = x.");
        assert_eq!(labels(&gen_g2), vec!["top_f"]);

        // Interface modport filtering applies to nested member chains (`bus.vis_pkt.` vs `bus.hid_pkt.`).
        let vis_fields = run_in(FileId(2), top_src, "out_v = bus.vis_pkt.");
        assert_eq!(labels(&vis_fields), vec!["vis_field"]);
        let hid_fields = run_in(FileId(2), top_src, "out_h = bus.hid_pkt.");
        assert!(
            hid_fields.is_empty(),
            "hidden interface member must not leak through modport: {hid_fields:?}"
        );

        // Duplicate module name `tb` across files resolves against the active file (`tb2.sv`).
        let tb2_fields = run_in(FileId(4), tb2_src, "assign y = sig.");
        assert_eq!(labels(&tb2_fields), vec!["from_tb2"]);
    }
}
