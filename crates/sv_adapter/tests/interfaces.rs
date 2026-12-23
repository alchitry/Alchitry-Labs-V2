use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use sv_adapter::{SvDirection, SvModule, SvOptions, SvPort, SvSource, SvType, analyze};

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
fn extracts_ansi_parameters_and_localparams() {
    let modules = modules(
        "module ansi #(parameter WIDTH = 8, parameter signed [3:0] MODE = 4'sd2) ();\n\
         localparam MAGIC = 4'd3;\n\
         endmodule\n",
    );
    let module = modules.iter().find(|module| module.name == "ansi").unwrap();

    assert_eq!(module.file, FileId(9));
    assert_eq!(module.params.len(), 3);
    assert_eq!(module.params[0].name, "WIDTH");
    assert!(!module.params[0].local);
    assert_eq!(module.params[0].default.as_ref().unwrap().bits.len(), 32);
    assert_eq!(module.params[1].name, "MODE");
    assert!(!module.params[1].local);
    assert!(module.params[1].default.as_ref().unwrap().signed);
    assert_eq!(module.params[2].name, "MAGIC");
    assert!(module.params[2].local);
}

#[test]
fn extracts_signed_and_parameter_dependent_ports() {
    let modules = modules(
        "module ansi #(parameter WIDTH = 8) (\n\
         input logic clk,\n\
         input logic signed [WIDTH-1:0] data,\n\
         output logic [7:0] result\n\
         );\n\
         endmodule\n",
    );
    let module = modules.iter().find(|module| module.name == "ansi").unwrap();

    let data = port(module, "data");
    assert_eq!(data.direction, SvDirection::Input);
    assert!(data.signed);
    assert!(data.param_dependent);
    assert_eq!(data.ty, SvType::Bits(8));
    assert_eq!(data.dims.len(), 1);
    assert!(data.dims[0].contains("WIDTH"));
    assert!(data.dims[0].contains("+ 1"));

    let result = port(module, "result");
    assert_eq!(result.direction, SvDirection::Output);
    assert!(!result.signed);
    assert!(!result.param_dependent);
    assert_eq!(result.ty, SvType::Bits(8));
}

#[test]
fn extracts_unpacked_array_port_types_and_dimensions() {
    let modules = modules(
        "module ansi (\n\
         input logic [1:0] words [0:2]\n\
         );\n\
         endmodule\n",
    );
    let module = modules.iter().find(|module| module.name == "ansi").unwrap();

    let words = port(module, "words");
    assert_eq!(words.ty, SvType::Array(3, Box::new(SvType::Bits(2))));
    assert_eq!(words.dims.len(), 2);
    assert!(words.dims[0].contains("(2)"));
    assert!(words.dims[0].contains("(0)"));
    assert!(words.dims[1].contains("(1)"));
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
    assert_eq!(input.direction, SvDirection::Input);
    assert!(input.signed);
    assert_eq!(input.ty, SvType::Bits(4));
    assert_eq!(port(module, "b").direction, SvDirection::Output);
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

#[test]
fn extracts_inout_port_direction() {
    let modules = modules("module bidir(inout wire [3:0] pad); endmodule\n");
    let module = modules
        .iter()
        .find(|module| module.name == "bidir")
        .unwrap();
    let pad = port(module, "pad");

    assert_eq!(pad.direction, SvDirection::InOut);
    assert_eq!(pad.ty, SvType::Bits(4));
}

#[test]
fn type_parameters_and_unknown_bit_defaults_produce_none() {
    let modules = modules(
        "module params #(\n\
         parameter type T = logic [3:0],\n\
         parameter logic [3:0] UNK_X = 4'b10x1,\n\
         parameter logic [3:0] UNK_Z = 4'b0z00\n\
         ) ();\n\
         endmodule\n",
    );
    let module = modules
        .iter()
        .find(|module| module.name == "params")
        .unwrap();

    let by_name = |name: &str| {
        module
            .params
            .iter()
            .find(|param| param.name == name)
            .unwrap()
    };
    assert_eq!(by_name("T").default, None);
    assert_eq!(by_name("UNK_X").default, None);
    assert_eq!(by_name("UNK_Z").default, None);
}

#[test]
fn extracts_exact_parameter_bit_values() {
    let modules = modules(
        "module bits #(parameter logic [3:0] VAL = 4'b1010) ();\n\
         endmodule\n",
    );
    let module = modules.iter().find(|module| module.name == "bits").unwrap();
    let default = module.params[0].default.as_ref().unwrap();

    assert!(!default.signed);
    assert_eq!(default.bits, vec![false, true, false, true]);
}

#[test]
fn extracts_multidim_packed_arrays_and_ascending_vs_descending_ranges() {
    let modules = modules(
        "module packed_ports (\n\
         input logic [1:0][3:0] mat,\n\
         input logic [0:5] asc,\n\
         input logic [5:0] desc\n\
         );\n\
         endmodule\n",
    );
    let module = modules
        .iter()
        .find(|module| module.name == "packed_ports")
        .unwrap();

    assert_eq!(
        port(module, "mat").ty,
        SvType::Array(2, Box::new(SvType::Bits(4)))
    );
    assert_eq!(port(module, "asc").ty, SvType::Bits(6));
    assert_eq!(port(module, "desc").ty, SvType::Bits(6));
}

#[test]
fn param_dependent_respects_identifier_word_boundaries() {
    let modules = modules(
        "`define WIDTH 8\n\
         module boundary #(parameter W = 4) (\n\
         input logic [`WIDTH-1:0] macro_wide,\n\
         input logic [W-1:0] param_wide\n\
         );\n\
         endmodule\n",
    );
    let module = modules
        .iter()
        .find(|module| module.name == "boundary")
        .unwrap();

    assert!(!port(module, "macro_wide").param_dependent);
    assert!(port(module, "param_wide").param_dependent);
}

#[test]
fn excludes_interfaces_and_packages_from_modules() {
    let modules = modules(
        "package pkg; localparam int A = 1; endpackage\n\
         interface bus_if; logic valid; endinterface\n\
         module real_mod; endmodule\n",
    );

    let names: Vec<_> = modules.iter().map(|module| module.name.as_str()).collect();
    assert_eq!(names, vec!["real_mod"]);
}

#[test]
fn excludes_localparam_from_param_dependent_and_handles_single_unpacked_dim() {
    let modules = modules(
        "module m #(parameter W = 8, localparam LP = 4) (\n\
         input logic [LP-1:0] local_wide,\n\
         input logic [W-1:0] param_wide,\n\
         input logic [7:0] arr [4]\n\
         );\n\
         endmodule\n",
    );
    let module = modules.iter().find(|module| module.name == "m").unwrap();
    assert!(!port(module, "local_wide").param_dependent);
    assert!(port(module, "param_wide").param_dependent);
    assert_eq!(
        port(module, "arr").dims,
        vec![
            "(4)".to_owned(),
            "((7) >= (0) ? (7) - (0) + 1 : (0) - (7) + 1)".to_owned()
        ]
    );
}
