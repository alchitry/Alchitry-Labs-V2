use std::path::Path;

use astli::{
    parse::SyntaxTree,
    syntax::{
        SyntaxKind, SyntaxToken,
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

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::extract_module_summaries;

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
}
