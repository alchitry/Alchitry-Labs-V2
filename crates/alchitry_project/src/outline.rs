use std::path::Path;

use acf_syntax::{ast as acf_ast, ast::AstNode as AcfAstNode};
use lucid_syntax::{SyntaxKind as LucidKind, ast as lucid_ast};
use sv_adapter::{SvOutlineKind, SvOutlineNode};
use text_size::{TextRange, TextSize};

use crate::Language;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutlineKind {
    Module,
    Global,
    Interface,
    Package,
    Parameter,
    Localparam,
    PortInput,
    PortOutput,
    PortInOut,
    Port,
    Const,
    Signal,
    Dff,
    Fsm,
    State,
    Struct,
    Field,
    Instance,
    Always,
    Function,
    Task,
    Class,
    Test,
    Pin,
    Clock,
    Block,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineItem {
    pub name: String,
    pub detail: Option<String>,
    pub kind: OutlineKind,
    pub range: TextRange,
    pub children: Vec<OutlineItem>,
}

/// Extracts a structured symbol outline for a single source, constraint, or testbench file.
pub fn extract_file_outline(language: Language, path: &Path, text: &str) -> Vec<OutlineItem> {
    match language {
        Language::Lucid => extract_lucid_outline(text),
        Language::SystemVerilog | Language::SystemVerilogHeader => {
            sv_adapter::extract_outline(path, text)
                .into_iter()
                .map(convert_sv_outline)
                .collect()
        }
        Language::Acf => extract_acf_outline(text),
        Language::Python => extract_python_outline(text),
        Language::NativeConstraint(_) | Language::Alp | Language::Xci => Vec::new(),
    }
}

fn convert_sv_outline(node: SvOutlineNode) -> OutlineItem {
    let kind = match node.kind {
        SvOutlineKind::Module => OutlineKind::Module,
        SvOutlineKind::Interface => OutlineKind::Interface,
        SvOutlineKind::Package => OutlineKind::Package,
        SvOutlineKind::PortInput => OutlineKind::PortInput,
        SvOutlineKind::PortOutput => OutlineKind::PortOutput,
        SvOutlineKind::PortInOut => OutlineKind::PortInOut,
        SvOutlineKind::Port => OutlineKind::Port,
        SvOutlineKind::Parameter => OutlineKind::Parameter,
        SvOutlineKind::Localparam => OutlineKind::Localparam,
        SvOutlineKind::Instance => OutlineKind::Instance,
        SvOutlineKind::Always => OutlineKind::Always,
        SvOutlineKind::Function => OutlineKind::Function,
        SvOutlineKind::Task => OutlineKind::Task,
    };
    OutlineItem {
        name: node.name,
        detail: node.detail,
        kind,
        range: node.range,
        children: node.children.into_iter().map(convert_sv_outline).collect(),
    }
}

fn format_lucid_width(width: Option<lucid_ast::SignalWidth>) -> Option<String> {
    let width = width?;
    let text = width.syntax().text().to_string();
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn extract_lucid_outline(text: &str) -> Vec<OutlineItem> {
    let parsed = lucid_syntax::parse(text);
    let mut items = Vec::new();
    for item in parsed.tree().items() {
        match item {
            lucid_ast::Item::Global(global) => {
                let Some(name_node) = global.name() else {
                    continue;
                };
                let name = name_node.text();
                if name.is_empty() {
                    continue;
                }
                let mut children = Vec::new();
                for stat in global.stats() {
                    match stat {
                        lucid_ast::GlobalStat::Const(c) => {
                            if let Some(item) = outline_lucid_const(&c) {
                                children.push(item);
                            }
                        }
                        lucid_ast::GlobalStat::Enum(e) => {
                            if let Some(item) = outline_lucid_enum(&e) {
                                children.push(item);
                            }
                        }
                        lucid_ast::GlobalStat::Struct(s) => {
                            if let Some(item) = outline_lucid_struct(&s) {
                                children.push(item);
                            }
                        }
                    }
                }
                items.push(OutlineItem {
                    name,
                    detail: None,
                    kind: OutlineKind::Global,
                    range: name_node.syntax().text_range(),
                    children,
                });
            }
            lucid_ast::Item::Module(module) => {
                let Some(name_node) = module.name() else {
                    continue;
                };
                let name = name_node.text();
                if name.is_empty() {
                    continue;
                }
                let mut children = Vec::new();
                if let Some(param_list) = module.param_list() {
                    for param in param_list.params() {
                        let Some(pname) = param.name() else {
                            continue;
                        };
                        let text = pname.text();
                        if text.is_empty() {
                            continue;
                        }
                        let detail = param
                            .default()
                            .and_then(|d| d.expr())
                            .map(|expr| format!("= {}", expr.syntax().text().to_string().trim()));
                        children.push(OutlineItem {
                            name: text,
                            detail,
                            kind: OutlineKind::Parameter,
                            range: pname.syntax().text_range(),
                            children: Vec::new(),
                        });
                    }
                }
                if let Some(port_list) = module.port_list() {
                    for port in port_list.ports() {
                        let Some(pname) = port.name() else {
                            continue;
                        };
                        let text = pname.text();
                        if text.is_empty() {
                            continue;
                        }
                        let kind = match port
                            .direction()
                            .and_then(|dir| dir.token())
                            .map(|tok| tok.kind())
                        {
                            Some(LucidKind::INPUT_KW) => OutlineKind::PortInput,
                            Some(LucidKind::OUTPUT_KW) => OutlineKind::PortOutput,
                            Some(LucidKind::INOUT_KW) => OutlineKind::PortInOut,
                            _ => OutlineKind::Port,
                        };
                        children.push(OutlineItem {
                            name: text,
                            detail: format_lucid_width(port.width()),
                            kind,
                            range: pname.syntax().text_range(),
                            children: Vec::new(),
                        });
                    }
                }
                if let Some(body) = module.body() {
                    collect_lucid_body_children(body.syntax(), &mut children);
                }
                items.push(OutlineItem {
                    name,
                    detail: None,
                    kind: OutlineKind::Module,
                    range: name_node.syntax().text_range(),
                    children,
                });
            }
            lucid_ast::Item::HlsModule(module) => {
                let Some(name_node) = module.name() else {
                    continue;
                };
                let name = name_node.text();
                if name.is_empty() {
                    continue;
                }
                let mut children = Vec::new();
                if let Some(param_list) = module.param_list() {
                    for param in param_list.params() {
                        let Some(pname) = param.name() else {
                            continue;
                        };
                        let text = pname.text();
                        if text.is_empty() {
                            continue;
                        }
                        let detail = param
                            .default()
                            .and_then(|d| d.expr())
                            .map(|expr| format!("= {}", expr.syntax().text().to_string().trim()));
                        children.push(OutlineItem {
                            name: text,
                            detail,
                            kind: OutlineKind::Parameter,
                            range: pname.syntax().text_range(),
                            children: Vec::new(),
                        });
                    }
                }
                if let Some(port_list) = module.port_list() {
                    for port in port_list.ports() {
                        let Some(pname) = port.name() else {
                            continue;
                        };
                        let text = pname.text();
                        if text.is_empty() {
                            continue;
                        }
                        let kind = match port
                            .direction()
                            .and_then(|dir| dir.token())
                            .map(|tok| tok.kind())
                        {
                            Some(LucidKind::INPUT_KW) => OutlineKind::PortInput,
                            Some(LucidKind::OUTPUT_KW) => OutlineKind::PortOutput,
                            Some(LucidKind::INOUT_KW) => OutlineKind::PortInOut,
                            _ => OutlineKind::Port,
                        };
                        children.push(OutlineItem {
                            name: text,
                            detail: format_lucid_width(port.width()),
                            kind,
                            range: pname.syntax().text_range(),
                            children: Vec::new(),
                        });
                    }
                }
                if let Some(body) = module.body() {
                    collect_lucid_body_children(body.syntax(), &mut children);
                }
                let detail = if module.is_pipeline() {
                    Some("hls pipeline".to_owned())
                } else {
                    Some("hls module".to_owned())
                };
                items.push(OutlineItem {
                    name,
                    detail,
                    kind: OutlineKind::Module,
                    range: name_node.syntax().text_range(),
                    children,
                });
            }
        }
    }
    items
}

fn collect_lucid_body_children(syntax: &lucid_syntax::SyntaxNode, out: &mut Vec<OutlineItem>) {
    for child in syntax.children() {
        if let Some(c) = lucid_ast::ConstDec::cast(child.clone()) {
            if let Some(item) = outline_lucid_const(&c) {
                out.push(item);
            }
        } else if let Some(s) = lucid_ast::SigDec::cast(child.clone()) {
            if let Some(name) = s.name() {
                let text = name.text();
                if !text.is_empty() {
                    out.push(OutlineItem {
                        name: text,
                        detail: format_lucid_width(s.width()),
                        kind: OutlineKind::Signal,
                        range: name.syntax().text_range(),
                        children: Vec::new(),
                    });
                }
            }
        } else if let Some(v) = lucid_ast::VarDec::cast(child.clone()) {
            if let Some(name) = v.name() {
                let text = name.text();
                if !text.is_empty() {
                    out.push(OutlineItem {
                        name: text,
                        detail: format_lucid_width(v.width()),
                        kind: OutlineKind::Dff,
                        range: name.syntax().text_range(),
                        children: Vec::new(),
                    });
                }
            }
        } else if let Some(m) = lucid_ast::MemDec::cast(child.clone()) {
            if let Some(name) = m.name() {
                let text = name.text();
                if !text.is_empty() {
                    out.push(OutlineItem {
                        name: text,
                        detail: format_lucid_width(m.width()),
                        kind: OutlineKind::Dff,
                        range: name.syntax().text_range(),
                        children: Vec::new(),
                    });
                }
            }
        } else if let Some(d) = lucid_ast::DffDec::cast(child.clone()) {
            if let Some(name) = d.name() {
                let text = name.text();
                if !text.is_empty() {
                    out.push(OutlineItem {
                        name: text,
                        detail: format_lucid_width(d.width()),
                        kind: OutlineKind::Dff,
                        range: name.syntax().text_range(),
                        children: Vec::new(),
                    });
                }
            }
        } else if let Some(e) = lucid_ast::EnumDec::cast(child.clone()) {
            if let Some(item) = outline_lucid_enum(&e) {
                out.push(item);
            }
        } else if let Some(st) = lucid_ast::StructDec::cast(child.clone()) {
            if let Some(item) = outline_lucid_struct(&st) {
                out.push(item);
            }
        } else if let Some(inst) = lucid_ast::ModuleInst::cast(child.clone()) {
            if let Some(item) = outline_lucid_instance(&inst) {
                out.push(item);
            }
        } else if let Some(assign_block) = lucid_ast::AssignBlock::cast(child.clone()) {
            collect_lucid_body_children(assign_block.syntax(), out);
        } else if let Some(always_block) = lucid_ast::AlwaysBlock::cast(child.clone()) {
            let range = always_block
                .syntax()
                .children_with_tokens()
                .filter_map(|el| el.into_token())
                .find(|tok| tok.kind() == LucidKind::ALWAYS_KW)
                .map(|tok| tok.text_range())
                .unwrap_or_else(|| always_block.syntax().text_range());
            let detail = always_block_detail(&always_block);
            out.push(OutlineItem {
                name: "always".to_owned(),
                detail,
                kind: OutlineKind::Always,
                range,
                children: Vec::new(),
            });
        } else if child.kind() == LucidKind::ERROR
            && let Some(item) = outline_lucid_legacy_function(&child)
        {
            out.push(item);
        }
    }
}

fn always_block_detail(always_block: &lucid_ast::AlwaysBlock) -> Option<String> {
    let block = always_block.block()?;
    for stat in block.statements() {
        if let lucid_ast::AlwaysStat::Case(case_stat) = stat
            && let Some(expr) = case_stat.expr()
        {
            let text = expr.syntax().text().to_string();
            let trimmed = text.trim();
            if !trimmed.is_empty() && trimmed.len() <= 28 {
                return Some(format!("case ({trimmed})"));
            }
        }
    }
    None
}

fn outline_lucid_legacy_function(error_node: &lucid_syntax::SyntaxNode) -> Option<OutlineItem> {
    let mut tokens = error_node
        .descendants_with_tokens()
        .filter_map(|el| el.into_token())
        .filter(|tok| !tok.kind().is_trivia() && tok.kind() != LucidKind::NEWLINE);
    let first = tokens.next()?;
    if first.kind() != LucidKind::FUN_KW {
        return None;
    }
    let name_tok = tokens.find(|tok| {
        matches!(
            tok.kind(),
            LucidKind::TYPE_ID | LucidKind::CONST_ID | LucidKind::SPACE_ID | LucidKind::FUNCTION_ID
        )
    })?;
    Some(OutlineItem {
        name: name_tok.text().to_owned(),
        detail: None,
        kind: OutlineKind::Function,
        range: name_tok.text_range(),
        children: Vec::new(),
    })
}

fn outline_lucid_const(c: &lucid_ast::ConstDec) -> Option<OutlineItem> {
    let name = c.name()?;
    let text = name.text();
    if text.is_empty() {
        return None;
    }
    Some(OutlineItem {
        name: text,
        detail: None,
        kind: OutlineKind::Const,
        range: name.syntax().text_range(),
        children: Vec::new(),
    })
}

fn outline_lucid_enum(e: &lucid_ast::EnumDec) -> Option<OutlineItem> {
    let name = e.name()?;
    let text = name.text();
    if text.is_empty() {
        return None;
    }
    let children = e
        .variants()
        .filter_map(|variant| {
            let vtext = variant.text();
            (!vtext.is_empty()).then(|| OutlineItem {
                name: vtext,
                detail: None,
                kind: OutlineKind::State,
                range: variant.syntax().text_range(),
                children: Vec::new(),
            })
        })
        .collect();
    Some(OutlineItem {
        name: text,
        detail: None,
        kind: OutlineKind::Fsm,
        range: name.syntax().text_range(),
        children,
    })
}

fn outline_lucid_struct(s: &lucid_ast::StructDec) -> Option<OutlineItem> {
    let name = s.name()?;
    let text = name.text();
    if text.is_empty() {
        return None;
    }
    let children = s
        .members()
        .filter_map(|member| {
            let mname = member.name()?;
            let mtext = mname.text();
            (!mtext.is_empty()).then(|| OutlineItem {
                name: mtext,
                detail: format_lucid_width(member.width()),
                kind: OutlineKind::Field,
                range: mname.syntax().text_range(),
                children: Vec::new(),
            })
        })
        .collect();
    Some(OutlineItem {
        name: text,
        detail: None,
        kind: OutlineKind::Struct,
        range: name.syntax().text_range(),
        children,
    })
}

fn outline_lucid_instance(inst: &lucid_ast::ModuleInst) -> Option<OutlineItem> {
    let module_name = inst.module_name()?.text();
    if module_name.is_empty() {
        return None;
    }
    let (base_name, range) = match inst.name() {
        Some(name) if !name.text().is_empty() => (name.text(), name.syntax().text_range()),
        _ => (module_name.clone(), inst.syntax().text_range()),
    };
    let dims: Vec<String> = inst
        .array_sizes()
        .filter_map(|size| {
            let expr = size.expr()?.syntax().text().to_string();
            let trimmed = expr.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        })
        .collect();
    let name = if dims.is_empty() {
        base_name
    } else {
        format!("{base_name} [{}]", dims.join("]["))
    };
    Some(OutlineItem {
        name,
        detail: Some(format!(": {module_name}")),
        kind: OutlineKind::Instance,
        range,
        children: Vec::new(),
    })
}

fn extract_acf_outline(text: &str) -> Vec<OutlineItem> {
    let parsed = acf_syntax::parse(text);
    let mut items = Vec::new();
    collect_acf_children(parsed.tree().syntax(), &mut items);
    items
}

fn collect_acf_children(syntax: &acf_syntax::SyntaxNode, out: &mut Vec<OutlineItem>) {
    for child in syntax.children() {
        if let Some(block) = acf_ast::AttributeBlock::cast(child.clone()) {
            let label = acf_attribute_block_label(&block);
            let mut children = Vec::new();
            collect_acf_children(block.syntax(), &mut children);
            out.push(OutlineItem {
                name: label,
                detail: None,
                kind: OutlineKind::Block,
                range: block.syntax().text_range(),
                children,
            });
        } else if let Some(pin) = acf_ast::Pin::cast(child.clone()) {
            if let Some(item) = outline_acf_pin(&pin) {
                out.push(item);
            }
        } else if let Some(native) = acf_ast::NativeBlock::cast(child) {
            out.push(OutlineItem {
                name: "native".to_owned(),
                detail: None,
                kind: OutlineKind::Block,
                range: native.syntax().text_range(),
                children: Vec::new(),
            });
        }
    }
}

fn acf_attribute_block_label(block: &acf_ast::AttributeBlock) -> String {
    let attrs: Vec<String> = block
        .syntax()
        .children()
        .filter_map(acf_ast::Attribute::cast)
        .map(|attr| attr.syntax().text().to_string().trim().to_owned())
        .filter(|text| !text.is_empty())
        .collect();
    if attrs.is_empty() {
        "attributes".to_owned()
    } else {
        attrs.join(", ")
    }
}

fn outline_acf_pin(pin: &acf_ast::Pin) -> Option<OutlineItem> {
    let port = pin.port()?;
    let port_name = port.syntax().text().to_string().trim().to_owned();
    if port_name.is_empty() {
        return None;
    }
    let pin_target = pin.pin();
    let frequency = pin.attributes().find_map(|attr| {
        let name = attr.name()?;
        if !name.text().eq_ignore_ascii_case("FREQUENCY") {
            return None;
        }
        let text = attr.syntax().text().to_string();
        let start = text.find('(')?;
        let end = text.rfind(')')?;
        (end > start + 1).then(|| text[start + 1..end].trim().to_owned())
    });
    let (kind, detail) = match (pin_target, frequency) {
        (Some(target), Some(freq)) => (OutlineKind::Clock, Some(format!("{target} · {freq}"))),
        (None, Some(freq)) => (OutlineKind::Clock, Some(freq)),
        (Some(target), None) => (OutlineKind::Pin, Some(target)),
        (None, None) => (OutlineKind::Pin, None),
    };
    Some(OutlineItem {
        name: port_name,
        detail,
        kind,
        range: port.syntax().text_range(),
        children: Vec::new(),
    })
}

fn extract_python_outline(text: &str) -> Vec<OutlineItem> {
    let mut items: Vec<OutlineItem> = Vec::new();
    let mut class_stack: Vec<(usize, usize)> = Vec::new(); // (indent, index in items)
    let mut saw_cocotb_test = false;
    let mut target_module: Option<String> = None;

    let mut offset = 0usize;
    for raw_line in text.split_inclusive('\n') {
        let line_start = offset;
        offset += raw_line.len();
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let indent = line
            .bytes()
            .take_while(|byte| *byte == b' ' || *byte == b'\t')
            .count();
        let trimmed = &line[indent..];

        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        while class_stack
            .last()
            .is_some_and(|(class_indent, _)| indent <= *class_indent)
        {
            class_stack.pop();
        }

        if trimmed.starts_with('@') {
            if trimmed.contains("cocotb.test") {
                saw_cocotb_test = true;
            }
            if let Some(target) = extract_python_target_decorator(trimmed) {
                target_module = Some(target);
            }
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("class ") {
            let name_start = line_start + indent + "class ".len();
            let name: String = rest
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
                .collect();
            if !name.is_empty() {
                let range = TextRange::new(
                    TextSize::from(name_start as u32),
                    TextSize::from((name_start + name.len()) as u32),
                );
                let item = OutlineItem {
                    name,
                    detail: None,
                    kind: OutlineKind::Class,
                    range,
                    children: Vec::new(),
                };
                if indent == 0 {
                    let idx = items.len();
                    items.push(item);
                    class_stack.push((indent, idx));
                } else {
                    items.push(item);
                }
            }
            saw_cocotb_test = false;
            target_module = None;
            continue;
        }

        let def_prefix = if trimmed.starts_with("async def ") {
            Some("async def ")
        } else if trimmed.starts_with("def ") {
            Some("def ")
        } else {
            None
        };

        if let Some(prefix) = def_prefix {
            let rest = &trimmed[prefix.len()..];
            let name_start = line_start + indent + prefix.len();
            let name: String = rest
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
                .collect();
            if !name.is_empty() {
                let range = TextRange::new(
                    TextSize::from(name_start as u32),
                    TextSize::from((name_start + name.len()) as u32),
                );
                let kind = if saw_cocotb_test {
                    OutlineKind::Test
                } else {
                    OutlineKind::Function
                };
                let detail = if saw_cocotb_test {
                    target_module.take()
                } else {
                    None
                };
                let item = OutlineItem {
                    name,
                    detail,
                    kind,
                    range,
                    children: Vec::new(),
                };
                if let Some(&(_, class_idx)) = class_stack.last() {
                    items[class_idx].children.push(item);
                } else {
                    items.push(item);
                }
            }
            saw_cocotb_test = false;
            target_module = None;
            continue;
        }

        // Any other statement resets decorator tracking
        saw_cocotb_test = false;
        target_module = None;
    }

    // Handle final line without trailing newline
    if offset < text.len() {
        let line_start = offset;
        let line = &text[offset..];
        let indent = line
            .bytes()
            .take_while(|byte| *byte == b' ' || *byte == b'\t')
            .count();
        let trimmed = &line[indent..];
        let def_prefix = if trimmed.starts_with("async def ") {
            Some("async def ")
        } else if trimmed.starts_with("def ") {
            Some("def ")
        } else {
            None
        };
        if let Some(prefix) = def_prefix {
            let rest = &trimmed[prefix.len()..];
            let name_start = line_start + indent + prefix.len();
            let name: String = rest
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
                .collect();
            if !name.is_empty() {
                let range = TextRange::new(
                    TextSize::from(name_start as u32),
                    TextSize::from((name_start + name.len()) as u32),
                );
                items.push(OutlineItem {
                    name,
                    detail: if saw_cocotb_test { target_module } else { None },
                    kind: if saw_cocotb_test {
                        OutlineKind::Test
                    } else {
                        OutlineKind::Function
                    },
                    range,
                    children: Vec::new(),
                });
            }
        }
    }

    items
}

fn extract_python_target_decorator(trimmed: &str) -> Option<String> {
    let idx = trimmed.find("target(")?;
    let rest = &trimmed[idx + "target(".len()..];
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let inner = &rest[1..];
    let end = inner.find(quote)?;
    let module = &inner[..end];
    (!module.is_empty()).then(|| module.to_owned())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::Language;

    use super::{OutlineKind, extract_file_outline};

    #[test]
    fn extracts_lucid_outline_with_ports_dffs_fsm_states_instances_and_always() {
        let src = r#"
global Config {
    const BAUD = 1_000_000
    enum Mode { OFF, ON }
}

module uart_tx #(
    CLK_FREQ = 100_000_000
)(
    input clk,
    input rst,
    output tx,
    inout bus[8]
) {
    const MAX = 16
    sig ready
    enum States { IDLE, START, DATA, STOP }
    struct Packet {
        valid,
        data[8]
    }
    .clk(clk) {
        .rst(rst) {
            dff state[$width(States)]
            counter ctr[2]
        }
        dff tx_reg
    }
    always {
        case (state.q) {
            States.IDLE: tx_reg.d = 1
            default: tx_reg.d = 0
        }
    }
}
"#;
        let items = extract_file_outline(Language::Lucid, Path::new("uart_tx.luc"), src);
        assert_eq!(items.len(), 2);

        let global = &items[0];
        assert_eq!(global.kind, OutlineKind::Global);
        assert_eq!(global.name, "Config");
        assert_eq!(global.children.len(), 2);
        assert_eq!(global.children[0].kind, OutlineKind::Const);
        assert_eq!(global.children[1].kind, OutlineKind::Fsm);
        assert_eq!(global.children[1].children.len(), 2);
        assert_eq!(global.children[1].children[0].name, "OFF");
        assert_eq!(global.children[1].children[1].name, "ON");

        let module = &items[1];
        assert_eq!(module.kind, OutlineKind::Module);
        assert_eq!(module.name, "uart_tx");
        let summary: Vec<(OutlineKind, &str)> = module
            .children
            .iter()
            .map(|c| (c.kind, c.name.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (OutlineKind::Parameter, "CLK_FREQ"),
                (OutlineKind::PortInput, "clk"),
                (OutlineKind::PortInput, "rst"),
                (OutlineKind::PortOutput, "tx"),
                (OutlineKind::PortInOut, "bus"),
                (OutlineKind::Const, "MAX"),
                (OutlineKind::Signal, "ready"),
                (OutlineKind::Fsm, "States"),
                (OutlineKind::Struct, "Packet"),
                (OutlineKind::Dff, "state"),
                (OutlineKind::Instance, "ctr [2]"),
                (OutlineKind::Dff, "tx_reg"),
                (OutlineKind::Always, "always"),
            ]
        );
        // FSM states are children of States
        let states: Vec<&str> = module.children[7]
            .children
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(states, vec!["IDLE", "START", "DATA", "STOP"]);
        // Struct fields are children of Packet
        let fields: Vec<&str> = module.children[8]
            .children
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(fields, vec!["valid", "data"]);
        // Always block captures case hint
        assert_eq!(
            module.children[12].detail.as_deref(),
            Some("case (state.q)")
        );
        // Range points to exact symbol text in source
        let tx_range = module.children[3].range;
        assert_eq!(
            &src[usize::from(tx_range.start())..usize::from(tx_range.end())],
            "tx"
        );
    }

    #[test]
    fn extracts_sv_outline() {
        let src = r#"
module top #(parameter N = 4) (
    input logic clk,
    output logic [N-1:0] q
);
    localparam M = 2;
    sub u_sub (.clk(clk));
    always_ff @(posedge clk) q <= 0;
endmodule
"#;
        let items = extract_file_outline(Language::SystemVerilog, Path::new("top.sv"), src);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, OutlineKind::Module);
        assert_eq!(items[0].name, "top");
        assert_eq!(items[0].children.len(), 6);
        assert_eq!(items[0].children[0].kind, OutlineKind::Parameter);
        assert_eq!(items[0].children[3].kind, OutlineKind::Localparam);
        assert_eq!(items[0].children[4].kind, OutlineKind::Instance);
        assert_eq!(items[0].children[5].kind, OutlineKind::Always);
    }

    #[test]
    fn extracts_acf_pin_and_clock_constraints() {
        let src = r#"
STANDARD(LVCMOS33), SIDE(TOP) {
    pin clk CLOCK FREQUENCY(100MHz)
    pin rst_n RESET
    pin led[0] LED0
}
"#;
        let items = extract_file_outline(Language::Acf, Path::new("alchitry.acf"), src);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, OutlineKind::Block);
        assert_eq!(items[0].name, "STANDARD(LVCMOS33), SIDE(TOP)");
        assert_eq!(items[0].children.len(), 3);
        assert_eq!(items[0].children[0].kind, OutlineKind::Clock);
        assert_eq!(items[0].children[0].name, "clk");
        assert_eq!(
            items[0].children[0].detail.as_deref(),
            Some("CLOCK · 100MHz")
        );
        assert_eq!(items[0].children[1].kind, OutlineKind::Pin);
        assert_eq!(items[0].children[1].name, "rst_n");
        assert_eq!(items[0].children[1].detail.as_deref(), Some("RESET"));
        assert_eq!(items[0].children[2].name, "led[0]");
    }

    #[test]
    fn extracts_python_testbench_tests_functions_and_classes() {
        let src = r#"
import cocotb
import alchitry

def helper(x):
    return x + 1

class Driver:
    def send(self, byte):
        pass

@alchitry.target("alchitry_top")
@cocotb.test()
async def test_blink(dut):
    pass
"#;
        let items = extract_file_outline(Language::Python, Path::new("test_top.py"), src);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].kind, OutlineKind::Function);
        assert_eq!(items[0].name, "helper");
        assert_eq!(
            &src[usize::from(items[0].range.start())..usize::from(items[0].range.end())],
            "helper"
        );

        assert_eq!(items[1].kind, OutlineKind::Class);
        assert_eq!(items[1].name, "Driver");
        assert_eq!(items[1].children.len(), 1);
        assert_eq!(items[1].children[0].kind, OutlineKind::Function);
        assert_eq!(items[1].children[0].name, "send");

        assert_eq!(items[2].kind, OutlineKind::Test);
        assert_eq!(items[2].name, "test_blink");
        assert_eq!(items[2].detail.as_deref(), Some("alchitry_top"));
        assert_eq!(
            &src[usize::from(items[2].range.start())..usize::from(items[2].range.end())],
            "test_blink"
        );
    }
}
