use std::path::PathBuf;

use alchitry_boards::{Board, FpgaFamily};
use alchitry_constraints::{
    ConstraintFile, ConstraintFormat, PinPull, PortDirection, PortPath, PortType, Selector,
    TopPort, TopPorts, check_acf, check_coverage, not_checked_diagnostic,
    unsupported_format_diagnostic,
};
use alchitry_diagnostics::{FileId, Origin, Severity};
use text_size::{TextRange, TextSize};

fn file(text: &str, id: u32) -> ConstraintFile {
    ConstraintFile {
        file: FileId(id),
        path: PathBuf::from(format!("{id}.acf")),
        text: text.to_owned(),
        library: false,
    }
}

fn top_port(name: &str, direction: PortDirection, width: PortType) -> TopPort {
    TopPort {
        name: name.to_owned(),
        direction,
        width,
        sv_shape: None,
        file: FileId(9),
        range: TextRange::new(TextSize::from(0), TextSize::from(10)),
    }
}

fn codes(diagnostics: &[alchitry_diagnostics::Diagnostic]) -> Vec<&'static str> {
    diagnostics
        .iter()
        .map(|diagnostic| diagnostic.code)
        .collect()
}

#[test]
fn board_pin_resolution_and_standard_attributes_produce_a_constraint_model() {
    let source = "pin clk A2 STANDARD(LVCMOS33) FREQUENCY(100MHz) DRIVE(8)\n";
    let top = TopPorts {
        ports: vec![top_port("clk", PortDirection::Input, PortType::Bits(1))],
    };
    let (constraints, diagnostics) = check_acf(&[file(source, 1)], Some(Board::Au), Some(&top));
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(constraints.pins.len(), 1);
    let pin = &constraints.pins[0];
    assert_eq!(pin.pin, "A2");
    assert_eq!(pin.fpga_pin.as_deref(), Some("T8"));
    assert_eq!(pin.bank, Some(14));
    assert_eq!(pin.resolved_port.as_deref(), Some("clk"));
    assert_eq!(
        pin.attributes.frequency_hz.as_ref().unwrap().value,
        100_000_000
    );
    assert_eq!(pin.attributes.drive.as_ref().unwrap().value, 8);
}

#[test]
fn boardless_and_portless_check_populates_constraint_set_without_board_metadata() {
    let source =
        "pin clk A2 STANDARD(LVCMOS33) PULL(UP) SLEW(FAST) DIFF_TERM(FALSE) FREQUENCY(50MHz)\n";
    let (constraints, diagnostics) = check_acf(&[file(source, 1)], None, None);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(constraints.pins.len(), 1);
    let pin = &constraints.pins[0];
    assert_eq!(pin.port.name, "clk");
    assert!(pin.port.selectors.is_empty());
    assert_eq!(pin.resolved_port, None);
    assert_eq!(pin.pin, "A2");
    assert_eq!(pin.fpga_pin, None);
    assert_eq!(pin.bank, None);
    assert_eq!(pin.attributes.standard.as_ref().unwrap().value, "LVCMOS33");
    assert_eq!(pin.attributes.pull.as_ref().unwrap().value, PinPull::Up);
    assert_eq!(pin.attributes.slew.as_ref().unwrap().value, "FAST");
    assert!(!pin.attributes.diff_term.as_ref().unwrap().value);
    assert_eq!(
        pin.attributes.frequency_hz.as_ref().unwrap().value,
        50_000_000
    );
}

#[test]
fn syntax_error_reports_c0001() {
    let (_, diagnostics) = check_acf(&[file("pin clk\n", 1)], Some(Board::Au), None);
    assert!(
        codes(&diagnostics).contains(&"C0001"),
        "expected C0001 in {diagnostics:#?}"
    );
    assert_eq!(diagnostics[0].severity, Severity::Error);
}

#[test]
fn invalid_side_attribute_reports_c0101_without_missing_standard_cascade() {
    let invalid = include_str!("../test_data/err/attributes/invalid_side.acf");
    let (_, diagnostics) = check_acf(&[file(invalid, 1)], Some(Board::Au), None);
    assert_eq!(codes(&diagnostics), vec!["C0101"]);
}

#[test]
fn duplicate_nested_attribute_reports_c0102() {
    let duplicate = include_str!("../test_data/err/attributes/duplicate_nested.acf");
    let (_, diagnostics) = check_acf(&[file(duplicate, 1)], Some(Board::Au), None);
    assert_eq!(codes(&diagnostics), vec!["C0102"]);
}

#[test]
fn duplicate_local_attribute_on_same_pin_reports_c0102() {
    let source = "pin clk A2 STANDARD(LVCMOS33) STANDARD(LVCMOS33)\n";
    let (_, diagnostics) = check_acf(&[file(source, 1)], Some(Board::Au), None);
    assert_eq!(codes(&diagnostics), vec!["C0102"]);
}

#[test]
fn unknown_attribute_reports_c0101() {
    let unknown = include_str!("../test_data/err/attributes/unknown_attribute.acf");
    let (_, diagnostics) = check_acf(&[file(unknown, 1)], None, None);
    assert_eq!(codes(&diagnostics), vec!["C0101"]);
}

#[test]
fn invalid_attribute_values_report_c0101() {
    let cases = [
        ("PINOUT", "pin clk A2 PINOUT(V99) STANDARD(LVCMOS33)\n"),
        ("PULL", "pin clk A2 STANDARD(LVCMOS33) PULL(SIDEWAYS)\n"),
        ("STANDARD", "pin clk A2 STANDARD(NOT_A_STD)\n"),
        ("DRIVE", "pin clk A2 STANDARD(LVCMOS33) DRIVE(high)\n"),
        ("SLEW", "pin clk A2 STANDARD(LVCMOS33) SLEW(MEDIUM)\n"),
        (
            "DIFF_TERM",
            "pin clk A2 STANDARD(LVCMOS33) DIFF_TERM(MAYBE)\n",
        ),
    ];
    for (label, source) in cases {
        let (_, diagnostics) = check_acf(&[file(source, 1)], Some(Board::Au), None);
        assert_eq!(
            codes(&diagnostics),
            vec!["C0101"],
            "case {label} produced {diagnostics:#?}"
        );
    }
}

#[test]
fn frequency_attribute_parses_valid_units_and_rejects_invalid_values() {
    let valid_cases = [
        ("0Hz", 0u64),
        ("50Hz", 50),
        ("100hz", 100),
        ("1kHz", 1_000),
        ("2.5KHz", 2_500),
        ("12.5MHz", 12_500_000),
        ("100 MHz", 100_000_000),
        ("1.25GHz", 1_250_000_000),
    ];
    for (freq, expected_hz) in valid_cases {
        let source = format!("pin clk A2 STANDARD(LVCMOS33) FREQUENCY({freq})\n");
        let (constraints, diagnostics) = check_acf(&[file(&source, 1)], Some(Board::Au), None);
        assert!(
            diagnostics.is_empty(),
            "frequency {freq:?} failed: {diagnostics:#?}"
        );
        assert_eq!(
            constraints.pins[0]
                .attributes
                .frequency_hz
                .as_ref()
                .unwrap()
                .value,
            expected_hz,
            "frequency {freq:?}"
        );
    }

    for invalid in ["100", "abcMHz"] {
        let source = format!("pin clk A2 STANDARD(LVCMOS33) FREQUENCY({invalid})\n");
        let (_, diagnostics) = check_acf(&[file(&source, 1)], Some(Board::Au), None);
        assert_eq!(
            codes(&diagnostics),
            vec!["C0101"],
            "invalid frequency {invalid:?} produced {diagnostics:#?}"
        );
    }
}

#[test]
fn missing_standard_attribute_reports_c0203() {
    let (_, diagnostics) = check_acf(
        &[file(
            include_str!("../test_data/err/pins/missing_standard.acf"),
            1,
        )],
        Some(Board::Au),
        None,
    );
    assert_eq!(codes(&diagnostics), vec!["C0203"]);
}

#[test]
fn unknown_board_pin_reports_c0202() {
    let (_, diagnostics) = check_acf(
        &[file(
            include_str!("../test_data/err/pins/unknown_pin.acf"),
            1,
        )],
        Some(Board::Au),
        None,
    );
    assert_eq!(codes(&diagnostics), vec!["C0202"]);
}

#[test]
fn ice40_rejects_pulldown_with_c0206() {
    let (_, diagnostics) = check_acf(
        &[file("pin clk A2 STANDARD(LVCMOS33) PULL(DOWN)\n", 1)],
        Some(Board::Cu),
        None,
    );
    assert_eq!(codes(&diagnostics), vec!["C0206"]);
}

#[test]
fn ice40_rejects_pull_keep_and_accepts_pull_up() {
    let (_, diagnostics) = check_acf(
        &[file("pin clk A2 STANDARD(LVCMOS33) PULL(KEEP)\n", 1)],
        Some(Board::Cu),
        None,
    );
    assert_eq!(codes(&diagnostics), vec!["C0206"]);

    let (constraints, diagnostics) = check_acf(
        &[file("pin clk A2 STANDARD(LVCMOS33) PULL(UP)\n", 1)],
        Some(Board::Cu),
        None,
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(
        constraints.pins[0].attributes.pull.as_ref().unwrap().value,
        PinPull::Up
    );
}

#[test]
fn unsupported_converter_side_and_pinout_reports_c0201() {
    let (_, diagnostics) = check_acf(
        &[file(
            include_str!("../test_data/err/converters/unsupported_combo.acf"),
            1,
        )],
        Some(Board::PtV2T100),
        None,
    );
    assert_eq!(codes(&diagnostics), vec!["C0201"]);
}

#[test]
fn unsupported_standard_drive_reports_c0207() {
    let top = TopPorts {
        ports: vec![top_port("clk", PortDirection::Input, PortType::Bits(1))],
    };
    let (_, diagnostics) = check_acf(
        &[file(
            include_str!("../test_data/err/standards/unsupported_drive.acf"),
            1,
        )],
        Some(Board::Au),
        Some(&top),
    );
    assert_eq!(codes(&diagnostics), vec!["C0207"]);
}

#[test]
fn drive_value_outside_standard_allowed_set_reports_c0207() {
    let (_, diagnostics) = check_acf(
        &[file("pin clk A2 STANDARD(LVCMOS33) DRIVE(24)\n", 1)],
        Some(Board::Au),
        None,
    );
    assert_eq!(codes(&diagnostics), vec!["C0207"]);
}

#[test]
fn unsupported_standard_slew_reports_c0208() {
    let top = TopPorts {
        ports: vec![top_port("clk", PortDirection::Input, PortType::Bits(1))],
    };
    let (_, diagnostics) = check_acf(
        &[file(
            include_str!("../test_data/err/standards/unsupported_slew.acf"),
            1,
        )],
        Some(Board::Au),
        Some(&top),
    );
    assert_eq!(codes(&diagnostics), vec!["C0208"]);
}

#[test]
fn unsupported_standard_diff_term_reports_c0209() {
    let top = TopPorts {
        ports: vec![top_port("clk", PortDirection::Input, PortType::Bits(1))],
    };
    let (_, diagnostics) = check_acf(
        &[file(
            include_str!("../test_data/err/standards/unsupported_diff_term.acf"),
            1,
        )],
        Some(Board::Au),
        Some(&top),
    );
    assert_eq!(codes(&diagnostics), vec!["C0209"]);
}

#[test]
fn static_bank_vcco_mismatch_reports_c0205() {
    // Bank 14 on Alchitry Au only supports 3.3V, so an HSTL_I_18 output (1.8V) must fail.
    let top = TopPorts {
        ports: vec![top_port("sig", PortDirection::Output, PortType::Bits(1))],
    };
    let (_, diagnostics) = check_acf(
        &[file("pin sig A2 STANDARD(HSTL_I_18)\n", 1)],
        Some(Board::Au),
        Some(&top),
    );
    assert_eq!(codes(&diagnostics), vec!["C0205"]);
}

#[test]
fn input_any_vcco_standard_does_not_conflict_with_bank_or_constrain_later_pins() {
    // A2 and A3 are on bank 14 (3.3V only) on Alchitry Au.
    // HSTL_I_18 has input_any_vcco=true, so an Input on A2 is allowed and does not lock bank 14 to 1.8V.
    let top = TopPorts {
        ports: vec![
            top_port("in_sig", PortDirection::Input, PortType::Bits(1)),
            top_port("out_sig", PortDirection::Output, PortType::Bits(1)),
        ],
    };
    let source = "pin in_sig A2 STANDARD(HSTL_I_18)\npin out_sig A3 STANDARD(LVCMOS33)\n";
    let (constraints, diagnostics) = check_acf(&[file(source, 1)], Some(Board::Au), Some(&top));
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(constraints.pins.len(), 2);
}

#[test]
fn diff_term_true_accepts_compatible_bank_and_rejects_vcco_conflict_with_c0209() {
    // On AuV2T35, B72 and B75 are on bank 34 which supports 3.3V, 2.5V, and 1.8V.
    let top = TopPorts {
        ports: vec![
            top_port("rx_p", PortDirection::Input, PortType::Bits(1)),
            top_port("aux_in", PortDirection::Input, PortType::Bits(1)),
        ],
    };
    let (constraints, diagnostics) = check_acf(
        &[file("pin rx_p B72 STANDARD(LVDS_25) DIFF_TERM(TRUE)\n", 1)],
        Some(Board::AuV2T35),
        Some(&top),
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert!(
        constraints.pins[0]
            .attributes
            .diff_term
            .as_ref()
            .unwrap()
            .value
    );

    // An earlier HSTL_I_18 input on bank 34 (1.8V, input_any_vcco=true) bypasses C0205,
    // while DIFF_TERM(TRUE) on LVDS_25 (2.5V) detects the bank VCCO mismatch and emits C0209.
    let conflict =
        "pin aux_in B75 STANDARD(HSTL_I_18)\npin rx_p B72 STANDARD(LVDS_25) DIFF_TERM(TRUE)\n";
    let (_, diagnostics) = check_acf(&[file(conflict, 1)], Some(Board::AuV2T35), Some(&top));
    assert_eq!(codes(&diagnostics), vec!["C0209"]);
}

#[test]
fn wide_port_selection_reports_c0301() {
    let top = TopPorts {
        ports: vec![top_port(
            "data",
            PortDirection::InOut,
            PortType::Array(4, Box::new(PortType::Bits(8))),
        )],
    };
    let (_, diagnostics) = check_acf(
        &[file(
            include_str!("../test_data/err/ports/wide_array_element.acf"),
            1,
        )],
        Some(Board::Au),
        Some(&top),
    );
    assert_eq!(codes(&diagnostics), vec!["C0301"]);
}

#[test]
fn multidimensional_array_and_struct_port_selection_resolves() {
    let top = TopPorts {
        ports: vec![top_port(
            "data",
            PortDirection::InOut,
            PortType::Array(4, Box::new(PortType::Bits(8))),
        )],
    };
    let (constraints, diagnostics) = check_acf(
        &[file("pin data[2][3] A2 STANDARD(LVCMOS33)\n", 1)],
        Some(Board::Au),
        Some(&top),
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(
        constraints.pins[0].resolved_port.as_deref(),
        Some("data[2][3]")
    );

    let struct_top = TopPorts {
        ports: vec![top_port(
            "bus",
            PortDirection::Input,
            PortType::Struct(vec![(
                "io".to_owned(),
                PortType::Struct(vec![(
                    "switches".to_owned(),
                    PortType::Array(2, Box::new(PortType::Bits(1))),
                )]),
            )]),
        )],
    };
    let (constraints, diagnostics) = check_acf(
        &[file("pin bus.io.switches[1] A2 STANDARD(LVCMOS33)\n", 1)],
        Some(Board::Au),
        Some(&struct_top),
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(
        constraints.pins[0].resolved_port.as_deref(),
        Some("bus.io.switches[1]")
    );
}

#[test]
fn out_of_bounds_array_port_index_reports_c0301() {
    let top = TopPorts {
        ports: vec![top_port(
            "data",
            PortDirection::InOut,
            PortType::Array(4, Box::new(PortType::Bits(8))),
        )],
    };
    let (_, diagnostics) = check_acf(
        &[file("pin data[4][3] A2 STANDARD(LVCMOS33)\n", 1)],
        Some(Board::Au),
        Some(&top),
    );
    assert_eq!(codes(&diagnostics), vec!["C0301"]);
}

#[test]
fn port_selection_covers_all_type_error_and_edge_branches() {
    let top = TopPorts {
        ports: vec![
            top_port("clk", PortDirection::Input, PortType::Bits(1)),
            top_port("bus", PortDirection::Output, PortType::Bits(4)),
            top_port(
                "arr",
                PortDirection::Output,
                PortType::Array(2, Box::new(PortType::Bits(4))),
            ),
            top_port(
                "pkt",
                PortDirection::Output,
                PortType::Struct(vec![("flag".to_owned(), PortType::Bits(1))]),
            ),
            top_port("dyn_port", PortDirection::Input, PortType::Unknown),
        ],
    };

    // Indexing a 1-bit scalar collapses resolved_port to the bare port name.
    let (constraints, diagnostics) = check_acf(
        &[file("pin clk[0] A2 STANDARD(LVCMOS33)\n", 1)],
        Some(Board::Au),
        Some(&top),
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(constraints.pins[0].resolved_port.as_deref(), Some("clk"));

    // PortType::Unknown is accepted without error and yields resolved_port == None.
    let (constraints, diagnostics) = check_acf(
        &[file("pin dyn_port[3] A2 STANDARD(LVCMOS33)\n", 1)],
        Some(Board::Au),
        Some(&top),
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(constraints.pins[0].resolved_port, None);

    // Every invalid selector branch reports C0301.
    let invalid_cases = [
        ("bits out of bounds", "pin bus[4] A2 STANDARD(LVCMOS33)\n"),
        (
            "extra selector after bits",
            "pin bus[0][0] A2 STANDARD(LVCMOS33)\n",
        ),
        (
            "unknown struct member",
            "pin pkt.missing A2 STANDARD(LVCMOS33)\n",
        ),
        ("member on bits", "pin bus.x A2 STANDARD(LVCMOS33)\n"),
        ("member on array", "pin arr.x A2 STANDARD(LVCMOS33)\n"),
        ("index on struct", "pin pkt[0] A2 STANDARD(LVCMOS33)\n"),
    ];
    for (label, source) in invalid_cases {
        let (_, diagnostics) = check_acf(&[file(source, 1)], Some(Board::Au), Some(&top));
        assert_eq!(
            codes(&diagnostics),
            vec!["C0301"],
            "case {label} produced {diagnostics:#?}"
        );
    }
}

#[test]
fn unknown_port_emits_warning_c0304() {
    let unknown_top = TopPorts {
        ports: vec![top_port("flag", PortDirection::Input, PortType::Bits(1))],
    };
    let (_, diagnostics) = check_acf(
        &[file(
            include_str!("../test_data/err/ports/unknown_port.acf"),
            1,
        )],
        Some(Board::Au),
        Some(&unknown_top),
    );
    assert_eq!(codes(&diagnostics), vec!["C0304"]);
    assert_eq!(diagnostics[0].severity, Severity::Warning);
}

#[test]
fn unsupported_standard_direction_reports_c0204() {
    let (_, diagnostics) = check_acf(
        &[file("pin flag A2 STANDARD(HSTL_I)\n", 1)],
        Some(Board::Au),
        Some(&TopPorts {
            ports: vec![top_port("flag", PortDirection::InOut, PortType::Bits(1))],
        }),
    );
    assert_eq!(codes(&diagnostics), vec!["C0204"]);
}

#[test]
fn duplicate_physical_pin_reports_c0302() {
    let top = TopPorts {
        ports: vec![
            top_port("clk", PortDirection::Output, PortType::Bits(1)),
            top_port("reset", PortDirection::Output, PortType::Bits(1)),
        ],
    };
    let (_, diagnostics) = check_acf(
        &[file(
            "pin clk A2 STANDARD(LVCMOS33)\npin reset A2 STANDARD(LVCMOS33)\n",
            1,
        )],
        Some(Board::Au),
        Some(&top),
    );
    assert_eq!(codes(&diagnostics), vec!["C0302"]);

    // Duplicate pin detection also applies when board == None (by pin name).
    let (_, diagnostics) = check_acf(
        &[file(
            "pin clk A2 STANDARD(LVCMOS33)\npin reset A2 STANDARD(LVCMOS33)\n",
            1,
        )],
        None,
        None,
    );
    assert_eq!(codes(&diagnostics), vec!["C0302"]);
}

#[test]
fn duplicate_port_assignment_reports_c0303() {
    let top = TopPorts {
        ports: vec![top_port("clk", PortDirection::Output, PortType::Bits(1))],
    };
    let (_, diagnostics) = check_acf(
        &[file(
            "pin clk A2 STANDARD(LVCMOS33)\npin clk A3 STANDARD(LVCMOS33)\n",
            1,
        )],
        Some(Board::Au),
        Some(&top),
    );
    assert_eq!(codes(&diagnostics), vec!["C0303"]);
}

#[test]
fn cross_file_bank_vcco_conflict_checks_library_files_first_and_reports_c0205() {
    let mut library = file("pin clk C11 STANDARD(LVCMOS33)\n", 1);
    library.library = true;
    let application = file("pin reset C12 STANDARD(HSTL_I_18)\n", 2);
    let top = TopPorts {
        ports: vec![
            top_port("clk", PortDirection::Output, PortType::Bits(1)),
            top_port("reset", PortDirection::Output, PortType::Bits(1)),
        ],
    };
    let (_, diagnostics) = check_acf(&[application, library], Some(Board::Au), Some(&top));
    assert_eq!(codes(&diagnostics), vec!["C0205"]);
    assert_eq!(diagnostics[0].file, FileId(2));
}

#[test]
fn native_block_substitutes_scalar_acf_pin_and_acf_port() {
    let source = include_str!("../test_data/ok/native_substitutions.acf");
    let top = TopPorts {
        ports: vec![top_port("clk", PortDirection::Input, PortType::Bits(1))],
    };
    let (constraints, diagnostics) = check_acf(&[file(source, 1)], Some(Board::Au), Some(&top));
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(constraints.native.len(), 1);
    assert!(constraints.native[0].text.contains("[T8]"));
    assert!(constraints.native[0].text.contains("[clk]"));
}

#[test]
fn native_block_flattens_multidimensional_acf_port() {
    let multi_top = TopPorts {
        ports: vec![top_port(
            "io_led",
            PortDirection::Output,
            PortType::Array(3, Box::new(PortType::Bits(8))),
        )],
    };
    let (constraints, diagnostics) = check_acf(
        &[file(
            "native { set_property PACKAGE_PIN acf_pin(A2) [get_ports {acf_port(io_led[2][7])}] }\n",
            1,
        )],
        Some(Board::Au),
        Some(&multi_top),
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert!(
        constraints.native[0]
            .text
            .contains("PACKAGE_PIN T8 [get_ports {io_led[23]}]"),
        "{}",
        constraints.native[0].text
    );
}

#[test]
fn native_block_unknown_acf_pin_reports_c0401() {
    let source = include_str!("../test_data/err/native/unknown_pin.acf");
    let (_, diagnostics) = check_acf(&[file(source, 1)], Some(Board::Au), None);
    assert_eq!(codes(&diagnostics), vec!["C0401"]);
}

#[test]
fn native_substitution_handles_word_boundaries_malformed_calls_and_inherited_attributes() {
    // Word boundaries and malformed calls must be left verbatim without diagnostics.
    let verbatim = "native { my_acf_pin(A2) acf_pin2(A2) acf_pin acf_pin() acf_pin(A2 }\n";
    let (constraints, diagnostics) = check_acf(&[file(verbatim, 1)], Some(Board::Au), None);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert!(constraints.native[0].text.contains("my_acf_pin(A2)"));
    assert!(constraints.native[0].text.contains("acf_pin2(A2)"));
    assert!(
        constraints.native[0]
            .text
            .contains("acf_pin acf_pin() acf_pin(A2")
    );

    // Inherited PINOUT(V1) on AuV2T35 maps A2 -> N6 instead of failing.
    let inherited = "PINOUT(V1) { native { set_property PACKAGE_PIN acf_pin(A2) } }\n";
    let (constraints, diagnostics) = check_acf(&[file(inherited, 1)], Some(Board::AuV2T35), None);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert!(
        constraints.native[0].text.contains("PACKAGE_PIN N6"),
        "{}",
        constraints.native[0].text
    );

    // board == None -> C0401
    let (_, diagnostics) = check_acf(&[file("native { acf_pin(A2) }\n", 1)], None, None);
    assert_eq!(codes(&diagnostics), vec!["C0401"]);

    // Invalid PINOUT + SIDE converter combo inside native -> C0401
    let bad_combo = "PINOUT(PT_ALPHA), SIDE(BOTTOM) { native { acf_pin(A3) } }\n";
    let (_, diagnostics) = check_acf(&[file(bad_combo, 1)], Some(Board::PtV2T100), None);
    assert_eq!(codes(&diagnostics), vec!["C0401"]);
}

#[test]
fn native_acf_port_reports_errors_and_flattens_structs() {
    // top == None -> C0401
    let (_, diagnostics) = check_acf(
        &[file("native { acf_port(clk) }\n", 1)],
        Some(Board::Au),
        None,
    );
    assert_eq!(codes(&diagnostics), vec!["C0401"]);

    let top = TopPorts {
        ports: vec![
            top_port("wide", PortDirection::Output, PortType::Bits(4)),
            top_port(
                "pkt",
                PortDirection::Output,
                PortType::Struct(vec![
                    ("hi".to_owned(), PortType::Bits(2)),
                    ("lo".to_owned(), PortType::Bits(3)),
                ]),
            ),
        ],
    };

    for (label, src) in [
        ("unknown port", "native { acf_port(nope) }\n"),
        ("wide port", "native { acf_port(wide) }\n"),
        ("out of bounds", "native { acf_port(wide[4]) }\n"),
    ] {
        let (_, diagnostics) = check_acf(&[file(src, 1)], Some(Board::Au), Some(&top));
        assert_eq!(
            codes(&diagnostics),
            vec!["C0401"],
            "case {label} produced {diagnostics:#?}"
        );
    }

    // Struct member bit flattening: `hi` sits above 3-bit `lo`, so `pkt.hi[1]` is bit 4.
    let (constraints, diagnostics) = check_acf(
        &[file("native { [get_ports {acf_port(pkt.hi[1])}] }\n", 1)],
        Some(Board::Au),
        Some(&top),
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert!(
        constraints.native[0].text.contains("[get_ports {pkt[4]}]"),
        "{}",
        constraints.native[0].text
    );
}

#[test]
fn coverage_reports_missing_partial_and_mig_exempt_ports() {
    let top = TopPorts {
        ports: vec![
            top_port("data", PortDirection::Input, PortType::Bits(2)),
            top_port("reset", PortDirection::Input, PortType::Bits(1)),
            top_port("ddr3_dq", PortDirection::InOut, PortType::Bits(4)),
        ],
    };
    let (constraints, diagnostics) = check_acf(
        &[file(
            include_str!("../test_data/err/ports/partial_coverage.acf"),
            1,
        )],
        Some(Board::Au),
        Some(&top),
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    let diagnostics = check_coverage(&constraints, &top, true);
    assert_eq!(codes(&diagnostics), vec!["C0502", "C0501"]);
    assert!(diagnostics[0].message.contains("data[1]"));
    assert_eq!(diagnostics[0].severity, Severity::Warning);
    assert_eq!(diagnostics[1].file, FileId(9));

    let diagnostics = check_coverage(&constraints, &top, false);
    assert_eq!(codes(&diagnostics), vec!["C0502", "C0501", "C0501"]);
}

#[test]
fn coverage_accepts_fully_constrained_ports_truncates_large_missing_lists_and_skips_huge_or_unknown()
 {
    let top = TopPorts {
        ports: vec![
            top_port("clk", PortDirection::Input, PortType::Bits(1)),
            top_port(
                "arr",
                PortDirection::Output,
                PortType::Array(2, Box::new(PortType::Bits(1))),
            ),
            top_port(
                "pkt",
                PortDirection::Output,
                PortType::Struct(vec![
                    ("a".to_owned(), PortType::Bits(1)),
                    ("b".to_owned(), PortType::Bits(1)),
                ]),
            ),
            top_port("huge", PortDirection::Output, PortType::Bits(4097)),
            top_port("unknown", PortDirection::Input, PortType::Unknown),
        ],
    };
    let acf = "\
pin clk A2 STANDARD(LVCMOS33)
pin arr[0] A3 STANDARD(LVCMOS33)
pin arr[1] A5 STANDARD(LVCMOS33)
pin pkt.a A6 STANDARD(LVCMOS33)
pin pkt.b A8 STANDARD(LVCMOS33)
";
    let (constraints, diagnostics) = check_acf(&[file(acf, 1)], Some(Board::Au), Some(&top));
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert!(check_coverage(&constraints, &top, false).is_empty());

    // Partial struct coverage warns about missing member.
    let partial_acf = "pin pkt.a A6 STANDARD(LVCMOS33)\n";
    let pkt_only = TopPorts {
        ports: vec![top.ports[2].clone()],
    };
    let (constraints, diagnostics) =
        check_acf(&[file(partial_acf, 1)], Some(Board::Au), Some(&pkt_only));
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    let cov = check_coverage(&constraints, &pkt_only, false);
    assert_eq!(codes(&cov), vec!["C0502"]);
    assert!(cov[0].message.contains("pkt.b"));

    // > 32 missing leaf bits truncates with " (and N more)".
    let wide_top = TopPorts {
        ports: vec![top_port("wide", PortDirection::Output, PortType::Bits(40))],
    };
    let (constraints, diagnostics) = check_acf(
        &[file("pin wide[0] A2 STANDARD(LVCMOS33)\n", 1)],
        Some(Board::Au),
        Some(&wide_top),
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    let cov = check_coverage(&constraints, &wide_top, false);
    assert_eq!(codes(&cov), vec!["C0502"]);
    assert!(
        cov[0].message.contains(" (and 7 more)"),
        "unexpected message: {}",
        cov[0].message
    );
}

#[test]
fn native_format_extension_point_emits_an_info_diagnostic() {
    let diagnostic = not_checked_diagnostic(
        FileId(1),
        TextRange::new(TextSize::from(1), TextSize::from(2)),
        ConstraintFormat::Xdc,
    );
    assert_eq!(diagnostic.origin, Origin::Constraint);
    assert_eq!(diagnostic.severity, Severity::Info);
    assert_eq!(
        diagnostic.message,
        "XDC constraints are not validated in the editor; they will be checked during synthesis and place-and-route."
    );
}

#[test]
fn constraint_format_reports_family_and_pin_constraint_support() {
    assert!(ConstraintFormat::Acf.supports_family(FpgaFamily::Artix7));
    assert!(ConstraintFormat::Acf.supports_family(FpgaFamily::Ice40));
    assert!(ConstraintFormat::Xdc.supports_family(FpgaFamily::Artix7));
    assert!(!ConstraintFormat::Xdc.supports_family(FpgaFamily::Ice40));
    assert!(!ConstraintFormat::Pcf.supports_family(FpgaFamily::Artix7));
    assert!(ConstraintFormat::Pcf.supports_family(FpgaFamily::Ice40));
    assert!(!ConstraintFormat::Sdc.supports_family(FpgaFamily::Artix7));
    assert!(ConstraintFormat::Sdc.supports_family(FpgaFamily::Ice40));

    assert!(ConstraintFormat::Acf.supports_pin_constraints());
    assert!(ConstraintFormat::Xdc.supports_pin_constraints());
    assert!(ConstraintFormat::Pcf.supports_pin_constraints());
    assert!(!ConstraintFormat::Sdc.supports_pin_constraints());
}

#[test]
fn unsupported_format_diagnostic_identifies_vendor_and_board() {
    let xdc_on_cu = unsupported_format_diagnostic(
        FileId(1),
        TextRange::empty(TextSize::from(0)),
        ConstraintFormat::Xdc,
        Board::Cu,
    );
    assert_eq!(xdc_on_cu.severity, Severity::Error);
    assert_eq!(xdc_on_cu.code, "C0998");
    assert!(xdc_on_cu.message.contains("Xilinx"));
    assert!(xdc_on_cu.message.contains("Alchitry Cu"));

    let pcf_on_au = unsupported_format_diagnostic(
        FileId(2),
        TextRange::empty(TextSize::from(0)),
        ConstraintFormat::Pcf,
        Board::Au,
    );
    assert_eq!(pcf_on_au.severity, Severity::Error);
    assert!(pcf_on_au.message.contains("Lattice"));
    assert!(pcf_on_au.message.contains("Alchitry Au"));
}

#[test]
fn model_helpers_expose_extensions_vendors_display_and_overflow_safe_bit_counts() {
    assert_eq!(ConstraintFormat::Acf.extension(), "acf");
    assert_eq!(ConstraintFormat::Xdc.extension(), "xdc");
    assert_eq!(ConstraintFormat::Pcf.extension(), "pcf");
    assert_eq!(ConstraintFormat::Sdc.extension(), "sdc");

    assert_eq!(ConstraintFormat::Acf.supported_vendor(), None);
    assert_eq!(ConstraintFormat::Xdc.supported_vendor(), Some("Xilinx"));
    assert_eq!(ConstraintFormat::Pcf.supported_vendor(), Some("Lattice"));
    assert_eq!(ConstraintFormat::Sdc.supported_vendor(), Some("Lattice"));

    let path = PortPath {
        name: "bus".to_owned(),
        selectors: vec![
            Selector::Index(1),
            Selector::Member("data".to_owned()),
            Selector::Index(3),
        ],
    };
    assert_eq!(path.to_string(), "bus[1].data[3]");

    // Array multiplication overflow returns None.
    let huge_array = PortType::Array(
        u32::MAX,
        Box::new(PortType::Array(
            u32::MAX,
            Box::new(PortType::Bits(u32::MAX)),
        )),
    );
    assert_eq!(huge_array.bit_count(), None);
    assert_eq!(PortType::Unknown.bit_count(), None);
}

#[test]
fn bank_vcco_input_any_vcco_is_order_independent_and_checks_inout_and_diff_term() {
    // Reversed order: LVCMOS33 output first, then HSTL_I_18 input (input_any_vcco=true) on 3.3V bank 14.
    let top = TopPorts {
        ports: vec![
            top_port("out_sig", PortDirection::Output, PortType::Bits(1)),
            top_port("in_sig", PortDirection::Input, PortType::Bits(1)),
        ],
    };
    let source = "pin out_sig A3 STANDARD(LVCMOS33)\npin in_sig A2 STANDARD(HSTL_I_18)\n";
    let (_, diagnostics) = check_acf(&[file(source, 1)], Some(Board::Au), Some(&top));
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");

    // DIFF_TERM(TRUE) on LVDS_25 (2.5V) must fail on fixed-3.3V bank 14 even as the first pin.
    let top_in = TopPorts {
        ports: vec![top_port("rx", PortDirection::Input, PortType::Bits(1))],
    };
    let (_, diagnostics) = check_acf(
        &[file("pin rx A2 STANDARD(LVDS_25) DIFF_TERM(TRUE)\n", 1)],
        Some(Board::Au),
        Some(&top_in),
    );
    assert_eq!(codes(&diagnostics), vec!["C0205"]);

    // InOut port does not ignore VCCO.
    let top_inout = TopPorts {
        ports: vec![
            top_port("io", PortDirection::InOut, PortType::Bits(1)),
            top_port("out_sig", PortDirection::Output, PortType::Bits(1)),
        ],
    };
    let (_, diagnostics) = check_acf(
        &[file(
            "pin io B75 STANDARD(LVDS_25)\npin out_sig B72 STANDARD(LVCMOS33)\n",
            1,
        )],
        Some(Board::AuV2T35),
        Some(&top_inout),
    );
    assert_eq!(codes(&diagnostics), vec!["C0205"]);
}

#[test]
fn duplicate_scalar_port_with_index_zero_is_detected_and_single_bit_struct_is_covered() {
    let top = TopPorts {
        ports: vec![top_port("clk", PortDirection::Input, PortType::Bits(1))],
    };
    let (_, diagnostics) = check_acf(
        &[file(
            "pin clk A2 STANDARD(LVCMOS33)\npin clk[0] A3 STANDARD(LVCMOS33)\n",
            1,
        )],
        Some(Board::Au),
        Some(&top),
    );
    assert_eq!(codes(&diagnostics), vec!["C0303"]);

    let struct_top = TopPorts {
        ports: vec![top_port(
            "flag",
            PortDirection::Output,
            PortType::Struct(vec![("bit".to_owned(), PortType::Bits(1))]),
        )],
    };
    let (_, diagnostics) = check_acf(
        &[file("pin flag.bit A2 STANDARD(LVCMOS33)\n", 1)],
        Some(Board::Au),
        Some(&struct_top),
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");

    // LVCMOS18 is supported on Bank 34 (1.8V) on Au V2.
    let (_, diagnostics) = check_acf(
        &[file("pin clk B72 STANDARD(LVCMOS18)\n", 1)],
        Some(Board::AuV2T35),
        Some(&top),
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
}

#[test]
fn timing_attributes_validate_delays_directions_untimed_conflicts_and_clock_groups() {
    let top = TopPorts {
        ports: vec![
            top_port("clk", PortDirection::Input, PortType::Bits(1)),
            top_port("ft_clk", PortDirection::Input, PortType::Bits(1)),
            top_port("ft_rxf", PortDirection::Input, PortType::Bits(1)),
            top_port("ft_oe", PortDirection::Output, PortType::Bits(1)),
            top_port("ft_data", PortDirection::InOut, PortType::Bits(1)),
            top_port("rst_n", PortDirection::Input, PortType::Bits(1)),
        ],
    };
    let valid = "\
pin clk CLOCK STANDARD(LVCMOS33) FREQUENCY(100MHz)
pin ft_clk A2 STANDARD(LVCMOS33) FREQUENCY(100MHz)
pin ft_rxf A3 STANDARD(LVCMOS33) INPUT_DELAY(ft_clk, min=3.3ns, max=7.2ns)
pin ft_oe A5 STANDARD(LVCMOS33) OUTPUT_DELAY(ft_clk, min=-4.5ns, max=1.5ns)
pin ft_data A6 STANDARD(LVCMOS33) INPUT_DELAY(ft_clk, min=3.3ns, max=7.2ns) OUTPUT_DELAY(ft_clk, min=-4.5ns, max=1.5ns)
pin rst_n RESET STANDARD(LVCMOS33) UNTIMED
clock_group async { clk, ft_clk }
";
    let (constraints, diagnostics) = check_acf(&[file(valid, 1)], Some(Board::Au), Some(&top));
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(constraints.clock_groups.len(), 1);
    assert_eq!(
        constraints.clock_groups[0].kind,
        alchitry_constraints::ClockGroupKind::Asynchronous
    );
    let data_pin = constraints
        .pins
        .iter()
        .find(|p| p.port.to_string() == "ft_data")
        .unwrap();
    assert_eq!(
        data_pin
            .attributes
            .input_delay
            .as_ref()
            .unwrap()
            .value
            .min_ps,
        Some(3300)
    );
    assert_eq!(
        data_pin
            .attributes
            .input_delay
            .as_ref()
            .unwrap()
            .value
            .max_ps,
        Some(7200)
    );
    assert_eq!(
        data_pin
            .attributes
            .output_delay
            .as_ref()
            .unwrap()
            .value
            .min_ps,
        Some(-4500)
    );
    assert_eq!(
        data_pin
            .attributes
            .output_delay
            .as_ref()
            .unwrap()
            .value
            .max_ps,
        Some(1500)
    );
    assert!(
        constraints
            .pins
            .iter()
            .find(|p| p.port.to_string() == "rst_n")
            .unwrap()
            .attributes
            .untimed
            .as_ref()
            .is_some_and(|u| u.value)
    );

    // Direction mismatch: INPUT_DELAY on output and OUTPUT_DELAY on input -> C0210.
    let (_, diagnostics) = check_acf(
        &[file(
            "pin ft_oe A5 STANDARD(LVCMOS33) INPUT_DELAY(ft_clk, 2ns)\n\
             pin ft_rxf A3 STANDARD(LVCMOS33) OUTPUT_DELAY(ft_clk, 2ns)\n",
            1,
        )],
        Some(Board::Au),
        Some(&top),
    );
    assert_eq!(codes(&diagnostics), vec!["C0210", "C0210"]);

    // UNTIMED combined with INPUT_DELAY -> C0101.
    let (_, diagnostics) = check_acf(
        &[file(
            "pin ft_rxf A3 STANDARD(LVCMOS33) UNTIMED INPUT_DELAY(ft_clk, 2ns)\n",
            1,
        )],
        Some(Board::Au),
        Some(&top),
    );
    assert_eq!(codes(&diagnostics), vec!["C0101"]);

    // min > max -> C0101.
    let (_, diagnostics) = check_acf(
        &[file(
            "pin ft_rxf A3 STANDARD(LVCMOS33) INPUT_DELAY(ft_clk, min=5ns, max=2ns)\n",
            1,
        )],
        Some(Board::Au),
        Some(&top),
    );
    assert_eq!(codes(&diagnostics), vec!["C0101"]);

    // clock_group with invalid kind or < 2 entries -> C0101.
    let (_, diagnostics) = check_acf(
        &[file(
            "clock_group bogus { clk, ft_clk }\nclock_group async { clk }\n",
            1,
        )],
        Some(Board::Au),
        Some(&top),
    );
    assert_eq!(codes(&diagnostics), vec!["C0101", "C0101"]);
}

#[test]
fn native_sv_bounds_coverage_and_packed_struct_checking() {
    use alchitry_constraints::NativePortType;

    let sv_port = |name: &str, dir: PortDirection, shape: NativePortType| TopPort {
        name: name.to_owned(),
        direction: dir,
        width: shape.to_port_type(),
        sv_shape: Some(shape),
        file: FileId(9),
        range: TextRange::new(TextSize::from(0), TextSize::from(10)),
    };

    let top = TopPorts {
        ports: vec![
            sv_port(
                "bus",
                PortDirection::Output,
                NativePortType::Bits {
                    width: 4,
                    range: Some((7, 4)),
                },
            ),
            sv_port(
                "asc",
                PortDirection::Input,
                NativePortType::Bits {
                    width: 2,
                    range: Some((0, 1)),
                },
            ),
            sv_port(
                "pkt",
                PortDirection::Output,
                NativePortType::Struct(vec![
                    (
                        "en".to_owned(),
                        NativePortType::Bits {
                            width: 1,
                            range: Some((0, 0)),
                        },
                    ),
                    (
                        "data".to_owned(),
                        NativePortType::Bits {
                            width: 2,
                            range: Some((1, 0)),
                        },
                    ),
                ]),
            ),
        ],
    };

    // Valid indices within [7:4], [0:1], and struct members; omit bus[6] to verify coverage.
    let acf = "\
        STANDARD(LVCMOS33) {\n\
            pin bus[4] A2\n\
            pin bus[5] A3\n\
            pin bus[7] A12\n\
            pin asc[0] A5\n\
            pin asc[1] A6\n\
            pin pkt.en A8\n\
            pin pkt.data[0] A9\n\
            pin pkt.data[1] A11\n\
        }\n";
    let (constraints, diagnostics) = check_acf(&[file(acf, 1)], Some(Board::Au), Some(&top));
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    let coverage = check_coverage(&constraints, &top, false);
    assert_eq!(codes(&coverage), vec!["C0502"]);
    assert!(
        coverage[0].message.contains("bus[6]"),
        "expected missing native index bus[6], got: {}",
        coverage[0].message
    );

    // Out-of-bounds below lower bound (bus[0]) and above upper bound (bus[8], asc[2]).
    let bad_acf = "\
        STANDARD(LVCMOS33) {\n\
            pin bus[0] A2\n\
            pin bus[8] A3\n\
            pin asc[2] A5\n\
        }\n";
    let (_, bad_diags) = check_acf(&[file(bad_acf, 1)], Some(Board::Au), Some(&top));
    assert_eq!(codes(&bad_diags), vec!["C0301", "C0301", "C0301"]);
    assert!(bad_diags[0].message.contains("4..=7"), "{bad_diags:#?}");

    // Constraining both pkt.en and pkt.en[0] must be detected as a duplicate port (C0303).
    let dup_acf = "\
        STANDARD(LVCMOS33) {\n\
            pin pkt.en A2\n\
            pin pkt.en[0] A3\n\
        }\n";
    let (_, dup_diags) = check_acf(&[file(dup_acf, 1)], Some(Board::Au), Some(&top));
    assert_eq!(codes(&dup_diags), vec!["C0303"]);

    // Extra trailing index after 1-bit scalar/vector field must fail selection (C0301).
    let extra_idx_acf = "STANDARD(LVCMOS33) {\n    pin pkt.en[0][0] A2\n}\n";
    let (_, extra_diags) = check_acf(&[file(extra_idx_acf, 1)], Some(Board::Au), Some(&top));
    assert_eq!(codes(&extra_diags), vec!["C0301"]);
}

#[test]
fn native_sv_single_element_arrays_and_struct_arrays_check_cover_and_export() {
    use alchitry_constraints::{NativePortType, to_xdc};

    let sv_port = |name: &str, dir: PortDirection, shape: NativePortType| TopPort {
        name: name.to_owned(),
        direction: dir,
        width: shape.to_port_type(),
        sv_shape: Some(shape),
        file: FileId(9),
        range: TextRange::new(TextSize::from(0), TextSize::from(10)),
    };
    let pair_struct = NativePortType::Struct(vec![
        (
            "a".to_owned(),
            NativePortType::Bits {
                width: 2,
                range: Some((1, 0)),
            },
        ),
        (
            "b".to_owned(),
            NativePortType::Bits {
                width: 1,
                range: None,
            },
        ),
    ]);

    let top = TopPorts {
        ports: vec![
            sv_port(
                "led",
                PortDirection::Output,
                NativePortType::Array {
                    left: 2,
                    right: 2,
                    packed: false,
                    element: Box::new(NativePortType::Bits {
                        width: 1,
                        range: None,
                    }),
                },
            ),
            sv_port(
                "zero_arr",
                PortDirection::Output,
                NativePortType::Array {
                    left: 0,
                    right: 0,
                    packed: false,
                    element: Box::new(NativePortType::Bits {
                        width: 1,
                        range: None,
                    }),
                },
            ),
            sv_port(
                "pkts",
                PortDirection::Output,
                NativePortType::Array {
                    left: 1,
                    right: 0,
                    packed: true,
                    element: Box::new(pair_struct.clone()),
                },
            ),
            sv_port(
                "upkts",
                PortDirection::Output,
                NativePortType::Array {
                    left: 1,
                    right: 0,
                    packed: false,
                    element: Box::new(pair_struct),
                },
            ),
        ],
    };

    assert_eq!(top.ports[0].leaf_paths(64), Some(vec!["led[2]".to_owned()]));
    assert_eq!(
        top.ports[1].leaf_paths(64),
        Some(vec!["zero_arr[0]".to_owned()])
    );

    // Unindexed single-element SV arrays must be rejected with C0301.
    let unindexed = "STANDARD(LVCMOS33) {\n    pin led A2\n    pin zero_arr A3\n}\n";
    let (_, unindexed_diags) = check_acf(&[file(unindexed, 1)], Some(Board::Au), Some(&top));
    assert_eq!(codes(&unindexed_diags), vec!["C0301", "C0301"]);

    // Properly indexed single-element arrays + packed & unpacked arrays of structs export cleanly.
    let valid = "\
        STANDARD(LVCMOS33) {\n\
            pin led[2] A2\n\
            pin zero_arr[0] A3\n\
            pin pkts[1].a[1] A5\n\
            pin pkts[1].a[0] A6\n\
            pin pkts[1].b A8\n\
            pin pkts[0].a[1] A9\n\
            pin pkts[0].a[0] A11\n\
            pin pkts[0].b A12\n\
            pin upkts[1].a[1] A14\n\
            pin upkts[1].a[0] A15\n\
            pin upkts[1].b A17\n\
            pin upkts[0].a[1] A18\n\
            pin upkts[0].a[0] A20\n\
            pin upkts[0].b A21\n\
        }\n";
    let (constraints, diagnostics) = check_acf(&[file(valid, 1)], Some(Board::Au), Some(&top));
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(constraints.pins[0].resolved_port.as_deref(), Some("led[2]"));
    assert_eq!(
        constraints.pins[1].resolved_port.as_deref(),
        Some("zero_arr[0]")
    );
    let coverage = check_coverage(&constraints, &top, false);
    assert!(coverage.is_empty(), "{coverage:#?}");

    let xdc = to_xdc(&constraints, &top, Board::Au.spi_bus_width());
    assert!(xdc.contains("[get_ports {led[2]}]"), "{xdc}");
    assert!(xdc.contains("[get_ports {zero_arr[0]}]"), "{xdc}");
    // Packed array of packed structs flattens to 1D bit offsets [5:0].
    assert!(xdc.contains("[get_ports {pkts[5]}]"), "{xdc}");
    assert!(xdc.contains("[get_ports {pkts[0]}]"), "{xdc}");
    // Unpacked array of packed structs keeps its unpacked index and flattens the element struct.
    assert!(xdc.contains("[get_ports {upkts[1][2]}]"), "{xdc}");
    assert!(xdc.contains("[get_ports {upkts[0][0]}]"), "{xdc}");
}
