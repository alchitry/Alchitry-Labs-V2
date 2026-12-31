use std::path::Path;

use alchitry_project::{SvComponentPortDirection, extract_sv_component_signature};
use lucid_syntax::{SyntaxKind, ast};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PortDirection {
    Input,
    Output,
    Inout,
    Ref,
    Interface,
}

impl PortDirection {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
            Self::Inout => "inout",
            Self::Ref => "ref",
            Self::Interface => "interface",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModuleParam {
    pub(crate) name: String,
    pub(crate) default: Option<String>,
    pub(crate) constraint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModulePort {
    pub(crate) direction: PortDirection,
    pub(crate) signed: bool,
    pub(crate) name: String,
    pub(crate) width: Option<String>,
}

impl ModulePort {
    pub(crate) fn formatted_type(&self) -> String {
        match (self.signed, self.width.as_deref()) {
            (true, Some(width)) => format!("signed {width}"),
            (true, None) => "signed 1".to_owned(),
            (false, Some(width)) => width.to_owned(),
            (false, None) => "1".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModuleSignature {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) module_name: String,
    pub(crate) params: Vec<ModuleParam>,
    pub(crate) ports: Vec<ModulePort>,
}

/// Parses a component's primary module signature from its source code.
///
/// Supports Lucid (`.luc`, including `hls module` / `hls pipeline`) via `lucid_syntax`
/// and Verilog / SystemVerilog (`.v`, `.sv`) via `sv_adapter` (`astli` CST). Non-module
/// files (such as `.acf` constraints, `.svh`/`.vh` headers without modules, or global-only
/// `.luc` files) return `None`.
pub(crate) fn parse_component_signature(file_path: &str, source: &str) -> Option<ModuleSignature> {
    let extension = Path::new(file_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase());
    match extension.as_deref() {
        Some("luc") => parse_lucid_signature(source),
        Some("v" | "sv") => parse_verilog_signature(source),
        _ => None,
    }
}

fn parse_lucid_signature(source: &str) -> Option<ModuleSignature> {
    let parsed = lucid_syntax::parse(source);
    let tree = parsed.tree();
    let (module_name, param_list, port_list) = tree.items().find_map(|item| match item {
        ast::Item::Module(module) => Some((
            module.name()?.text(),
            module.param_list(),
            module.port_list(),
        )),
        ast::Item::HlsModule(module) => Some((
            module.name()?.text(),
            module.param_list(),
            module.port_list(),
        )),
        ast::Item::Global(_) => None,
    })?;
    if module_name.is_empty() {
        return None;
    }

    let mut params = Vec::new();
    if let Some(param_list) = param_list {
        for param in param_list.params() {
            let Some(name) = param.name().map(|name| name.text()) else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            let default = param.default().and_then(|param_default| {
                // Test-only values (`~`) are only for standalone module checking and are not defaults.
                let is_test_only =
                    ast::support::token(param_default.syntax(), SyntaxKind::TILDE).is_some();
                if is_test_only {
                    None
                } else {
                    param_default
                        .expr()
                        .map(|expr| clean_syntax_text(expr.syntax().text().to_string()))
                        .filter(|expr| !expr.is_empty())
                }
            });
            let constraint = param
                .constraint()
                .and_then(|constraint| constraint.expr())
                .map(|expr| clean_syntax_text(expr.syntax().text().to_string()));
            params.push(ModuleParam {
                name,
                default,
                constraint,
            });
        }
    }

    let mut ports = Vec::new();
    if let Some(port_list) = port_list {
        for port in port_list.ports() {
            let Some(direction_token) = port.direction().and_then(|dir| dir.token()) else {
                continue;
            };
            let direction = match direction_token.kind() {
                SyntaxKind::INPUT_KW => PortDirection::Input,
                SyntaxKind::OUTPUT_KW => PortDirection::Output,
                SyntaxKind::INOUT_KW => PortDirection::Inout,
                _ => continue,
            };
            let Some(name) = port.name().map(|name| name.text()) else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            let width = port
                .width()
                .map(|width| clean_syntax_text(width.syntax().text().to_string()))
                .filter(|width| !width.is_empty());
            ports.push(ModulePort {
                direction,
                signed: port.is_signed(),
                name,
                width,
            });
        }
    }

    Some(ModuleSignature {
        module_name,
        params,
        ports,
    })
}

fn parse_verilog_signature(source: &str) -> Option<ModuleSignature> {
    let sig = extract_sv_component_signature(source)?;
    let params = sig
        .params
        .into_iter()
        .map(|param| ModuleParam {
            name: param.name,
            default: param.default,
            constraint: param.type_label,
        })
        .collect();
    let ports = sig
        .ports
        .into_iter()
        .map(|port| ModulePort {
            direction: match port.direction {
                SvComponentPortDirection::Input => PortDirection::Input,
                SvComponentPortDirection::Output => PortDirection::Output,
                SvComponentPortDirection::Inout => PortDirection::Inout,
                SvComponentPortDirection::Ref => PortDirection::Ref,
                SvComponentPortDirection::Interface => PortDirection::Interface,
            },
            signed: port.signed,
            name: port.name,
            width: port.type_or_width,
        })
        .collect();
    Some(ModuleSignature {
        module_name: sig.module_name,
        params,
        ports,
    })
}

fn clean_syntax_text(raw: String) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_whitespace = false;
    let bytes = raw.as_bytes();
    let mut index = 0;
    let mut in_string = false;

    while index < bytes.len() {
        if in_string {
            let ch = raw[index..].chars().next().unwrap();
            out.push(ch);
            if ch == '\\' && index + 1 < bytes.len() {
                index += ch.len_utf8();
                let escaped = raw[index..].chars().next().unwrap();
                out.push(escaped);
                index += escaped.len_utf8();
                continue;
            }
            if ch == '"' {
                in_string = false;
            }
            index += ch.len_utf8();
            continue;
        }
        if bytes[index..].starts_with(b"//") {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            in_whitespace = true;
            continue;
        }
        if bytes[index..].starts_with(b"/*") {
            index += 2;
            while index + 1 < bytes.len() && !bytes[index..].starts_with(b"*/") {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
            in_whitespace = true;
            continue;
        }
        let ch = raw[index..].chars().next().unwrap();
        if ch == '"' {
            if in_whitespace && !out.is_empty() {
                out.push(' ');
            }
            in_whitespace = false;
            in_string = true;
            out.push(ch);
        } else if ch.is_whitespace() {
            in_whitespace = true;
        } else {
            if in_whitespace && !out.is_empty() {
                out.push(' ');
            }
            in_whitespace = false;
            out.push(ch);
        }
        index += ch.len_utf8();
    }
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use alchitry_library::ComponentLibrary;

    use super::{
        PortDirection, parse_component_signature, parse_lucid_signature, parse_verilog_signature,
    };

    #[test]
    fn parses_lucid_uart_tx_signature_omitting_test_only_defaults() {
        let catalog = ComponentLibrary::default().catalog();
        let uart_tx = catalog
            .iter()
            .find(|entry| entry.file == "Interfaces/uart_tx.luc")
            .expect("uart_tx built-in component should exist");

        let signature = parse_component_signature(&uart_tx.file, &uart_tx.component.text)
            .expect("uart_tx should parse");
        assert_eq!(signature.module_name, "uart_tx");
        assert_eq!(signature.params.len(), 2);
        assert_eq!(signature.params[0].name, "CLK_FREQ");
        // CLK_FREQ ~ 100_000_000 is test-only and must not be reported as a default.
        assert_eq!(signature.params[0].default, None);
        assert_eq!(
            signature.params[0].constraint.as_deref(),
            Some("CLK_FREQ > 0")
        );
        assert_eq!(signature.params[1].name, "BAUD");
        assert_eq!(signature.params[1].default, None);

        assert_eq!(signature.ports.len(), 6);
        assert_eq!(signature.ports[0].name, "clk");
        assert_eq!(signature.ports[0].direction, PortDirection::Input);
        assert_eq!(signature.ports[4].name, "data");
        assert_eq!(signature.ports[4].width.as_deref(), Some("[8]"));
    }

    #[test]
    fn distinguishes_lucid_real_defaults_from_test_only_defaults() {
        let catalog = ComponentLibrary::default().catalog();
        let button = catalog
            .iter()
            .find(|entry| entry.file == "Conditioning/button_conditioner.luc")
            .expect("button_conditioner built-in component should exist");

        let signature = parse_component_signature(&button.file, &button.component.text)
            .expect("button_conditioner should parse");
        assert_eq!(signature.params.len(), 3);
        assert_eq!(signature.params[0].name, "CLK_FREQ");
        assert_eq!(signature.params[0].default, None);
        assert_eq!(signature.params[1].name, "MIN_DELAY");
        assert_eq!(signature.params[1].default.as_deref(), Some("20"));
        assert_eq!(signature.params[2].name, "NUM_SYNC");
        assert_eq!(signature.params[2].default.as_deref(), Some("2"));

        // Verify a bitwise invert `~` inside a real `=` default expression is preserved.
        let synthetic = r#"
            module demo #(
                TEST_ONLY ~ 10 : TEST_ONLY > 0,
                INVERTED_DEFAULT = ~0,
                NO_DEFAULT : NO_DEFAULT > 1,
                PLAIN_DEFAULT = 42
            )(
                input clk
            ) {}
        "#;
        let parsed = parse_lucid_signature(synthetic).expect("synthetic module should parse");
        assert_eq!(parsed.params.len(), 4);
        assert_eq!(parsed.params[0].default, None);
        assert_eq!(parsed.params[1].default.as_deref(), Some("~0"));
        assert_eq!(parsed.params[2].default, None);
        assert_eq!(parsed.params[3].default.as_deref(), Some("42"));
    }

    #[test]
    fn parses_lucid_hls_module_signature() {
        let hls_source = r#"
            hls module fir_core #(
                TAPS = 4 : TAPS > 0
            ) (
                signed input sample[16],
                signed output result[16]
            ) {
                result = sample
            }
        "#;
        let sig = parse_lucid_signature(hls_source).expect("hls module should parse");
        assert_eq!(sig.module_name, "fir_core");
        assert_eq!(sig.params.len(), 1);
        assert_eq!(sig.params[0].name, "TAPS");
        assert_eq!(sig.params[0].default.as_deref(), Some("4"));
        assert_eq!(sig.ports.len(), 2);
        assert_eq!(sig.ports[0].name, "sample");
        assert_eq!(sig.ports[0].direction, PortDirection::Input);
        assert!(sig.ports[0].signed);
        assert_eq!(sig.ports[1].name, "result");
        assert_eq!(sig.ports[1].direction, PortDirection::Output);
        assert!(sig.ports[1].signed);
    }

    #[test]
    fn parses_verilog_simple_ram_signature() {
        let catalog = ComponentLibrary::default().catalog();
        let simple_ram = catalog
            .iter()
            .find(|entry| entry.file == "Memory/simple_ram.v")
            .expect("simple_ram built-in component should exist");

        let signature = parse_component_signature(&simple_ram.file, &simple_ram.component.text)
            .expect("simple_ram should parse");
        assert_eq!(signature.module_name, "simple_ram");
        assert_eq!(signature.params.len(), 2);
        assert_eq!(signature.params[0].name, "WIDTH");
        assert_eq!(signature.params[0].default.as_deref(), Some("1"));
        assert_eq!(signature.params[1].name, "ENTRIES");
        assert_eq!(signature.params[1].default.as_deref(), Some("1"));

        let port_names: Vec<&str> = signature.ports.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            port_names,
            vec!["clk", "address", "read_data", "write_data", "write_enable"]
        );
        assert_eq!(
            signature.ports[1].width.as_deref(),
            Some("[$clog2(ENTRIES)-1:0]")
        );
        assert_eq!(signature.ports[2].direction, PortDirection::Output);
        assert_eq!(signature.ports[2].width.as_deref(), Some("[WIDTH-1:0]"));
    }

    #[test]
    fn parses_systemverilog_typed_signed_interfaces_ref_and_non_ansi_modules() {
        let sv_source = r#"
            module dsp_mac #(
                parameter int WIDTH = 16,
                parameter logic [3:0] SCALE = 4'd2,
                parameter type DATA_T = bus_pkg::sample_t
            )(
                input logic clk, rst,
                input logic signed [WIDTH-1:0] a, b,
                input bus_pkg::pkt_t pkt_in,
                inout wire [7:0] bus,
                ref logic [3:0] tap_buf,
                axi_if.master m_axi,
                output logic signed [WIDTH*2-1:0] acc
            );
            endmodule
        "#;
        let signature = parse_verilog_signature(sv_source).expect("SV module should parse");
        assert_eq!(signature.module_name, "dsp_mac");
        assert_eq!(signature.params.len(), 3);
        assert_eq!(signature.params[0].name, "WIDTH");
        assert_eq!(signature.params[0].default.as_deref(), Some("16"));
        assert_eq!(signature.params[1].name, "SCALE");
        assert_eq!(signature.params[1].default.as_deref(), Some("4'd2"));
        assert_eq!(signature.params[2].name, "DATA_T");
        assert_eq!(signature.params[2].constraint.as_deref(), Some("type"));
        assert_eq!(
            signature.params[2].default.as_deref(),
            Some("bus_pkg::sample_t")
        );
        assert_eq!(signature.ports.len(), 9);
        assert_eq!(signature.ports[1].name, "rst");
        assert_eq!(signature.ports[1].direction, PortDirection::Input);
        assert!(signature.ports[2].signed);
        assert_eq!(signature.ports[2].width.as_deref(), Some("[WIDTH-1:0]"));
        assert!(signature.ports[3].signed);
        assert_eq!(signature.ports[3].name, "b");
        assert_eq!(signature.ports[4].name, "pkt_in");
        assert_eq!(signature.ports[4].width.as_deref(), Some("bus_pkg::pkt_t"));
        assert_eq!(signature.ports[5].direction, PortDirection::Inout);
        assert_eq!(signature.ports[6].direction, PortDirection::Ref);
        assert_eq!(signature.ports[6].width.as_deref(), Some("[3:0]"));
        assert_eq!(signature.ports[7].direction, PortDirection::Interface);
        assert_eq!(signature.ports[7].width.as_deref(), Some("axi_if.master"));
        assert_eq!(signature.ports[8].direction, PortDirection::Output);

        let non_ansi = r#"
            module legacy_buf (clk, din, dout);
                input clk;
                input [7:0] din;
                output reg [7:0] dout;
            endmodule
        "#;
        let legacy = parse_verilog_signature(non_ansi).expect("non-ANSI module should parse");
        assert_eq!(legacy.module_name, "legacy_buf");
        assert_eq!(legacy.ports.len(), 3);
        assert_eq!(legacy.ports[1].name, "din");
        assert_eq!(legacy.ports[1].width.as_deref(), Some("[7:0]"));
        assert_eq!(legacy.ports[2].direction, PortDirection::Output);
    }

    #[test]
    fn parses_lucid_global_only_file_as_none() {
        let global_only = "global Dvi {\n    const CTRLTOKEN0 = 10b1101010100\n}\n";
        assert!(parse_lucid_signature(global_only).is_none());
    }

    #[test]
    fn all_builtin_library_components_parse_signatures() {
        let catalog = ComponentLibrary::default().catalog();
        assert!(!catalog.is_empty());

        let mut parsed_modules = 0usize;
        for entry in &catalog {
            let sig = parse_component_signature(&entry.file, &entry.component.text);
            if entry.file.ends_with(".acf") {
                assert!(
                    sig.is_none(),
                    "constraint file {} should not have a module signature",
                    entry.file
                );
                continue;
            }
            if entry.file.ends_with(".v") || entry.file.ends_with(".sv") {
                let sig = sig.unwrap_or_else(|| {
                    panic!(
                        "Verilog/SV component {} failed to parse signature",
                        entry.file
                    )
                });
                assert!(!sig.module_name.is_empty());
                assert!(
                    !sig.ports.is_empty(),
                    "Verilog/SV component {} should have ports",
                    entry.file
                );
                parsed_modules += 1;
            } else if entry.file.ends_with(".luc") {
                let has_module = lucid_syntax::parse(&entry.component.text)
                    .tree()
                    .items()
                    .any(|item| {
                        matches!(
                            item,
                            lucid_syntax::ast::Item::Module(_)
                                | lucid_syntax::ast::Item::HlsModule(_)
                        )
                    });
                if has_module {
                    let sig = sig.unwrap_or_else(|| {
                        panic!("Lucid component {} failed to parse signature", entry.file)
                    });
                    assert!(!sig.module_name.is_empty());
                    assert!(
                        !sig.ports.is_empty(),
                        "Lucid component {} should have ports",
                        entry.file
                    );
                    parsed_modules += 1;
                } else {
                    assert!(sig.is_none());
                }
            }
        }
        assert!(
            parsed_modules >= 46,
            "expected at least 46 parsed built-in modules, got {parsed_modules}"
        );
    }
}
