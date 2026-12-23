use std::{collections::HashSet, path::Path};

use astli::{
    parse::SyntaxTree,
    syntax::{
        SyntaxKind, SyntaxNode, SyntaxToken,
        ast::{self, AstNode},
    },
};
use text_size::{TextRange, TextSize};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvModuleSummary {
    pub name: String,
    pub name_range: TextRange,
    pub instances: Vec<SvInstanceSummary>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvInstanceSummary {
    pub module_name: String,
    pub instance_name: String,
    pub array_dims: Vec<String>,
    pub range: TextRange,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvOutlineKind {
    Module,
    Interface,
    Package,
    PortInput,
    PortOutput,
    PortInOut,
    Port,
    Parameter,
    Localparam,
    Instance,
    Always,
    Function,
    Task,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvOutlineNode {
    pub name: String,
    pub detail: Option<String>,
    pub kind: SvOutlineKind,
    pub range: TextRange,
    pub children: Vec<SvOutlineNode>,
}

pub fn extract_module_summaries(path: &Path, text: &str) -> Vec<SvModuleSummary> {
    let tree = SyntaxTree::parse(path.to_owned(), text.to_owned());
    let Some(file) = ast::SourceFile::cast(tree.root().clone()) else {
        return Vec::new();
    };
    let mut modules = Vec::new();
    for item in file.items() {
        if let ast::Item::ModuleDecl(module) = item
            && let Some(summary) = extract_module_summary(&module)
        {
            modules.push(summary);
        }
    }
    modules
}

pub fn extract_outline(path: &Path, text: &str) -> Vec<SvOutlineNode> {
    let tree = SyntaxTree::parse(path.to_owned(), text.to_owned());
    let Some(file) = ast::SourceFile::cast(tree.root().clone()) else {
        return Vec::new();
    };
    let mut nodes = Vec::new();
    for item in file.items() {
        match item {
            ast::Item::ModuleDecl(module) => {
                if let Some(node) = outline_module(&module) {
                    nodes.push(node);
                }
            }
            ast::Item::InterfaceDecl(interface) => {
                if let Some(node) = outline_interface(&interface) {
                    nodes.push(node);
                }
            }
            ast::Item::PackageDecl(package) => {
                if let Some(node) = outline_package(&package) {
                    nodes.push(node);
                }
            }
            ast::Item::ParamDecl(param) => {
                collect_param_decl(&param, &mut nodes);
            }
            ast::Item::FunctionDecl(function) => {
                if let Some(node) = outline_function(&function) {
                    nodes.push(node);
                }
            }
            ast::Item::TaskDecl(task) => {
                if let Some(node) = outline_task(&task) {
                    nodes.push(node);
                }
            }
            _ => {}
        }
    }
    nodes
}

fn convert_range(range: TextRange) -> TextRange {
    TextRange::new(
        TextSize::from(u32::from(range.start())),
        TextSize::from(u32::from(range.end())),
    )
}

fn clean_ident(token: &SyntaxToken) -> String {
    let text = token.text().trim();
    text.strip_prefix('\\').unwrap_or(text).to_owned()
}

fn type_ref_name(type_ref: &ast::TypeRef) -> Option<String> {
    let token = type_ref
        .syntax()
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| matches!(token.kind(), SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT))?;
    Some(clean_ident(&token))
}

fn dimension_strings(dims: impl Iterator<Item = ast::Dimension>) -> Vec<String> {
    dims.filter_map(|dim| {
        let raw = dim.syntax().text().to_string();
        let trimmed = raw.trim();
        let inner = trimmed
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or(trimmed)
            .trim();
        (!inner.is_empty()).then(|| inner.to_owned())
    })
    .collect()
}

fn extract_module_summary(module: &ast::ModuleDecl) -> Option<SvModuleSummary> {
    let name_token = module.name()?;
    let mut instances = Vec::new();
    for item in module.items() {
        collect_item_instances(&item, &mut instances);
    }
    Some(SvModuleSummary {
        name: clean_ident(&name_token),
        name_range: convert_range(name_token.text_range()),
        instances,
    })
}

fn collect_item_instances(item: &ast::Item, out: &mut Vec<SvInstanceSummary>) {
    match item {
        ast::Item::Instantiation(inst) => {
            let Some(module_name) = inst.type_ref().as_ref().and_then(type_ref_name) else {
                return;
            };
            for instance in inst.instances() {
                let Some(name_token) = instance.name() else {
                    continue;
                };
                out.push(SvInstanceSummary {
                    module_name: module_name.clone(),
                    instance_name: clean_ident(&name_token),
                    array_dims: dimension_strings(instance.dimensions()),
                    range: convert_range(name_token.text_range()),
                });
            }
        }
        ast::Item::GenerateRegion(region) => {
            for child in region.items() {
                collect_item_instances(&child, out);
            }
        }
        ast::Item::Block(block) => {
            for child in block.items() {
                collect_item_instances(&child, out);
            }
        }
        ast::Item::IfStmt(if_stmt) => {
            for child in if_stmt.syntax().children().filter_map(ast::Item::cast) {
                collect_item_instances(&child, out);
            }
        }
        ast::Item::ForStmt(for_stmt) => {
            for child in for_stmt.syntax().children().filter_map(ast::Item::cast) {
                collect_item_instances(&child, out);
            }
        }
        ast::Item::CaseStmt(case_stmt) => {
            for case_item in case_stmt.case_items() {
                if let Some(child) = case_item.item() {
                    collect_item_instances(&child, out);
                }
            }
        }
        ast::Item::LabeledStmt(labeled) => {
            if let Some(child) = labeled.item() {
                collect_item_instances(&child, out);
            }
        }
        _ => {}
    }
}

fn outline_module(module: &ast::ModuleDecl) -> Option<SvOutlineNode> {
    let name_token = module.name()?;
    let mut children = Vec::new();
    let mut seen_ports = HashSet::new();

    if let Some(params) = module.param_port_list() {
        for param in params.param_decls() {
            collect_param_decl(&param, &mut children);
        }
    }

    if let Some(port_list) = module.port_list() {
        let mut inherited_direction: Option<SvOutlineKind> = None;
        for port in port_list.ports() {
            let explicit_dir = port_direction_kind(port.syntax());
            if explicit_dir.is_some() {
                inherited_direction = explicit_dir;
            }
            let kind = explicit_dir
                .or(inherited_direction)
                .unwrap_or(SvOutlineKind::Port);
            let Some(declarator) = port.declarator() else {
                continue;
            };
            let Some(port_name) = declarator.name() else {
                continue;
            };
            let name = clean_ident(&port_name);
            let detail = port_width_detail(port.data_type().as_ref(), &declarator);
            // If no direction was present on any ANSI port so far, this may be a
            // non-ANSI port list; let body PortDecls replace/enrich it below.
            if inherited_direction.is_some() {
                seen_ports.insert(name.clone());
                children.push(SvOutlineNode {
                    name,
                    detail,
                    kind,
                    range: convert_range(port_name.text_range()),
                    children: Vec::new(),
                });
            }
        }
    }

    for item in module.items() {
        collect_outline_item(&item, &mut seen_ports, &mut children);
    }

    // Fallback for non-ANSI modules that had ports in the header without PortDecls
    if let Some(port_list) = module.port_list() {
        for port in port_list.ports() {
            if let Some(declarator) = port.declarator()
                && let Some(port_name) = declarator.name()
            {
                let name = clean_ident(&port_name);
                if seen_ports.insert(name.clone()) {
                    children.push(SvOutlineNode {
                        name,
                        detail: None,
                        kind: SvOutlineKind::Port,
                        range: convert_range(port_name.text_range()),
                        children: Vec::new(),
                    });
                }
            }
        }
    }

    Some(SvOutlineNode {
        name: clean_ident(&name_token),
        detail: None,
        kind: SvOutlineKind::Module,
        range: convert_range(name_token.text_range()),
        children,
    })
}

fn outline_interface(interface: &ast::InterfaceDecl) -> Option<SvOutlineNode> {
    let name_token = interface.name()?;
    let mut children = Vec::new();
    let mut seen_ports = HashSet::new();
    if let Some(params) = interface.param_port_list() {
        for param in params.param_decls() {
            collect_param_decl(&param, &mut children);
        }
    }
    for item in interface.items() {
        collect_outline_item(&item, &mut seen_ports, &mut children);
    }
    Some(SvOutlineNode {
        name: clean_ident(&name_token),
        detail: None,
        kind: SvOutlineKind::Interface,
        range: convert_range(name_token.text_range()),
        children,
    })
}

fn outline_package(package: &ast::PackageDecl) -> Option<SvOutlineNode> {
    let name_token = package.name()?;
    let mut children = Vec::new();
    let mut seen_ports = HashSet::new();
    for item in package.items() {
        collect_outline_item(&item, &mut seen_ports, &mut children);
    }
    Some(SvOutlineNode {
        name: clean_ident(&name_token),
        detail: None,
        kind: SvOutlineKind::Package,
        range: convert_range(name_token.text_range()),
        children,
    })
}

fn collect_outline_item(
    item: &ast::Item,
    seen_ports: &mut HashSet<String>,
    out: &mut Vec<SvOutlineNode>,
) {
    match item {
        ast::Item::ParamDecl(param) => {
            collect_param_decl(param, out);
        }
        ast::Item::PortDecl(port_decl) => {
            let kind = port_decl
                .direction()
                .map(|token| match token.kind() {
                    SyntaxKind::INPUT_KW => SvOutlineKind::PortInput,
                    SyntaxKind::OUTPUT_KW => SvOutlineKind::PortOutput,
                    SyntaxKind::INOUT_KW => SvOutlineKind::PortInOut,
                    _ => SvOutlineKind::Port,
                })
                .unwrap_or(SvOutlineKind::Port);
            for declarator in port_decl.declarators() {
                let Some(name_token) = declarator.name() else {
                    continue;
                };
                let name = clean_ident(&name_token);
                seen_ports.insert(name.clone());
                let detail = port_width_detail(port_decl.data_type().as_ref(), &declarator);
                out.push(SvOutlineNode {
                    name,
                    detail,
                    kind,
                    range: convert_range(name_token.text_range()),
                    children: Vec::new(),
                });
            }
        }
        ast::Item::Instantiation(inst) => {
            let Some(module_name) = inst.type_ref().as_ref().and_then(type_ref_name) else {
                return;
            };
            for instance in inst.instances() {
                let Some(name_token) = instance.name() else {
                    continue;
                };
                let dims = dimension_strings(instance.dimensions());
                let name = if dims.is_empty() {
                    clean_ident(&name_token)
                } else {
                    format!("{} [{}]", clean_ident(&name_token), dims.join("]["))
                };
                out.push(SvOutlineNode {
                    name,
                    detail: Some(format!(": {module_name}")),
                    kind: SvOutlineKind::Instance,
                    range: convert_range(name_token.text_range()),
                    children: Vec::new(),
                });
            }
        }
        ast::Item::ProceduralBlock(proc_block) => {
            if let Some(keyword) = proc_block.keyword() {
                let name = keyword.text().to_owned();
                let detail = procedural_block_detail(proc_block);
                out.push(SvOutlineNode {
                    name,
                    detail,
                    kind: SvOutlineKind::Always,
                    range: convert_range(keyword.text_range()),
                    children: Vec::new(),
                });
            }
        }
        ast::Item::FunctionDecl(function) => {
            if let Some(node) = outline_function(function) {
                out.push(node);
            }
        }
        ast::Item::TaskDecl(task) => {
            if let Some(node) = outline_task(task) {
                out.push(node);
            }
        }
        ast::Item::GenerateRegion(region) => {
            for child in region.items() {
                collect_outline_item(&child, seen_ports, out);
            }
        }
        ast::Item::Block(block) => {
            for child in block.items() {
                collect_outline_item(&child, seen_ports, out);
            }
        }
        ast::Item::IfStmt(if_stmt) => {
            for child in if_stmt.syntax().children().filter_map(ast::Item::cast) {
                collect_outline_item(&child, seen_ports, out);
            }
        }
        ast::Item::ForStmt(for_stmt) => {
            for child in for_stmt.syntax().children().filter_map(ast::Item::cast) {
                collect_outline_item(&child, seen_ports, out);
            }
        }
        ast::Item::CaseStmt(case_stmt) => {
            for case_item in case_stmt.case_items() {
                if let Some(child) = case_item.item() {
                    collect_outline_item(&child, seen_ports, out);
                }
            }
        }
        ast::Item::LabeledStmt(labeled) => {
            if let Some(child) = labeled.item() {
                collect_outline_item(&child, seen_ports, out);
            }
        }
        _ => {}
    }
}

fn collect_param_decl(param: &ast::ParamDecl, out: &mut Vec<SvOutlineNode>) {
    let kind = match param.keyword().map(|token| token.kind()) {
        Some(SyntaxKind::LOCALPARAM_KW) => SvOutlineKind::Localparam,
        _ => SvOutlineKind::Parameter,
    };
    for declarator in param.declarators() {
        let Some(name_token) = declarator.name() else {
            continue;
        };
        out.push(SvOutlineNode {
            name: clean_ident(&name_token),
            detail: None,
            kind,
            range: convert_range(name_token.text_range()),
            children: Vec::new(),
        });
    }
}

fn port_direction_kind(port_syntax: &SyntaxNode) -> Option<SvOutlineKind> {
    port_syntax
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .find_map(|token| match token.kind() {
            SyntaxKind::INPUT_KW => Some(SvOutlineKind::PortInput),
            SyntaxKind::OUTPUT_KW => Some(SvOutlineKind::PortOutput),
            SyntaxKind::INOUT_KW => Some(SvOutlineKind::PortInOut),
            _ => None,
        })
}

fn port_width_detail(
    data_type: Option<&ast::DataType>,
    declarator: &ast::Declarator,
) -> Option<String> {
    let mut dims = Vec::new();
    if let Some(data_type) = data_type {
        for dim in data_type
            .syntax()
            .descendants()
            .filter_map(ast::Dimension::cast)
        {
            let text = dim.syntax().text().to_string();
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                dims.push(trimmed.to_owned());
            }
        }
    }
    for dim in declarator.dimensions() {
        let text = dim.syntax().text().to_string();
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            dims.push(trimmed.to_owned());
        }
    }
    (!dims.is_empty()).then(|| dims.join(""))
}

fn procedural_block_detail(proc_block: &ast::ProceduralBlock) -> Option<String> {
    let body = proc_block.body()?;
    let ast::Item::TimingStmt(timing) = body else {
        return None;
    };
    let text = timing.syntax().text().to_string();
    let first_line = text.lines().next()?.trim();
    // Keep only the sensitivity header before `begin` or statement body
    let header = first_line
        .split("begin")
        .next()
        .unwrap_or(first_line)
        .trim();
    if header.starts_with('@') && !header.is_empty() && header.len() <= 40 {
        Some(header.to_owned())
    } else {
        None
    }
}

fn callable_name(syntax: &SyntaxNode) -> Option<SyntaxToken> {
    let mut last_ident = None;
    for element in syntax.children_with_tokens() {
        match element {
            astli::syntax::SyntaxElement::Token(token) => match token.kind() {
                SyntaxKind::L_PAREN | SyntaxKind::SEMICOLON => break,
                SyntaxKind::IDENT | SyntaxKind::ESCAPED_IDENT => last_ident = Some(token),
                _ => {}
            },
            astli::syntax::SyntaxElement::Node(node) => {
                if node.kind() == SyntaxKind::PORT_LIST {
                    break;
                }
            }
        }
    }
    last_ident
}

fn outline_function(function: &ast::FunctionDecl) -> Option<SvOutlineNode> {
    let name_token = callable_name(function.syntax())?;
    Some(SvOutlineNode {
        name: clean_ident(&name_token),
        detail: None,
        kind: SvOutlineKind::Function,
        range: convert_range(name_token.text_range()),
        children: Vec::new(),
    })
}

fn outline_task(task: &ast::TaskDecl) -> Option<SvOutlineNode> {
    let name_token = callable_name(task.syntax())?;
    Some(SvOutlineNode {
        name: clean_ident(&name_token),
        detail: None,
        kind: SvOutlineKind::Task,
        range: convert_range(name_token.text_range()),
        children: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{SvOutlineKind, extract_module_summaries, extract_outline};

    #[test]
    fn extracts_sv_module_summaries_including_arrayed_and_generated_instances() {
        let src = r#"
module top #(parameter WIDTH = 8) (
    input logic clk,
    output logic [WIDTH-1:0] out
);
    localparam COUNT = 2;
    sub_mod #(.W(WIDTH)) u_sub (.clk(clk));
    counter u_cnt [COUNT-1:0] (.clk(clk));
    generate
        if (WIDTH > 4) begin : gen_extra
            extra_mod u_extra (.clk(clk));
        end
    endgenerate
endmodule
"#;
        let summaries = extract_module_summaries(Path::new("top.sv"), src);
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].name, "top");
        assert_eq!(summaries[0].instances.len(), 3);
        assert_eq!(summaries[0].instances[0].module_name, "sub_mod");
        assert_eq!(summaries[0].instances[0].instance_name, "u_sub");
        assert!(summaries[0].instances[0].array_dims.is_empty());

        assert_eq!(summaries[0].instances[1].module_name, "counter");
        assert_eq!(summaries[0].instances[1].instance_name, "u_cnt");
        assert_eq!(summaries[0].instances[1].array_dims, vec!["COUNT-1:0"]);

        assert_eq!(summaries[0].instances[2].module_name, "extra_mod");
        assert_eq!(summaries[0].instances[2].instance_name, "u_extra");
    }

    #[test]
    fn extracts_sv_outline_for_ansi_and_non_ansi_modules() {
        let src = r#"
module alu #(parameter WIDTH = 8) (
    input logic clk,
    input logic [WIDTH-1:0] a, b,
    output logic [WIDTH-1:0] y
);
    localparam ZERO = 0;
    adder u_add (.a(a), .b(b));

    function automatic logic [WIDTH-1:0] invert(input logic [WIDTH-1:0] x);
        return ~x;
    endfunction

    always_ff @(posedge clk) begin
        y <= a + b;
    end

    always_comb begin
        // comb
    end
endmodule

module legacy(clk, led);
    input clk;
    output [7:0] led;
endmodule
"#;
        let outline = extract_outline(Path::new("alu.sv"), src);
        assert_eq!(outline.len(), 2);
        let alu = &outline[0];
        assert_eq!(alu.name, "alu");
        assert_eq!(alu.kind, SvOutlineKind::Module);

        let kinds_and_names: Vec<(SvOutlineKind, &str)> = alu
            .children
            .iter()
            .map(|c| (c.kind, c.name.as_str()))
            .collect();
        assert_eq!(
            kinds_and_names,
            vec![
                (SvOutlineKind::Parameter, "WIDTH"),
                (SvOutlineKind::PortInput, "clk"),
                (SvOutlineKind::PortInput, "a"),
                (SvOutlineKind::PortInput, "b"),
                (SvOutlineKind::PortOutput, "y"),
                (SvOutlineKind::Localparam, "ZERO"),
                (SvOutlineKind::Instance, "u_add"),
                (SvOutlineKind::Function, "invert"),
                (SvOutlineKind::Always, "always_ff"),
                (SvOutlineKind::Always, "always_comb"),
            ]
        );
        assert_eq!(alu.children[8].detail.as_deref(), Some("@(posedge clk)"));

        let legacy = &outline[1];
        assert_eq!(legacy.name, "legacy");
        let legacy_ports: Vec<(SvOutlineKind, &str)> = legacy
            .children
            .iter()
            .map(|c| (c.kind, c.name.as_str()))
            .collect();
        assert_eq!(
            legacy_ports,
            vec![
                (SvOutlineKind::PortInput, "clk"),
                (SvOutlineKind::PortOutput, "led"),
            ]
        );
    }
}
