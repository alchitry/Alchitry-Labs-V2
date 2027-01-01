use std::path::Path;

use lucid_syntax::{ast, parse};
use sv_adapter::{SvDirection, SvModule, SvOptions, SvSource, analyze};

use crate::Language;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleDeclaration {
    pub name: String,
    pub language: Language,
    pub params: Vec<ModuleParameter>,
    pub ports: Vec<ModulePort>,
    pub interface_ports: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleParameter {
    pub name: String,
    pub default: Option<String>,
    pub is_type: bool,
    pub has_default: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModulePort {
    pub name: String,
    pub direction: PortDirection,
    pub dims: Vec<String>,
    pub unpacked_dims: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortDirection {
    Input,
    Output,
    InOut,
    Ref,
}

pub fn module_declaration_from_sv(module: &SvModule) -> ModuleDeclaration {
    ModuleDeclaration {
        name: module.name.clone(),
        language: Language::SystemVerilog,
        params: module
            .params
            .iter()
            .filter(|param| !param.local)
            .map(|param| ModuleParameter {
                name: param.name.clone(),
                default: param
                    .default
                    .as_ref()
                    .and_then(|bits| sv_bits_decimal(&bits.bits, bits.signed)),
                is_type: param.is_type,
                has_default: param.has_default,
            })
            .collect(),
        ports: module
            .ports
            .iter()
            .map(|port| ModulePort {
                name: port.name.clone(),
                direction: match port.direction {
                    SvDirection::Input => PortDirection::Input,
                    SvDirection::Output => PortDirection::Output,
                    SvDirection::Ref => PortDirection::Ref,
                    SvDirection::InOut | SvDirection::Unspecified => PortDirection::InOut,
                },
                dims: port.packed_ranges.clone(),
                unpacked_dims: port.unpacked_ranges.clone(),
            })
            .collect(),
        interface_ports: module
            .interface_ports
            .iter()
            .map(|iface| iface.name.clone())
            .collect(),
    }
}

/// Analyzes `sv_sources` and `sv_headers` in a single pass and returns the declaration for `name`.
pub fn find_sv_module_declaration(
    sv_sources: &[SvSource],
    sv_headers: &[SvSource],
    name: &str,
) -> Option<ModuleDeclaration> {
    if sv_sources.is_empty() {
        return None;
    }
    analyze(
        sv_sources,
        sv_headers,
        &SvOptions {
            lint: false,
            ..SvOptions::default()
        },
    )
    .modules
    .into_iter()
    .find(|module| module.name == name)
    .map(|module| module_declaration_from_sv(&module))
}

pub fn module_declarations(language: Language, path: &Path, text: &str) -> Vec<ModuleDeclaration> {
    module_declarations_with_sv_context(language, path, text, &[], &[])
}

pub fn module_declarations_with_sv_context(
    language: Language,
    path: &Path,
    text: &str,
    extra_sv_sources: &[SvSource],
    sv_headers: &[SvSource],
) -> Vec<ModuleDeclaration> {
    match language {
        Language::Lucid => parse(text)
            .tree()
            .items()
            .filter_map(|item| match item {
                ast::Item::Module(module) => {
                    let name = module.name()?.text();
                    let params = extract_lucid_params(module.param_list());
                    let ports = module
                        .port_list()
                        .into_iter()
                        .flat_map(|list| list.ports().collect::<Vec<_>>())
                        .filter_map(|port| {
                            let direction = match port.direction()?.token()?.text() {
                                "input" => PortDirection::Input,
                                "output" => PortDirection::Output,
                                "inout" => PortDirection::InOut,
                                _ => return None,
                            };
                            Some(ModulePort {
                                name: port.name()?.text(),
                                direction,
                                dims: extract_lucid_port_dims(&port),
                                unpacked_dims: Vec::new(),
                            })
                        })
                        .collect();
                    Some(ModuleDeclaration {
                        name,
                        language,
                        params,
                        ports,
                        interface_ports: Vec::new(),
                    })
                }
                ast::Item::HlsModule(module) => {
                    let name = module.name()?.text();
                    let params = extract_lucid_params(module.param_list());
                    let raw_ports: Vec<ast::PortDec> = module
                        .port_list()
                        .into_iter()
                        .flat_map(|list| list.ports().collect::<Vec<_>>())
                        .collect();
                    let mut declared_names: std::collections::HashSet<String> = raw_ports
                        .iter()
                        .filter_map(|p| p.name().map(|n| n.text()))
                        .collect();
                    let mut ports = Vec::new();
                    let mut push_ctrl = |ctrl_name: &str, direction: PortDirection| {
                        if declared_names.insert(ctrl_name.to_owned()) {
                            ports.push(ModulePort {
                                name: ctrl_name.to_owned(),
                                direction,
                                dims: Vec::new(),
                                unpacked_dims: Vec::new(),
                            });
                        }
                    };
                    push_ctrl("clk", PortDirection::Input);
                    push_ctrl("rst", PortDirection::Input);
                    if module.is_pipeline() {
                        push_ctrl("in_valid", PortDirection::Input);
                        push_ctrl("out_valid", PortDirection::Output);
                        let has_backpressure = module
                            .attributes()
                            .any(|attr| attr.name().is_some_and(|n| n.text() == "backpressure"));
                        if has_backpressure {
                            push_ctrl("in_ready", PortDirection::Output);
                            push_ctrl("out_ready", PortDirection::Input);
                        }
                    } else {
                        push_ctrl("start", PortDirection::Input);
                        push_ctrl("done", PortDirection::Output);
                        push_ctrl("busy", PortDirection::Output);
                    }
                    for port in raw_ports {
                        let Some(port_name) = port.name().map(|n| n.text()) else {
                            continue;
                        };
                        if port.is_mem() {
                            expand_hls_mem_ports(&mut ports, &port_name, &port);
                            continue;
                        }
                        let Some(direction) = port
                            .direction()
                            .and_then(|dir| dir.token())
                            .and_then(|tok| match tok.text() {
                                "input" => Some(PortDirection::Input),
                                "output" => Some(PortDirection::Output),
                                "inout" => Some(PortDirection::InOut),
                                _ => None,
                            })
                        else {
                            continue;
                        };
                        ports.push(ModulePort {
                            name: port_name,
                            direction,
                            dims: extract_lucid_port_dims(&port),
                            unpacked_dims: Vec::new(),
                        });
                    }
                    Some(ModuleDeclaration {
                        name,
                        language,
                        params,
                        ports,
                        interface_ports: Vec::new(),
                    })
                }
                ast::Item::Global(_) => None,
            })
            .collect(),
        Language::SystemVerilog => {
            let target_id = alchitry_diagnostics::synthetic_files::TESTBENCH_TARGET;
            let mut sources = Vec::with_capacity(extra_sv_sources.len() + 1);
            sources.push(SvSource {
                file: target_id,
                path: path.to_path_buf(),
                text: text.to_owned(),
            });
            for extra in extra_sv_sources {
                if extra.path != path {
                    sources.push(extra.clone());
                }
            }
            analyze(
                &sources,
                sv_headers,
                &SvOptions {
                    lint: false,
                    ..SvOptions::default()
                },
            )
            .modules
            .into_iter()
            .filter(|module| module.file == target_id)
            .map(|module| module_declaration_from_sv(&module))
            .collect()
        }
        _ => Vec::new(),
    }
}

fn extract_lucid_params(param_list: Option<ast::ParamList>) -> Vec<ModuleParameter> {
    param_list
        .into_iter()
        .flat_map(|list| list.params().collect::<Vec<_>>())
        .filter_map(|param| {
            let default = param
                .default()
                .and_then(|default| default.expr())
                .map(|expr| expr.syntax().text().to_string());
            let has_default = default.is_some();
            Some(ModuleParameter {
                name: param.name()?.text(),
                default,
                is_type: false,
                has_default,
            })
        })
        .collect()
}

fn format_lucid_dim(expr: &str) -> Option<String> {
    let expr = expr.trim();
    if expr.is_empty() {
        return None;
    }
    if let Some(count) = decimal_default(expr)
        && let Ok(n) = count.parse::<u128>()
    {
        return (n > 0).then(|| format!("[{}:0]", n - 1));
    }
    Some(format!("[({expr})-1:0]"))
}

fn extract_scalar_type_dim(port: &ast::PortDec) -> Option<String> {
    if let Some(float_ty) = port.float_type()
        && let Some(kind) = float_ty.kind()
    {
        return Some(format!("[{}:0]", kind.width() - 1));
    }
    if let Some(fixed_ty) = port.fixed_type() {
        let int_str = fixed_ty
            .int_bits()
            .map(|e| e.syntax().text().to_string())
            .unwrap_or_default();
        let frac_str = fixed_ty
            .frac_bits()
            .map(|e| e.syntax().text().to_string())
            .unwrap_or_default();
        let int_str = int_str.trim();
        let frac_str = frac_str.trim();
        if let (Some(i_dec), Some(f_dec)) = (decimal_default(int_str), decimal_default(frac_str))
            && let (Ok(i), Ok(f)) = (i_dec.parse::<u128>(), f_dec.parse::<u128>())
        {
            return i
                .checked_add(f)
                .filter(|&total| total > 0)
                .map(|total| format!("[{}:0]", total - 1));
        } else if !int_str.is_empty() && !frac_str.is_empty() {
            return Some(format!("[({int_str})+({frac_str})-1:0]"));
        }
    }
    None
}

fn extract_lucid_port_dims(port: &ast::PortDec) -> Vec<String> {
    let mut dims: Vec<String> = port
        .width()
        .map(|width| {
            width
                .array_sizes()
                .filter_map(|size| {
                    let expr = size.expr()?.syntax().text().to_string();
                    format_lucid_dim(&expr)
                })
                .collect()
        })
        .unwrap_or_default();
    if let Some(scalar_dim) = extract_scalar_type_dim(port) {
        dims.push(scalar_dim);
    }
    dims
}

fn expand_hls_mem_ports(ports: &mut Vec<ModulePort>, base: &str, port: &ast::PortDec) {
    let raw_sizes: Vec<String> = port
        .width()
        .map(|width| {
            width
                .array_sizes()
                .filter_map(|size| {
                    let expr = size.expr()?.syntax().text().to_string();
                    let trimmed = expr.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_owned())
                })
                .collect()
        })
        .unwrap_or_default();

    let addr_dims = raw_sizes
        .first()
        .map(|depth| {
            if let Some(count) = decimal_default(depth)
                && let Ok(entries) = count.parse::<u128>()
            {
                let bits = if entries <= 1 {
                    1
                } else {
                    (entries - 1).ilog2() + 1
                };
                if bits > 1 {
                    vec![format!("[{}:0]", bits - 1)]
                } else {
                    Vec::new()
                }
            } else {
                vec![format!("[($clog2({depth}))-1:0]")]
            }
        })
        .unwrap_or_default();

    let mut elem_dims: Vec<String> = raw_sizes
        .get(1..)
        .unwrap_or_default()
        .iter()
        .filter_map(|expr| format_lucid_dim(expr))
        .collect();
    if let Some(scalar_dim) = extract_scalar_type_dim(port) {
        elem_dims.push(scalar_dim);
    }

    ports.push(ModulePort {
        name: format!("{base}_addr"),
        direction: PortDirection::Output,
        dims: addr_dims,
        unpacked_dims: Vec::new(),
    });
    ports.push(ModulePort {
        name: format!("{base}_rdata"),
        direction: PortDirection::Input,
        dims: elem_dims.clone(),
        unpacked_dims: Vec::new(),
    });
    ports.push(ModulePort {
        name: format!("{base}_wdata"),
        direction: PortDirection::Output,
        dims: elem_dims,
        unpacked_dims: Vec::new(),
    });
    ports.push(ModulePort {
        name: format!("{base}_we"),
        direction: PortDirection::Output,
        dims: Vec::new(),
        unpacked_dims: Vec::new(),
    });
    ports.push(ModulePort {
        name: format!("{base}_ce"),
        direction: PortDirection::Output,
        dims: Vec::new(),
        unpacked_dims: Vec::new(),
    });
}

pub fn python_testbench_template(module: &ModuleDeclaration) -> String {
    let mut output = String::from(
        "import cocotb\nfrom cocotb.triggers import ClockCycles, ReadOnly, Timer\nimport alchitry\n\n\n",
    );
    let mut overrides = Vec::new();
    let mut parameter_notes = Vec::new();
    for param in &module.params {
        if param.is_type {
            parameter_notes.push(format!(
                "{} is a SystemVerilog type parameter and cannot be overridden via @alchitry.target.",
                param.name
            ));
            continue;
        }
        match param.default.as_deref() {
            Some(default) => match decimal_default(default) {
                Some(default) => overrides.push(format!("{}={default}", param.name)),
                None => parameter_notes.push(format!(
                    "{} uses the non-decimal default `{}`; review whether to override it.",
                    param.name,
                    default.trim()
                )),
            },
            None => {
                overrides.push(format!("{}=1", param.name));
                parameter_notes.push(format!(
                    "TODO: choose a suitable value for required parameter {}.",
                    param.name
                ));
            }
        }
    }
    for iface in &module.interface_ports {
        parameter_notes.push(format!(
            "TODO: interface port `{iface}` requires an SV wrapper to drive from cocotb."
        ));
    }
    for note in parameter_notes {
        output.push_str("# ");
        output.push_str(&note);
        output.push('\n');
    }
    output.push_str(&format!("@alchitry.target(\"{}\"", module.name));
    for param in overrides {
        output.push_str(", ");
        output.push_str(&param);
    }
    output.push_str(")\n@cocotb.test()\n");
    output.push_str(&format!("async def test_{}(dut):\n", module.name));

    let lucid = module.language == Language::Lucid;
    if lucid {
        output.push_str("    io = alchitry.lucid(dut)\n");
    }
    let clock = module.ports.iter().find(|port| {
        port.direction == PortDirection::Input
            && matches!(port.name.to_ascii_lowercase().as_str(), "clk" | "clock")
    });
    if let Some(clock) = clock {
        let clock = python_port_access(&clock.name, lucid);
        output.push_str(&format!("    alchitry.clock({clock}, \"100MHz\")\n"));
    }
    let reset = module.ports.iter().find(|port| {
        port.direction == PortDirection::Input
            && matches!(
                port.name.to_ascii_lowercase().trim_end_matches("_n"),
                "rst" | "reset"
            )
    });
    if let Some(reset) = reset {
        let active_low = if reset.name.to_ascii_lowercase().ends_with("_n") {
            "True"
        } else {
            "False"
        };
        let reset_name = python_port_access(&reset.name, lucid);
        output.push_str(&format!(
            "    await alchitry.reset({reset_name}, cycles=2, active_low={active_low}, clock={})\n",
            clock
                .map(|clock| python_port_access(&clock.name, lucid))
                .unwrap_or_else(|| "None".to_owned())
        ));
    }
    for port in &module.ports {
        if port.direction == PortDirection::Input
            && Some(port.name.as_str()) != clock.map(|clock| clock.name.as_str())
            && Some(port.name.as_str()) != reset.map(|reset| reset.name.as_str())
        {
            output.push_str(&format!(
                "    {}.value = 0\n",
                python_port_access(&port.name, lucid)
            ));
        }
    }
    if let Some(clock) = clock {
        output.push_str(&format!(
            "    await ClockCycles({}, 2)\n",
            python_port_access(&clock.name, lucid)
        ));
    } else {
        output.push_str("    await Timer(10, unit=\"ns\")\n");
    }
    output.push_str("    await ReadOnly()\n");
    for port in module
        .ports
        .iter()
        .filter(|port| port.direction == PortDirection::Output)
    {
        output.push_str(&format!(
            "    # assert int({}.value) == 0  # TODO: check expected output\n",
            python_port_access(&port.name, lucid)
        ));
    }
    output
}

pub fn system_verilog_testbench_template(module: &ModuleDeclaration) -> String {
    let mut output = String::from("`timescale 1ns/1ps\n\n");
    output.push_str(&format!("module {}_tb;\n", module.name));

    let mut parameter_notes = Vec::new();
    let mut param_connections = Vec::new();
    for param in &module.params {
        if param.is_type {
            if param.has_default {
                parameter_notes.push(format!(
                    "{} is a type parameter with a default type; review whether to override it.",
                    param.name
                ));
            } else {
                output.push_str(&format!("    localparam type {} = logic;\n", param.name));
                param_connections.push(format!(".{}({})", param.name, param.name));
                parameter_notes.push(format!(
                    "TODO: choose a suitable type for required type parameter {}.",
                    param.name
                ));
            }
            continue;
        }
        match param.default.as_deref() {
            Some(default) => match decimal_default(default) {
                Some(default) => {
                    output.push_str(&format!("    localparam {} = {default};\n", param.name));
                    param_connections.push(format!(".{}({})", param.name, param.name));
                }
                None => {
                    parameter_notes.push(format!(
                        "{} uses the non-decimal default `{}`; review whether to override it.",
                        param.name,
                        default.trim()
                    ));
                }
            },
            None => {
                output.push_str(&format!("    localparam {} = 1;\n", param.name));
                param_connections.push(format!(".{}({})", param.name, param.name));
                parameter_notes.push(format!(
                    "TODO: choose a suitable value for required parameter {}.",
                    param.name
                ));
            }
        }
    }
    for note in parameter_notes {
        output.push_str("    // ");
        output.push_str(&note);
        output.push('\n');
    }
    if !module.params.is_empty() {
        output.push('\n');
    }

    let clock = module.ports.iter().find(|port| {
        port.direction == PortDirection::Input
            && matches!(port.name.to_ascii_lowercase().as_str(), "clk" | "clock")
    });
    let reset = module.ports.iter().find(|port| {
        port.direction == PortDirection::Input
            && matches!(
                port.name.to_ascii_lowercase().trim_end_matches("_n"),
                "rst" | "reset"
            )
    });

    for port in &module.ports {
        let packed = if port.dims.is_empty() {
            String::new()
        } else {
            format!(" {}", port.dims.join(""))
        };
        let unpacked = if port.unpacked_dims.is_empty() {
            String::new()
        } else {
            format!(" {}", port.unpacked_dims.join(""))
        };
        let is_reset = Some(port.name.as_str()) == reset.map(|reset| reset.name.as_str());
        let active_low = port.name.to_ascii_lowercase().ends_with("_n");
        let decl = match port.direction {
            PortDirection::Input => {
                if port.unpacked_dims.is_empty() {
                    let init = if is_reset && !active_low { "1" } else { "0" };
                    format!("    logic{packed} {} = {init};\n", port.name)
                } else {
                    format!("    logic{packed} {}{unpacked};\n", port.name)
                }
            }
            PortDirection::Output | PortDirection::Ref => {
                format!("    logic{packed} {}{unpacked};\n", port.name)
            }
            PortDirection::InOut => format!("    wire{packed} {}{unpacked};\n", port.name),
        };
        output.push_str(&decl);
    }
    for iface in &module.interface_ports {
        output.push_str(&format!(
            "    // TODO: instantiate interface for port `{iface}`\n"
        ));
    }
    if !module.ports.is_empty() || !module.interface_ports.is_empty() {
        output.push('\n');
    }

    if param_connections.is_empty() {
        output.push_str(&format!("    {} dut (\n", module.name));
    } else {
        output.push_str(&format!(
            "    {} #({}) dut (\n",
            module.name,
            param_connections.join(", ")
        ));
    }
    for (index, port) in module.ports.iter().enumerate() {
        let comma = if index + 1 < module.ports.len() {
            ","
        } else {
            ""
        };
        output.push_str(&format!("        .{}({}){comma}\n", port.name, port.name));
    }
    for iface in &module.interface_ports {
        output.push_str(&format!("        // .{iface}({iface})\n"));
    }
    output.push_str("    );\n\n");

    if let Some(clock) = clock {
        output.push_str(&format!(
            "    always #5 {} = ~{};\n\n",
            clock.name, clock.name
        ));
    }

    output.push_str("    initial begin\n");
    if let Some(reset) = reset {
        let deassert = if reset.name.to_ascii_lowercase().ends_with("_n") {
            "1"
        } else {
            "0"
        };
        if let Some(clock) = clock {
            output.push_str(&format!("        repeat (2) @(posedge {});\n", clock.name));
            output.push_str(&format!("        @(negedge {});\n", clock.name));
        } else {
            output.push_str("        #20;\n");
        }
        output.push_str(&format!("        {} = {deassert};\n", reset.name));
    }
    if let Some(clock) = clock {
        output.push_str(&format!("        repeat (2) @(posedge {});\n", clock.name));
        output.push_str("        #1;\n");
    } else {
        output.push_str("        #10;\n");
    }
    for port in module
        .ports
        .iter()
        .filter(|port| port.direction == PortDirection::Output)
    {
        output.push_str(&format!(
            "        // assert ({} == 0) else $error(\"unexpected {}: %0d\", {});\n",
            port.name, port.name, port.name
        ));
    }
    output.push_str("        $finish;\n");
    output.push_str("    end\n");
    output.push_str("endmodule\n");
    output
}

fn decimal_default(value: &str) -> Option<String> {
    let value = value.trim().replace('_', "");
    value.parse::<i128>().ok().map(|value| value.to_string())
}

fn sv_bits_decimal(bits: &[bool], signed: bool) -> Option<String> {
    if bits.is_empty() {
        return Some("0".to_owned());
    }
    let negative = signed && bits.last().copied().unwrap_or(false);
    let mut magnitude = bits.to_vec();
    if negative {
        for bit in &mut magnitude {
            *bit = !*bit;
        }
        for bit in &mut magnitude {
            if !*bit {
                *bit = true;
                break;
            }
            *bit = false;
        }
    }
    let mut digits = vec![0_u8];
    for bit in magnitude.iter().rev() {
        let mut carry = u8::from(*bit);
        for digit in &mut digits {
            let value = *digit * 2 + carry;
            *digit = value % 10;
            carry = value / 10;
        }
        if carry > 0 {
            digits.push(carry);
        }
    }
    let mut value = digits
        .iter()
        .rev()
        .map(|digit| char::from(b'0' + digit))
        .collect::<String>();
    if negative {
        value.insert(0, '-');
    }
    Some(value)
}

fn python_port_name(name: &str, lucid: bool) -> String {
    if lucid && is_python_keyword(name) {
        format!("{name}_")
    } else {
        name.to_owned()
    }
}

fn python_port_access(name: &str, lucid: bool) -> String {
    if lucid {
        format!("io.{}", python_port_name(name, true))
    } else if is_python_keyword(name) {
        format!("getattr(dut, \"{name}\")")
    } else {
        format!("dut.{name}")
    }
}

fn is_python_keyword(name: &str) -> bool {
    matches!(
        name,
        "False"
            | "None"
            | "True"
            | "and"
            | "as"
            | "assert"
            | "async"
            | "await"
            | "break"
            | "class"
            | "continue"
            | "def"
            | "del"
            | "elif"
            | "else"
            | "except"
            | "finally"
            | "for"
            | "from"
            | "global"
            | "if"
            | "import"
            | "in"
            | "is"
            | "lambda"
            | "nonlocal"
            | "not"
            | "or"
            | "pass"
            | "raise"
            | "return"
            | "try"
            | "while"
            | "with"
            | "yield"
    )
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use alchitry_diagnostics::FileId;
    use sv_adapter::{SvOptions, SvSource, analyze};

    use super::{
        ModuleDeclaration, ModuleParameter, ModulePort, PortDirection, module_declarations,
        module_declarations_with_sv_context, python_testbench_template,
        system_verilog_testbench_template,
    };
    use crate::Language;

    #[test]
    fn parses_lucid_module_parameters_and_ports() {
        let modules = module_declarations(
            Language::Lucid,
            Path::new("test.luc"),
            "module sample #(WIDTH=8, REQUIRED) (input clk, input in[WIDTH], output out[4]) {}\n",
        );

        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].name, "sample");
        assert_eq!(
            modules[0].params,
            [
                ModuleParameter {
                    name: "WIDTH".to_owned(),
                    default: Some("8".to_owned()),
                    is_type: false,
                    has_default: true,
                },
                ModuleParameter {
                    name: "REQUIRED".to_owned(),
                    default: None,
                    is_type: false,
                    has_default: false,
                },
            ]
        );
        assert_eq!(
            modules[0].ports,
            [
                ModulePort {
                    name: "clk".to_owned(),
                    direction: PortDirection::Input,
                    dims: Vec::new(),
                    unpacked_dims: Vec::new(),
                },
                ModulePort {
                    name: "in".to_owned(),
                    direction: PortDirection::Input,
                    dims: vec!["[(WIDTH)-1:0]".to_owned()],
                    unpacked_dims: Vec::new(),
                },
                ModulePort {
                    name: "out".to_owned(),
                    direction: PortDirection::Output,
                    dims: vec!["[3:0]".to_owned()],
                    unpacked_dims: Vec::new(),
                },
            ]
        );
    }

    #[test]
    fn parses_systemverilog_parameters_and_ports() {
        let modules = module_declarations(
            Language::SystemVerilog,
            Path::new("test.sv"),
            "module sample #(parameter WIDTH = 8, parameter signed NEG = -1, localparam SKIP = 2) (input logic clk, input logic [WIDTH-1:0] in, output logic [7:0] out [0:3]); endmodule\n",
        );

        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].name, "sample");
        assert_eq!(
            modules[0].params,
            [
                ModuleParameter {
                    name: "WIDTH".to_owned(),
                    default: Some("8".to_owned()),
                    is_type: false,
                    has_default: true,
                },
                ModuleParameter {
                    name: "NEG".to_owned(),
                    default: Some("-1".to_owned()),
                    is_type: false,
                    has_default: true,
                },
            ]
        );
        assert_eq!(modules[0].ports.len(), 3);
        assert_eq!(modules[0].ports[1].direction, PortDirection::Input);
        assert_eq!(modules[0].ports[1].dims, vec!["[WIDTH-1:0]"]);
        assert!(modules[0].ports[1].unpacked_dims.is_empty());
        assert_eq!(modules[0].ports[2].direction, PortDirection::Output);
        assert_eq!(modules[0].ports[2].dims, vec!["[7:0]"]);
        assert_eq!(modules[0].ports[2].unpacked_dims, vec!["[0:3]"]);
    }

    #[test]
    fn sv_template_for_vectored_unpacked_type_param_and_interface_sv_module_is_valid_sv() {
        let dut_src = r#"
interface bus_if;
    logic valid;
endinterface

typedef logic [7:0] byte_t;
typedef logic [7:0] row_t [0:3];

module fancy #(
    parameter WIDTH = 8,
    parameter DEPTH = 2,
    parameter type DATA_T = logic [3:0],
    parameter type REQ_T
) (
    input  logic              clk,
    input  logic [WIDTH-1:0]  din,
    input  logic [7:0]        mem_in [0:3],
    input  byte_t             b,
    input  byte_t [WIDTH-1:0] dyn_bytes,
    input  row_t              rows [0:DEPTH-1],
    input  DATA_T             typed_in,
    output logic [3:0][7:0]   mat_out,
    inout  wire  [1:0]        io_bus,
    bus_if                    bus
);
endmodule
"#;
        let modules = module_declarations(Language::SystemVerilog, Path::new("fancy.sv"), dut_src);
        assert_eq!(modules.len(), 1);
        let decl = &modules[0];
        assert_eq!(decl.interface_ports, vec!["bus"]);

        let sv_tb = system_verilog_testbench_template(decl);
        assert!(sv_tb.contains("localparam WIDTH = 8;"), "{sv_tb}");
        assert!(sv_tb.contains("localparam DEPTH = 2;"), "{sv_tb}");
        // Defaulted type parameter should NOT be overridden with mismatched `logic`.
        assert!(
            !sv_tb.contains("localparam type DATA_T"),
            "defaulted type param should keep its default:\n{sv_tb}"
        );
        assert!(
            sv_tb.contains("DATA_T is a type parameter with a default type"),
            "{sv_tb}"
        );
        // Required type parameter gets a valid placeholder localparam type.
        assert!(sv_tb.contains("localparam type REQ_T = logic;"), "{sv_tb}");
        assert!(sv_tb.contains("logic [WIDTH-1:0] din = 0;"), "{sv_tb}");
        assert!(sv_tb.contains("logic [7:0] mem_in [0:3];"), "{sv_tb}");
        assert!(sv_tb.contains("logic [7:0] b = 0;"), "{sv_tb}");
        // Param-dependent arrays of typedefs preserve both outer param dim and inner typedef dims.
        assert!(
            sv_tb.contains("logic [WIDTH-1:0][7:0] dyn_bytes = 0;"),
            "{sv_tb}"
        );
        assert!(
            sv_tb.contains("logic [7:0] rows [0:DEPTH-1][0:3];"),
            "{sv_tb}"
        );
        assert!(sv_tb.contains("logic [3:0] typed_in = 0;"), "{sv_tb}");
        assert!(sv_tb.contains("logic [3:0][7:0] mat_out;"), "{sv_tb}");
        assert!(sv_tb.contains("wire [1:0] io_bus;"), "{sv_tb}");
        assert!(
            sv_tb.contains("TODO: instantiate interface for port `bus`"),
            "{sv_tb}"
        );
        assert!(
            !sv_tb.contains(">="),
            "must not emit ternary size exprs:\n{sv_tb}"
        );

        // Verify generated SV testbench parses cleanly with zero syntax errors.
        let analysis = analyze(
            &[
                SvSource {
                    file: FileId(0),
                    path: PathBuf::from("fancy.sv"),
                    text: dut_src.to_owned(),
                },
                SvSource {
                    file: FileId(1),
                    path: PathBuf::from("fancy_tb.sv"),
                    text: sv_tb.clone(),
                },
            ],
            &[],
            &SvOptions {
                lint: false,
                ..SvOptions::default()
            },
        );
        let tb_errors: Vec<_> = analysis
            .diagnostics
            .iter()
            .filter(|d| {
                d.file == FileId(1)
                    && d.severity == alchitry_diagnostics::Severity::Error
                    && d.code != "port-not-connected"
            })
            .collect();
        assert!(tb_errors.is_empty(), "errors: {tb_errors:#?}\n{sv_tb}");

        let py_tb = python_testbench_template(decl);
        assert!(
            py_tb.contains("DATA_T is a SystemVerilog type parameter"),
            "{py_tb}"
        );
        assert!(!py_tb.contains("DATA_T=1"), "{py_tb}");
        assert!(!py_tb.contains("REQ_T=1"), "{py_tb}");
        assert!(py_tb.contains("interface port `bus`"), "{py_tb}");
    }

    #[test]
    fn sv_module_declarations_resolve_project_headers_and_packages() {
        let pkg = SvSource {
            file: FileId(1),
            path: PathBuf::from("src/types_pkg.sv"),
            text: "package types_pkg; typedef logic [15:0] word_t; endpackage\n".to_owned(),
        };
        let hdr = SvSource {
            file: FileId(2),
            path: PathBuf::from("src/defs.svh"),
            text: "`define DATA_W 12\n".to_owned(),
        };
        let mod_src = "`include \"defs.svh\"\nmodule consumer import types_pkg::*; (input word_t w, output logic [`DATA_W-1:0] y); endmodule\n";
        let modules = module_declarations_with_sv_context(
            Language::SystemVerilog,
            Path::new("src/consumer.sv"),
            mod_src,
            &[pkg],
            &[hdr],
        );
        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].ports[0].dims, vec!["[15:0]"]);
        assert_eq!(modules[0].ports[1].dims, vec!["[11:0]"]);
    }

    fn sample_lucid_module() -> ModuleDeclaration {
        ModuleDeclaration {
            name: "sample".to_owned(),
            language: Language::Lucid,
            params: vec![
                ModuleParameter {
                    name: "WIDTH".to_owned(),
                    default: Some("8".to_owned()),
                    is_type: false,
                    has_default: true,
                },
                ModuleParameter {
                    name: "REQUIRED".to_owned(),
                    default: None,
                    is_type: false,
                    has_default: false,
                },
                ModuleParameter {
                    name: "MODE".to_owned(),
                    default: Some("MODE_A".to_owned()),
                    is_type: false,
                    has_default: true,
                },
            ],
            ports: vec![
                ModulePort {
                    name: "clk".to_owned(),
                    direction: PortDirection::Input,
                    dims: Vec::new(),
                    unpacked_dims: Vec::new(),
                },
                ModulePort {
                    name: "rst_n".to_owned(),
                    direction: PortDirection::Input,
                    dims: Vec::new(),
                    unpacked_dims: Vec::new(),
                },
                ModulePort {
                    name: "in".to_owned(),
                    direction: PortDirection::Input,
                    dims: vec!["[7:0]".to_owned()],
                    unpacked_dims: Vec::new(),
                },
                ModulePort {
                    name: "out".to_owned(),
                    direction: PortDirection::Output,
                    dims: vec!["[3:0]".to_owned()],
                    unpacked_dims: Vec::new(),
                },
            ],
            interface_ports: Vec::new(),
        }
    }

    #[test]
    fn python_template_targets_lucid_module_and_includes_signal_boilerplate() {
        let template = python_testbench_template(&sample_lucid_module());

        assert!(template.contains("@alchitry.target(\"sample\", WIDTH=8, REQUIRED=1)"));
        assert!(template.contains("io = alchitry.lucid(dut)"));
        assert!(template.contains("alchitry.clock(io.clk, \"100MHz\")"));
        assert!(template.contains("await alchitry.reset(io.rst_n, cycles=2, active_low=True"));
        assert!(template.contains("io.in_.value = 0"));
        assert!(template.contains("TODO: choose a suitable value for required parameter REQUIRED"));
        assert!(template.contains("non-decimal default `MODE_A`"));
        assert!(template.contains("# assert int(io.out.value) == 0"));
    }

    #[test]
    fn sv_template_targets_lucid_module_and_includes_signal_boilerplate() {
        let sv_template = system_verilog_testbench_template(&sample_lucid_module());

        assert!(sv_template.contains("`timescale 1ns/1ps"));
        assert!(sv_template.contains("module sample_tb;"));
        assert!(sv_template.contains("localparam WIDTH = 8;"));
        assert!(sv_template.contains("localparam REQUIRED = 1;"));
        assert!(sv_template.contains("logic clk = 0;"));
        assert!(sv_template.contains("logic rst_n = 0;"));
        assert!(sv_template.contains("logic [7:0] in = 0;"));
        assert!(sv_template.contains("logic [3:0] out;"));
        assert!(sv_template.contains("sample #(.WIDTH(WIDTH), .REQUIRED(REQUIRED)) dut ("));
        assert!(sv_template.contains("always #5 clk = ~clk;"));
        assert!(sv_template.contains("rst_n = 1;"));
        assert!(sv_template.contains("$finish;"));
    }

    #[test]
    fn python_template_targets_sv_module_with_dut_and_keyword_getattr() {
        let sv_module = ModuleDeclaration {
            language: Language::SystemVerilog,
            ..sample_lucid_module()
        };
        let template = python_testbench_template(&sv_module);
        assert!(!template.contains("alchitry.lucid(dut)"));
        assert!(template.contains("alchitry.clock(dut.clk, \"100MHz\")"));
        assert!(template.contains("getattr(dut, \"in\").value = 0"));
    }

    #[test]
    fn parses_inout_multidim_lucid_ports_and_skips_globals() {
        let modules = module_declarations(
            Language::Lucid,
            Path::new("bus.luc"),
            "global Shared { const X = 1 }\nmodule bus (inout sda[2][4], input en) {}\n",
        );
        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].name, "bus");
        assert_eq!(
            modules[0].ports[0],
            ModulePort {
                name: "sda".to_owned(),
                direction: PortDirection::InOut,
                dims: vec!["[1:0]".to_owned(), "[3:0]".to_owned()],
                unpacked_dims: Vec::new(),
            }
        );

        let sv_tb = system_verilog_testbench_template(&modules[0]);
        assert!(sv_tb.contains("wire [1:0][3:0] sda;"), "{sv_tb}");
        let py_tb = python_testbench_template(&modules[0]);
        assert!(!py_tb.contains("io.sda.value = 0"), "{py_tb}");
    }

    #[test]
    fn templates_handle_combinational_modules_and_active_high_reset() {
        let comb = ModuleDeclaration {
            name: "adder".to_owned(),
            language: Language::Lucid,
            params: Vec::new(),
            ports: vec![
                ModulePort {
                    name: "a".to_owned(),
                    direction: PortDirection::Input,
                    dims: vec!["[3:0]".to_owned()],
                    unpacked_dims: Vec::new(),
                },
                ModulePort {
                    name: "y".to_owned(),
                    direction: PortDirection::Output,
                    dims: vec!["[3:0]".to_owned()],
                    unpacked_dims: Vec::new(),
                },
            ],
            interface_ports: Vec::new(),
        };
        let py_comb = python_testbench_template(&comb);
        assert!(py_comb.contains("await Timer(10, unit=\"ns\")"));
        assert!(!py_comb.contains("await ClockCycles"));
        assert!(!py_comb.contains("alchitry.clock"));
        let sv_comb = system_verilog_testbench_template(&comb);
        assert!(!sv_comb.contains("always #5"));
        assert!(sv_comb.contains("#10;"));

        let active_high = ModuleDeclaration {
            name: "reg_cell".to_owned(),
            language: Language::Lucid,
            params: Vec::new(),
            ports: vec![
                ModulePort {
                    name: "rst".to_owned(),
                    direction: PortDirection::Input,
                    dims: Vec::new(),
                    unpacked_dims: Vec::new(),
                },
                ModulePort {
                    name: "q".to_owned(),
                    direction: PortDirection::Output,
                    dims: Vec::new(),
                    unpacked_dims: Vec::new(),
                },
            ],
            interface_ports: Vec::new(),
        };
        let py_rst = python_testbench_template(&active_high);
        assert!(
            py_rst.contains("await alchitry.reset(io.rst, cycles=2, active_low=False, clock=None)")
        );
        let sv_rst = system_verilog_testbench_template(&active_high);
        assert!(sv_rst.contains("logic rst = 1;"));
        assert!(sv_rst.contains("#20;"));
        assert!(sv_rst.contains("rst = 0;"));
    }

    #[test]
    fn sv_bits_decimal_formats_empty_wide_and_negative_values() {
        use super::sv_bits_decimal;

        assert_eq!(sv_bits_decimal(&[], false).as_deref(), Some("0"));

        // 2^80 (81 bits, LSB-first: 80 zeros followed by 1) exceeds u64.
        let mut wide_pos = vec![false; 81];
        wide_pos[80] = true;
        assert_eq!(
            sv_bits_decimal(&wide_pos, false).as_deref(),
            Some("1208925819614629174706176")
        );

        // -2^80 in 81-bit two's complement (MSB = 1, rest 0).
        assert_eq!(
            sv_bits_decimal(&wide_pos, true).as_deref(),
            Some("-1208925819614629174706176")
        );

        // -5 in 4-bit two's complement: 1011 -> LSB-first [true, true, false, true].
        assert_eq!(
            sv_bits_decimal(&[true, true, false, true], true).as_deref(),
            Some("-5")
        );
    }

    #[test]
    fn parses_hls_module_and_pipeline_synthesized_ports() {
        let src = "\
hls module sum_mem #(N = 8) (
    mem buf[16][8],
    signed fixed<8, 8> input gain,
    output acc[16]
) {
    acc = 0
}

#[backpressure]
hls pipeline fp_scale (
    float32 input x,
    float32 output y
) {
    y = x
}
";
        let modules = module_declarations(Language::Lucid, Path::new("hls.luc"), src);
        assert_eq!(modules.len(), 2);

        assert_eq!(modules[0].name, "sum_mem");
        assert_eq!(modules[0].params.len(), 1);
        assert_eq!(modules[0].params[0].name, "N");
        let m0_ports: Vec<(&str, PortDirection, Vec<&str>)> = modules[0]
            .ports
            .iter()
            .map(|p| {
                (
                    p.name.as_str(),
                    p.direction,
                    p.dims.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        assert_eq!(
            m0_ports,
            vec![
                ("clk", PortDirection::Input, vec![]),
                ("rst", PortDirection::Input, vec![]),
                ("start", PortDirection::Input, vec![]),
                ("done", PortDirection::Output, vec![]),
                ("busy", PortDirection::Output, vec![]),
                ("buf_addr", PortDirection::Output, vec!["[3:0]"]),
                ("buf_rdata", PortDirection::Input, vec!["[7:0]"]),
                ("buf_wdata", PortDirection::Output, vec!["[7:0]"]),
                ("buf_we", PortDirection::Output, vec![]),
                ("buf_ce", PortDirection::Output, vec![]),
                ("gain", PortDirection::Input, vec!["[15:0]"]),
                ("acc", PortDirection::Output, vec!["[15:0]"]),
            ]
        );

        assert_eq!(modules[1].name, "fp_scale");
        let m1_ports: Vec<(&str, PortDirection, Vec<&str>)> = modules[1]
            .ports
            .iter()
            .map(|p| {
                (
                    p.name.as_str(),
                    p.direction,
                    p.dims.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        assert_eq!(
            m1_ports,
            vec![
                ("clk", PortDirection::Input, vec![]),
                ("rst", PortDirection::Input, vec![]),
                ("in_valid", PortDirection::Input, vec![]),
                ("out_valid", PortDirection::Output, vec![]),
                ("in_ready", PortDirection::Output, vec![]),
                ("out_ready", PortDirection::Input, vec![]),
                ("x", PortDirection::Input, vec!["[31:0]"]),
                ("y", PortDirection::Output, vec!["[31:0]"]),
            ]
        );

        let edge_src = "\
hls module edge_cases #(N = 16, W = 12) (
    input clk,
    input rst,
    mem single[1][8],
    signed fixed<4, 4> mem param_buf[N],
    float16 stream input a,
    bfloat16 stream output b
) {
    b = 0.0
}
";
        let edge_modules = module_declarations(Language::Lucid, Path::new("edge.luc"), edge_src);
        assert_eq!(edge_modules.len(), 1);
        let edge_ports: Vec<(&str, PortDirection, Vec<&str>)> = edge_modules[0]
            .ports
            .iter()
            .map(|p| {
                (
                    p.name.as_str(),
                    p.direction,
                    p.dims.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        assert_eq!(
            edge_ports,
            vec![
                ("start", PortDirection::Input, vec![]),
                ("done", PortDirection::Output, vec![]),
                ("busy", PortDirection::Output, vec![]),
                ("clk", PortDirection::Input, vec![]),
                ("rst", PortDirection::Input, vec![]),
                ("single_addr", PortDirection::Output, vec![]),
                ("single_rdata", PortDirection::Input, vec!["[7:0]"]),
                ("single_wdata", PortDirection::Output, vec!["[7:0]"]),
                ("single_we", PortDirection::Output, vec![]),
                ("single_ce", PortDirection::Output, vec![]),
                (
                    "param_buf_addr",
                    PortDirection::Output,
                    vec!["[($clog2(N))-1:0]"]
                ),
                ("param_buf_rdata", PortDirection::Input, vec!["[7:0]"]),
                ("param_buf_wdata", PortDirection::Output, vec!["[7:0]"]),
                ("param_buf_we", PortDirection::Output, vec![]),
                ("param_buf_ce", PortDirection::Output, vec![]),
                ("a", PortDirection::Input, vec!["[15:0]"]),
                ("b", PortDirection::Output, vec!["[15:0]"]),
            ]
        );
    }
}
