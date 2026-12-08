use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use sv_adapter::{SvModule, SvOptions, SvPort, SvSource, SvType, analyze};

fn modules(text: &str) -> Vec<SvModule> {
    let source = SvSource {
        file: FileId(9),
        path: PathBuf::from("interfaces.sv"),
        text: text.to_owned(),
    };
    analyze(&[source], &[], &SvOptions::default()).modules
}

fn port<'a>(module: &'a SvModule, name: &str) -> &'a SvPort {
    module
        .ports
        .iter()
        .find(|port| port.name == name)
        .unwrap_or_else(|| panic!("missing port {name} in {module:#?}"))
}

#[test]
fn extracts_ansi_parameters_signed_ports_arrays_and_parameter_dependent_widths() {
    let modules = modules(
        "module ansi #(parameter WIDTH = 8, parameter signed [3:0] MODE = 4'sd2) (\n\
         input logic clk,\n\
         input logic signed [WIDTH-1:0] data,\n\
         output logic [7:0] result,\n\
         input logic [1:0] words [0:2]\n\
         );\n\
         localparam MAGIC = 4'd3;\n\
         endmodule\n",
    );
    let module = modules.iter().find(|module| module.name == "ansi").unwrap();

    assert_eq!(module.file, FileId(9));
    assert_eq!(module.params.len(), 3);
    assert_eq!(module.params[0].name, "WIDTH");
    assert_eq!(module.params[0].default.as_ref().unwrap().bits.len(), 32);
    assert_eq!(module.params[1].name, "MODE");
    assert!(module.params[1].default.as_ref().unwrap().signed);
    assert_eq!(module.params[2].name, "MAGIC");
    assert!(module.params[2].local);

    let data = port(module, "data");
    assert!(data.signed);
    assert!(data.param_dependent);
    assert_eq!(data.ty, SvType::Bits(8));
    assert_eq!(data.dims.len(), 1);
    assert!(data.dims[0].contains("WIDTH"));
    assert!(data.dims[0].contains("+ 1"));

    let result = port(module, "result");
    assert!(!result.param_dependent);
    assert_eq!(result.ty, SvType::Bits(8));

    let words = port(module, "words");
    assert_eq!(words.ty, SvType::Array(3, Box::new(SvType::Bits(2))));
    assert_eq!(words.dims.len(), 2);
    assert!(words.dims[0].contains("(1)"));
    assert!(words.dims[0].contains("(0)"));
    assert!(words.dims[1].contains("+ 1"));
}

#[test]
fn extracts_non_ansi_directions_and_source_name_range() {
    let text = "module legacy(a, b);\ninput wire signed [3:0] a;\noutput reg b;\nendmodule\n";
    let modules = modules(text);
    let module = modules
        .iter()
        .find(|module| module.name == "legacy")
        .unwrap();

    assert_eq!(
        usize::from(module.name_range.start()),
        text.find("legacy").unwrap()
    );
    let input = port(module, "a");
    assert_eq!(input.direction, sv_adapter::SvDirection::Input);
    assert!(input.signed);
    assert_eq!(input.ty, SvType::Bits(4));
    assert_eq!(port(module, "b").direction, sv_adapter::SvDirection::Output);
}

#[test]
fn interface_ports_are_skipped() {
    let modules = modules(
        "interface bus_if; logic data; endinterface\n\
         module top(bus_if bus); endmodule\n",
    );
    let module = modules.iter().find(|module| module.name == "top").unwrap();

    assert!(module.ports.is_empty(), "{module:#?}");
}
