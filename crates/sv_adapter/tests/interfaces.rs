use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use sv_adapter::{
    SvDirection, SvInterfacePort, SvModule, SvOptions, SvPort, SvRange, SvSource, SvType, analyze,
};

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
    assert!(module.params[0].has_default);
    assert_eq!(module.params[0].default.as_ref().unwrap().bits.len(), 32);
    assert_eq!(module.params[1].name, "MODE");
    assert!(!module.params[1].local);
    assert!(module.params[1].has_default);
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
    assert_eq!(
        data.ty,
        SvType::Bits {
            width: 8,
            range: Some(SvRange { left: 7, right: 0 }),
        }
    );
    assert_eq!(data.dims.len(), 1);
    assert!(data.dims[0].contains("WIDTH"));
    assert!(data.dims[0].contains("+ 1"));

    let result = port(module, "result");
    assert_eq!(result.direction, SvDirection::Output);
    assert!(!result.signed);
    assert!(!result.param_dependent);
    assert_eq!(
        result.ty,
        SvType::Bits {
            width: 8,
            range: Some(SvRange { left: 7, right: 0 }),
        }
    );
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
    assert_eq!(
        words.ty,
        SvType::Array {
            size: 3,
            range: SvRange { left: 0, right: 2 },
            packed: false,
            element: Box::new(SvType::Bits {
                width: 2,
                range: Some(SvRange { left: 1, right: 0 }),
            }),
        }
    );
    assert!(words.ty.has_unpacked());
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
    assert_eq!(
        input.ty,
        SvType::Bits {
            width: 4,
            range: Some(SvRange { left: 3, right: 0 }),
        }
    );
    assert_eq!(port(module, "b").direction, SvDirection::Output);
    assert_eq!(
        port(module, "b").ty,
        SvType::Bits {
            width: 1,
            range: None,
        }
    );
}

#[test]
fn interface_ports_preserve_interface_name_and_modport() {
    let modules = modules(
        "interface bus_if;\n\
         logic data;\n\
         modport master(output data);\n\
         endinterface\n\
         module top(bus_if bus, bus_if.master m_bus); endmodule\n",
    );
    let module = modules.iter().find(|module| module.name == "top").unwrap();

    assert!(module.ports.is_empty(), "{module:#?}");
    assert_eq!(
        module.interface_ports,
        vec![
            SvInterfacePort {
                name: "bus".into(),
                interface_name: "bus_if".into(),
                modport: None,
            },
            SvInterfacePort {
                name: "m_bus".into(),
                interface_name: "bus_if".into(),
                modport: Some("master".into()),
            },
        ]
    );
}

#[test]
fn extracts_inout_ref_and_unspecified_port_directions() {
    let modules = modules(
        "module bidir(inout wire [3:0] pad, ref logic [7:0] shared); endmodule\n\
         module non_ansi(a); endmodule\n",
    );
    let bidir = modules
        .iter()
        .find(|module| module.name == "bidir")
        .unwrap();
    let pad = port(bidir, "pad");
    assert_eq!(pad.direction, SvDirection::InOut);
    assert_eq!(
        pad.ty,
        SvType::Bits {
            width: 4,
            range: Some(SvRange { left: 3, right: 0 }),
        }
    );
    assert_eq!(port(bidir, "shared").direction, SvDirection::Ref);

    let non_ansi = modules
        .iter()
        .find(|module| module.name == "non_ansi")
        .unwrap();
    assert_eq!(port(non_ansi, "a").direction, SvDirection::Unspecified);
}

#[test]
fn non_bit_and_type_parameters_preserve_has_default() {
    let modules = modules(
        "module params #(\n\
         parameter type T = logic [3:0],\n\
         parameter type REQ_T,\n\
         parameter real FREQ = 100.0,\n\
         parameter string MODE = \"FAST\",\n\
         parameter int REQ_N,\n\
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
    assert!(by_name("T").has_default);
    assert!(by_name("T").is_type);
    assert!(!by_name("REQ_T").has_default);
    assert!(by_name("REQ_T").is_type);
    assert_eq!(by_name("FREQ").default, None);
    assert!(by_name("FREQ").has_default);
    assert_eq!(by_name("MODE").default, None);
    assert!(by_name("MODE").has_default);
    assert!(!by_name("REQ_N").has_default);
    assert_eq!(by_name("UNK_X").default, None);
    assert!(by_name("UNK_X").has_default);
    assert_eq!(by_name("UNK_Z").default, None);
    assert!(by_name("UNK_Z").has_default);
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
fn extracts_multidim_packed_arrays_bounds_and_packed_structs() {
    let modules = modules(
        "typedef struct packed {\n\
         logic [3:0] hi;\n\
         logic [1:0] mid;\n\
         logic lo;\n\
         } pkt_t;\n\
         module packed_ports (\n\
         input logic [1:0][3:0] mat,\n\
         input logic [0:5] asc,\n\
         input logic [7:4] offset_desc,\n\
         output pkt_t pkt\n\
         );\n\
         endmodule\n",
    );
    let module = modules
        .iter()
        .find(|module| module.name == "packed_ports")
        .unwrap();

    assert_eq!(
        port(module, "mat").ty,
        SvType::Array {
            size: 2,
            range: SvRange { left: 1, right: 0 },
            packed: true,
            element: Box::new(SvType::Bits {
                width: 4,
                range: Some(SvRange { left: 3, right: 0 }),
            }),
        }
    );
    assert!(!port(module, "mat").ty.has_unpacked());
    assert_eq!(
        port(module, "asc").ty,
        SvType::Bits {
            width: 6,
            range: Some(SvRange { left: 0, right: 5 }),
        }
    );
    assert_eq!(
        port(module, "offset_desc").ty,
        SvType::Bits {
            width: 4,
            range: Some(SvRange { left: 7, right: 4 }),
        }
    );
    assert_eq!(
        port(module, "pkt").ty,
        SvType::Struct {
            name: Some("pkt_t".into()),
            width: 7,
            members: vec![
                (
                    "hi".into(),
                    SvType::Bits {
                        width: 4,
                        range: Some(SvRange { left: 3, right: 0 }),
                    }
                ),
                (
                    "mid".into(),
                    SvType::Bits {
                        width: 2,
                        range: Some(SvRange { left: 1, right: 0 }),
                    }
                ),
                (
                    "lo".into(),
                    SvType::Bits {
                        width: 1,
                        range: None,
                    }
                ),
            ],
        }
    );
}

#[test]
fn param_dependent_respects_identifier_word_boundaries() {
    let modules = modules(
        "`define WIDTH 8\n\
         package pkg;\n\
         localparam int W = 12;\n\
         endpackage\n\
         module boundary #(parameter W = 4) (\n\
         input logic [`WIDTH-1:0] macro_wide,\n\
         input logic [pkg::W-1:0] pkg_wide,\n\
         input logic [W-1:0] param_wide\n\
         );\n\
         endmodule\n",
    );
    let module = modules
        .iter()
        .find(|module| module.name == "boundary")
        .unwrap();

    assert!(!port(module, "macro_wide").param_dependent);
    assert!(!port(module, "pkg_wide").param_dependent);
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
fn excludes_independent_localparam_but_tracks_transitive_localparam_and_type_param() {
    let modules = modules(
        "module m #(\n\
         parameter int W = 8,\n\
         parameter type T = logic [7:0],\n\
         localparam int LP_CONST = 4,\n\
         localparam int LP_DERIVED = W * 2,\n\
         localparam int LP_CHAIN = LP_DERIVED + 1\n\
         ) (\n\
         input logic [LP_CONST-1:0] local_const,\n\
         input logic [W-1:0] param_wide,\n\
         input logic [LP_CHAIN-1:0] transitive_wide,\n\
         input T typed_port,\n\
         input logic [7:0] arr [4]\n\
         );\n\
         endmodule\n",
    );
    let module = modules.iter().find(|module| module.name == "m").unwrap();
    assert!(!port(module, "local_const").param_dependent);
    assert!(port(module, "param_wide").param_dependent);
    assert!(port(module, "transitive_wide").param_dependent);
    assert!(port(module, "typed_port").param_dependent);
    assert_eq!(
        port(module, "arr").dims,
        vec![
            "(4)".to_owned(),
            "((7) >= (0) ? (7) - (0) + 1 : (0) - (7) + 1)".to_owned()
        ]
    );
}
