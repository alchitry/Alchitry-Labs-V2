use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use alchitry_diagnostics::FileId;
use astli::{
    parse::SyntaxTree,
    sema::{Design, Resolution, ScopeKind, SiteKind, Sites, SymbolKind, SymbolRef},
    syntax::{
        SyntaxKind, SyntaxNode, SyntaxToken,
        ast::{self, AstNode},
    },
    text::Origins,
};
use text_size::{TextRange, TextSize};

use crate::{enclosing_definition_name, occurrence_location, unresolved_formal_side};

/// Local probe target resolved inside a SystemVerilog module.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SvLocalProbeKind {
    /// Own port, module-level net (`wire`), or module-level variable (`logic`/`reg`/etc.).
    OwnSignal(String),
    /// Named/implicit port on a child module instantiation inside the enclosing module.
    ChildPort { instance: String, port: String },
}

/// Probe target hit at a source offset inside a SystemVerilog file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvProbeHit {
    pub module_name: String,
    pub kind: SvLocalProbeKind,
}

/// Pre-computed semantic probe site extracted from `astli::sema::Sites`
/// (macro- and include-aware) for instant cursor lookup in the editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvProbeSite {
    pub file: FileId,
    pub range: TextRange,
    pub module_name: String,
    pub kind: SvLocalProbeKind,
}

/// Extracts semantic probe sites from an analyzed `astli::sema::Design` using `Sites`.
pub(crate) fn extract_probe_sites(
    design: &Design,
    origins: &Origins,
    adapter_file_ids: &[FileId],
    skip_files: &HashSet<FileId>,
    source_by_path: &HashMap<PathBuf, FileId>,
    text_by_path: &HashMap<PathBuf, &str>,
) -> Vec<SvProbeSite> {
    let mut sites_out = Vec::new();
    for (index, (design_file, hir)) in design.files().enumerate() {
        if adapter_file_ids
            .get(index)
            .is_some_and(|file| skip_files.contains(file))
        {
            continue;
        }
        for site in Sites::new(design, design_file, origins).iter() {
            let spelled = origins.spelled(site.span);
            let text = origins.slice(spelled);
            let Some((file, range)) =
                occurrence_location(spelled, text, origins, source_by_path, text_by_path)
            else {
                continue;
            };
            let hit = match site.kind {
                SiteKind::Declaration(sym_ref) => probe_hit_for_symbol(design, sym_ref),
                SiteKind::Use(_, Resolution::Declared(sym_ref)) => {
                    probe_hit_for_symbol(design, sym_ref)
                }
                SiteKind::Formal { instance, formal } => {
                    let is_param = match formal {
                        Some(fref) => matches!(design.symbol(fref).kind, SymbolKind::Parameter(_)),
                        None => {
                            unresolved_formal_side(hir, instance, spelled, origins).unwrap_or(true)
                        }
                    };
                    if is_param {
                        None
                    } else {
                        let inst_ref = SymbolRef {
                            file: design_file,
                            symbol: instance,
                        };
                        let inst_sym = &hir[instance];
                        let inst_name = inst_sym.name.text.to_string();
                        enclosing_definition_name(design, inst_ref).and_then(|module_name| {
                            let port = text.trim_start_matches('\\').to_owned();
                            (!inst_name.is_empty() && !port.is_empty()).then_some(SvProbeHit {
                                module_name,
                                kind: SvLocalProbeKind::ChildPort {
                                    instance: inst_name,
                                    port,
                                },
                            })
                        })
                    }
                }
                _ => None,
            };

            if let Some(hit) = hit {
                sites_out.push(SvProbeSite {
                    file,
                    range,
                    module_name: hit.module_name,
                    kind: hit.kind,
                });
            }
        }
    }

    sites_out.sort_by_key(|s| (s.file, s.range.start(), s.range.end()));
    sites_out.dedup();
    sites_out
}

fn probe_hit_for_symbol(design: &Design, sym_ref: SymbolRef) -> Option<SvProbeHit> {
    let hir = &design[sym_ref.file];
    let sym = design.symbol(sym_ref);
    let scope = &hir[sym.scope];
    if scope.kind != ScopeKind::Definition {
        return None;
    }
    let is_signal = matches!(
        sym.kind,
        SymbolKind::Port(_) | SymbolKind::Net(_) | SymbolKind::Variable(_)
    );
    if !is_signal {
        return None;
    }
    let module_name = enclosing_definition_name(design, sym_ref)?;
    let name = sym.name.text.to_string();
    if name.is_empty() {
        return None;
    }
    Some(SvProbeHit {
        module_name,
        kind: SvLocalProbeKind::OwnSignal(name),
    })
}

/// Fast single-file CST hit-test for right-clicking a signal in an unsaved/live
/// SystemVerilog editor buffer.
pub fn resolve_sv_probe_at_offset(path: &Path, text: &str, offset: usize) -> Option<SvProbeHit> {
    let tree = SyntaxTree::parse(path.to_owned(), text.to_owned());
    let token = sv_ident_token_at_offset(tree.root(), text, offset)?;
    let ident = clean_ident(&token);
    if ident.is_empty() {
        return None;
    }

    // Find the enclosing `ModuleDecl`.
    let module = token.parent_ancestors().find_map(ast::ModuleDecl::cast)?;
    let module_name = module.name().map(|t| clean_ident(&t))?;
    if module_name.is_empty() {
        return None;
    }

    // Reject clicks on the module's own name or closing label (`endmodule : foo`).
    if module
        .name()
        .is_some_and(|n| n.text_range() == token.text_range())
    {
        return None;
    }
    if let Some(endmod) = module.endmodule_token()
        && token.text_range().start() >= endmod.text_range().end()
    {
        return None;
    }

    let parent = token.parent()?;

    // 1. Named/implicit port connection on a child instantiation: `.port(expr)` or `.port`
    if let Some(arg) = ast::Arg::cast(parent.clone())
        && arg.dot_token().is_some()
        && arg
            .name()
            .is_some_and(|n| n.text_range() == token.text_range())
    {
        // Make sure this ArgList belongs to an `ast::Instance` (port connections),
        // NOT `ast::Instantiation` (parameter overrides `#(.W(8))`).
        let arg_list = arg.syntax().parent().and_then(ast::ArgList::cast)?;
        if let Some(instance) = arg_list.syntax().parent().and_then(ast::Instance::cast)
            && let Some(inst_name) = instance.name().map(|n| clean_ident(&n))
            && !inst_name.is_empty()
        {
            return Some(SvProbeHit {
                module_name,
                kind: SvLocalProbeKind::ChildPort {
                    instance: inst_name,
                    port: ident,
                },
            });
        }
        return None;
    }

    // 2. Reject module/instance names, type refs, parameters, typedefs, genvars, enum decls.
    if ast::Instance::can_cast(parent.kind())
        || ast::TypeRef::can_cast(parent.kind())
        || ast::ParamDecl::can_cast(parent.kind())
        || ast::Typedef::can_cast(parent.kind())
    {
        return None;
    }
    for anc in token.parent_ancestors() {
        match anc.kind() {
            SyntaxKind::PARAM_DECL
            | SyntaxKind::PARAM_PORT_LIST
            | SyntaxKind::TYPEDEF
            | SyntaxKind::IMPORT_DECL
            | SyntaxKind::ENUM_VARIANT => return None,
            SyntaxKind::MODULE_DECL => break,
            _ => {}
        }
    }

    // 3. Reject method/function/task calls (`state.next()`, `arr.size()`, `foo(x)`).
    if next_non_trivia(&token).is_some_and(|tok| tok.kind() == SyntaxKind::L_PAREN) {
        return None;
    }

    // 4. Reject package/scope right-hand side (`pkg::item`), and resolve struct member chains (`pkt.hdr`, `pkt.a.b`).
    let (root_ident, target_path) = match resolve_member_chain(&token) {
        MemberChain::ScopeRhs => return None,
        MemberChain::Plain => (ident.clone(), ident),
        MemberChain::FieldChain { root, full_path } => (root, full_path),
    };

    // 5. Reject if shadowed by an enclosing procedural block / function / task / for-loop local decl.
    if is_shadowed_by_local_sv_decl(&token, &root_ident) {
        return None;
    }

    // 6. Collect module-level declared ports/nets/variables and confirm the root signal is one of them.
    let module_signals = collect_module_signal_names(&module);
    if module_signals.contains(&root_ident) {
        return Some(SvProbeHit {
            module_name,
            kind: SvLocalProbeKind::OwnSignal(target_path),
        });
    }

    None
}

fn sv_ident_token_at_offset(syntax: &SyntaxNode, text: &str, offset: usize) -> Option<SyntaxToken> {
    let mut clamped = offset.min(text.len());
    while clamped > 0 && !text.is_char_boundary(clamped) {
        clamped -= 1;
    }
    let pos = TextSize::from(clamped.min(u32::MAX as usize) as u32);
    let mut found = None;
    for tok in syntax.token_at_offset(pos) {
        if matches!(tok.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
            found = Some(tok);
        }
    }
    found
}

fn clean_ident(token: &SyntaxToken) -> String {
    let text = token.text().trim();
    text.strip_prefix('\\').unwrap_or(text).to_owned()
}

enum MemberChain {
    Plain,
    ScopeRhs,
    FieldChain { root: String, full_path: String },
}

fn prev_non_trivia(token: &SyntaxToken) -> Option<SyntaxToken> {
    let mut prev = token.prev_token();
    while let Some(tok) = prev {
        if !tok.kind().is_trivia() {
            return Some(tok);
        }
        prev = tok.prev_token();
    }
    None
}

fn next_non_trivia(token: &SyntaxToken) -> Option<SyntaxToken> {
    let mut next = token.next_token();
    while let Some(tok) = next {
        if !tok.kind().is_trivia() {
            return Some(tok);
        }
        next = tok.next_token();
    }
    None
}

fn resolve_member_chain(token: &SyntaxToken) -> MemberChain {
    let Some(first_prev) = prev_non_trivia(token) else {
        return MemberChain::Plain;
    };
    if first_prev.kind() == SyntaxKind::COLON_COLON {
        return MemberChain::ScopeRhs;
    }
    if first_prev.kind() != SyntaxKind::DOT {
        return MemberChain::Plain;
    }

    let mut segments = vec![clean_ident(token)];
    let mut dot = first_prev;
    loop {
        let Some(lhs) = prev_non_trivia(&dot) else {
            return MemberChain::ScopeRhs;
        };
        if !matches!(lhs.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT) {
            return MemberChain::ScopeRhs;
        }
        let seg = clean_ident(&lhs);
        if seg.is_empty() {
            return MemberChain::ScopeRhs;
        }
        segments.push(seg);
        match prev_non_trivia(&lhs) {
            Some(prev) if prev.kind() == SyntaxKind::DOT => {
                dot = prev;
            }
            Some(prev) if prev.kind() == SyntaxKind::COLON_COLON => {
                return MemberChain::ScopeRhs;
            }
            _ => break,
        }
    }

    segments.reverse();
    let root = segments[0].clone();
    let full_path = segments.join(".");
    MemberChain::FieldChain { root, full_path }
}

fn is_shadowed_by_local_sv_decl(token: &SyntaxToken, ident: &str) -> bool {
    for anc in token.parent_ancestors() {
        match anc.kind() {
            SyntaxKind::MODULE_DECL => break,
            SyntaxKind::FUNCTION_DECL
            | SyntaxKind::TASK_DECL
            | SyntaxKind::BLOCK
            | SyntaxKind::FOR_STMT => {
                // Any VarDecl or PortDecl directly inside this procedural/subroutine scope
                // that declares `ident` shadows the module-level signal (or IS the local decl itself).
                for child in anc.children() {
                    if let Some(var_decl) = ast::VarDecl::cast(child.clone()) {
                        for decl in var_decl.declarators() {
                            if decl.name().is_some_and(|n| clean_ident(&n) == ident) {
                                return true;
                            }
                        }
                    } else if let Some(port_decl) = ast::PortDecl::cast(child) {
                        for decl in port_decl.declarators() {
                            if decl.name().is_some_and(|n| clean_ident(&n) == ident) {
                                return true;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    false
}

fn collect_module_signal_names(module: &ast::ModuleDecl) -> HashSet<String> {
    let mut names = HashSet::new();
    let interface_ports: HashSet<String> = crate::library::extract_module_ports(module)
        .into_iter()
        .filter(|p| p.direction == crate::library::SvComponentPortDirection::Interface)
        .map(|p| p.name)
        .collect();
    if let Some(port_list) = module.port_list() {
        for port in port_list.ports() {
            let text = port
                .data_type()
                .map(|d| d.syntax().text().to_string())
                .unwrap_or_default();
            if crate::signals::is_non_packed_type_text(&text) {
                continue;
            }
            if let Some(decl) = port.declarator()
                && decl.dimensions().next().is_none()
                && let Some(tok) = decl.name()
            {
                let name = clean_ident(&tok);
                if !name.is_empty() && !interface_ports.contains(&name) {
                    names.insert(name);
                }
            }
        }
    }
    for item in module.items() {
        match item {
            ast::Item::PortDecl(port_decl) => {
                for decl in port_decl.declarators() {
                    if decl.dimensions().next().is_none()
                        && let Some(tok) = decl.name()
                    {
                        let name = clean_ident(&tok);
                        if !name.is_empty() {
                            names.insert(name);
                        }
                    }
                }
            }
            ast::Item::VarDecl(var_decl) => {
                let text = var_decl
                    .data_type()
                    .map(|d| d.syntax().text().to_string())
                    .unwrap_or_default();
                if crate::signals::is_non_packed_type_text(&text) {
                    continue;
                }
                for decl in var_decl.declarators() {
                    if decl.dimensions().next().is_none()
                        && let Some(tok) = decl.name()
                    {
                        let name = clean_ident(&tok);
                        if !name.is_empty() {
                            names.insert(name);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn hit_at(src: &str, needle: &str, offset_in_needle: usize) -> Option<SvProbeHit> {
        let pos = src.find(needle).expect("needle") + offset_in_needle;
        resolve_sv_probe_at_offset(Path::new("top.sv"), src, pos)
    }

    #[test]
    fn resolves_sv_ports_vars_wires_child_ports_and_rejects_non_signals() {
        let src = r#"
module top #(parameter int WIDTH = 8) (
    input logic clk,
    output logic [WIDTH-1:0] led
);
    localparam int LIMIT = 10;
    logic [WIDTH-1:0] counter;
    wire [3:0] low_nib;
    logic [7:0] ram [0:15];

    sub_mod #(.W(WIDTH)) u_sub (
        .clk(clk),
        .data_out(counter)
    );

    always_ff @(posedge clk) begin
        int local_tmp;
        local_tmp = LIMIT;
        counter <= counter + 1;
    end
    assign low_nib = counter[3:0];
    assign led = counter;
endmodule
"#;

        assert_eq!(
            hit_at(src, "output logic [WIDTH-1:0] led", 26),
            Some(SvProbeHit {
                module_name: "top".into(),
                kind: SvLocalProbeKind::OwnSignal("led".into()),
            })
        );
        assert_eq!(
            hit_at(src, "logic [WIDTH-1:0] counter;", 20),
            Some(SvProbeHit {
                module_name: "top".into(),
                kind: SvLocalProbeKind::OwnSignal("counter".into()),
            })
        );
        assert_eq!(
            hit_at(src, "assign low_nib = counter[3:0]", 8),
            Some(SvProbeHit {
                module_name: "top".into(),
                kind: SvLocalProbeKind::OwnSignal("low_nib".into()),
            })
        );
        // Child port name vs actual expression
        assert_eq!(
            hit_at(src, ".data_out(counter)", 2),
            Some(SvProbeHit {
                module_name: "top".into(),
                kind: SvLocalProbeKind::ChildPort {
                    instance: "u_sub".into(),
                    port: "data_out".into(),
                },
            })
        );
        assert_eq!(
            hit_at(src, ".data_out(counter)", 12),
            Some(SvProbeHit {
                module_name: "top".into(),
                kind: SvLocalProbeKind::OwnSignal("counter".into()),
            })
        );

        // Non-signals rejected: param override, localparam, unpacked array, procedural local, module name, inst name
        assert!(hit_at(src, ".W(WIDTH)", 1).is_none());
        assert!(hit_at(src, "localparam int LIMIT", 16).is_none());
        assert!(hit_at(src, "logic [7:0] ram [0:15]", 13).is_none());
        assert!(hit_at(src, "int local_tmp;", 5).is_none());
        assert!(hit_at(src, "local_tmp = LIMIT", 2).is_none());
        assert!(hit_at(src, "module top", 8).is_none());
        assert!(hit_at(src, "u_sub (", 1).is_none());
    }

    #[test]
    fn resolves_packed_struct_member_chains_and_rejects_package_scope_rhs() {
        let src = r#"
module top (
    input logic clk,
    output logic [3:0] out_hdr
);
    typedef struct packed {
        logic [3:0] tag;
    } inner_t;
    typedef struct packed {
        inner_t inner;
        logic [3:0] hdr;
    } pkt_t;

    pkt_t pkt;

    always_ff @(posedge clk) begin
        pkt.hdr <= my_pkg::INIT_HDR;
        pkt.inner.tag <= pkt.hdr;
    end
    assign out_hdr = pkt.inner.tag;
endmodule
"#;
        assert_eq!(
            hit_at(src, "pkt.hdr <=", 5),
            Some(SvProbeHit {
                module_name: "top".into(),
                kind: SvLocalProbeKind::OwnSignal("pkt.hdr".into()),
            })
        );
        assert_eq!(
            hit_at(src, "pkt.inner.tag <=", 5),
            Some(SvProbeHit {
                module_name: "top".into(),
                kind: SvLocalProbeKind::OwnSignal("pkt.inner".into()),
            })
        );
        assert_eq!(
            hit_at(src, "pkt.inner.tag <=", 11),
            Some(SvProbeHit {
                module_name: "top".into(),
                kind: SvLocalProbeKind::OwnSignal("pkt.inner.tag".into()),
            })
        );
        assert!(hit_at(src, "my_pkg::INIT_HDR", 10).is_none());
    }

    #[test]
    fn rejects_method_calls_and_interface_ports() {
        let src = r#"
module top (
    input logic clk,
    bus_if.master bus,
    interface.slave generic_bus
);
    typedef enum logic [1:0] { IDLE, RUN } state_t;
    state_t state;
    always_ff @(posedge clk) begin
        if (bus.valid && generic_bus.ready)
            state <= state.next();
    end
endmodule
"#;
        // Method call `state.next()` must NOT resolve as `OwnSignal("state.next")`.
        assert!(hit_at(src, "state.next()", 7).is_none());
        // Interface ports `bus.valid` and `generic_bus.ready` must NOT resolve as own signals.
        assert!(hit_at(src, "bus.valid", 5).is_none());
        assert!(hit_at(src, "generic_bus.ready", 13).is_none());
        // Plain `state` still resolves.
        assert_eq!(
            hit_at(src, "state <=", 1),
            Some(SvProbeHit {
                module_name: "top".into(),
                kind: SvLocalProbeKind::OwnSignal("state".into()),
            })
        );
    }
}
