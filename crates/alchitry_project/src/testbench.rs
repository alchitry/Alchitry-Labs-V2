use std::path::Path;

use alchitry_diagnostics::FileId;
use lucid_syntax::{ast, parse};
use sv_adapter::{SvDirection, SvOptions, SvSource, analyze};

use crate::Language;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleDeclaration {
    pub name: String,
    pub language: Language,
    pub params: Vec<ModuleParameter>,
    pub ports: Vec<ModulePort>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleParameter {
    pub name: String,
    pub default: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModulePort {
    pub name: String,
    pub direction: PortDirection,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortDirection {
    Input,
    Output,
    InOut,
}

pub fn module_declarations(language: Language, path: &Path, text: &str) -> Vec<ModuleDeclaration> {
    match language {
        Language::Lucid => parse(text)
            .tree()
            .items()
            .filter_map(|item| match item {
                ast::Item::Module(module) => {
                    let name = module.name()?.text();
                    let params = module
                        .param_list()
                        .into_iter()
                        .flat_map(|list| list.params().collect::<Vec<_>>())
                        .filter_map(|param| {
                            Some(ModuleParameter {
                                name: param.name()?.text(),
                                default: param
                                    .default()
                                    .and_then(|default| default.expr())
                                    .map(|expr| expr.syntax().text().to_string()),
                            })
                        })
                        .collect();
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
                            })
                        })
                        .collect();
                    Some(ModuleDeclaration {
                        name,
                        language,
                        params,
                        ports,
                    })
                }
                ast::Item::Global(_) => None,
            })
            .collect(),
        Language::SystemVerilog => {
            let source = SvSource {
                file: FileId(0),
                path: path.to_path_buf(),
                text: text.to_owned(),
            };
            analyze(
                &[source],
                &[],
                &SvOptions {
                    lint: false,
                    ..SvOptions::default()
                },
            )
            .modules
            .into_iter()
            .filter(|module| module.file == FileId(0))
            .map(|module| ModuleDeclaration {
                name: module.name,
                language,
                params: module
                    .params
                    .into_iter()
                    .filter(|param| !param.local)
                    .map(|param| ModuleParameter {
                        name: param.name,
                        default: param
                            .default
                            .and_then(|bits| sv_bits_decimal(&bits.bits, bits.signed)),
                    })
                    .collect(),
                ports: module
                    .ports
                    .into_iter()
                    .map(|port| ModulePort {
                        name: port.name,
                        direction: match port.direction {
                            SvDirection::Input => PortDirection::Input,
                            SvDirection::Output => PortDirection::Output,
                            SvDirection::InOut => PortDirection::InOut,
                        },
                    })
                    .collect(),
            })
            .collect()
        }
        _ => Vec::new(),
    }
}

pub fn python_testbench_template(module: &ModuleDeclaration) -> String {
    let mut output = String::from(
        "import cocotb\nfrom cocotb.triggers import ClockCycles, ReadOnly, Timer\nimport alchitry\n\n\n",
    );
    let mut overrides = Vec::new();
    let mut parameter_notes = Vec::new();
    for param in &module.params {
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
    use std::path::Path;

    use super::{
        ModuleDeclaration, ModuleParameter, ModulePort, PortDirection, module_declarations,
        python_testbench_template,
    };
    use crate::Language;

    #[test]
    fn parses_lucid_module_parameters_and_ports() {
        let modules = module_declarations(
            Language::Lucid,
            Path::new("test.luc"),
            "module sample #(WIDTH=8, REQUIRED) (input clk, input in, output out) {}\n",
        );

        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].name, "sample");
        assert_eq!(
            modules[0].params,
            [
                ModuleParameter {
                    name: "WIDTH".to_owned(),
                    default: Some("8".to_owned()),
                },
                ModuleParameter {
                    name: "REQUIRED".to_owned(),
                    default: None,
                },
            ]
        );
        assert_eq!(
            modules[0].ports,
            [
                ModulePort {
                    name: "clk".to_owned(),
                    direction: PortDirection::Input,
                },
                ModulePort {
                    name: "in".to_owned(),
                    direction: PortDirection::Input,
                },
                ModulePort {
                    name: "out".to_owned(),
                    direction: PortDirection::Output,
                },
            ]
        );
    }

    #[test]
    fn parses_systemverilog_parameters_and_ports() {
        let modules = module_declarations(
            Language::SystemVerilog,
            Path::new("test.sv"),
            "module sample #(parameter WIDTH = 8, parameter signed NEG = -1, localparam SKIP = 2) (input logic clk, input logic in, output logic out); endmodule\n",
        );

        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].name, "sample");
        assert_eq!(
            modules[0].params,
            [
                ModuleParameter {
                    name: "WIDTH".to_owned(),
                    default: Some("8".to_owned()),
                },
                ModuleParameter {
                    name: "NEG".to_owned(),
                    default: Some("-1".to_owned()),
                },
            ]
        );
        assert_eq!(modules[0].ports.len(), 3);
        assert_eq!(modules[0].ports[1].direction, PortDirection::Input);
        assert_eq!(modules[0].ports[2].direction, PortDirection::Output);
    }

    #[test]
    fn template_targets_module_and_includes_signal_boilerplate() {
        let module = ModuleDeclaration {
            name: "sample".to_owned(),
            language: Language::Lucid,
            params: vec![
                ModuleParameter {
                    name: "WIDTH".to_owned(),
                    default: Some("8".to_owned()),
                },
                ModuleParameter {
                    name: "REQUIRED".to_owned(),
                    default: None,
                },
                ModuleParameter {
                    name: "MODE".to_owned(),
                    default: Some("MODE_A".to_owned()),
                },
            ],
            ports: vec![
                ModulePort {
                    name: "clk".to_owned(),
                    direction: PortDirection::Input,
                },
                ModulePort {
                    name: "rst_n".to_owned(),
                    direction: PortDirection::Input,
                },
                ModulePort {
                    name: "in".to_owned(),
                    direction: PortDirection::Input,
                },
                ModulePort {
                    name: "out".to_owned(),
                    direction: PortDirection::Output,
                },
            ],
        };
        let template = python_testbench_template(&module);

        assert!(template.contains("@alchitry.target(\"sample\", WIDTH=8, REQUIRED=1)"));
        assert!(template.contains("alchitry.clock(io.clk, \"100MHz\")"));
        assert!(template.contains("await alchitry.reset(io.rst_n, cycles=2, active_low=True"));
        assert!(template.contains("io.in_.value = 0"));
        assert!(template.contains("TODO: choose a suitable value for required parameter REQUIRED"));
        assert!(template.contains("non-decimal default `MODE_A`"));
        assert!(template.contains("# assert int(io.out.value) == 0"));

        let sv_module = ModuleDeclaration {
            language: Language::SystemVerilog,
            ..module
        };
        assert!(python_testbench_template(&sv_module).contains("alchitry.clock(dut.clk"));
        assert!(python_testbench_template(&sv_module).contains("getattr(dut, \"in\").value = 0"));
    }
}
