use std::path::PathBuf;

use alchitry_boards::{Board, FpgaFamily};
use alchitry_constraints::{
    ConstraintFile, ConstraintFormat, PinConstraint, PortDirection, PortType, TopPort, TopPorts,
    check_acf, check_coverage, not_checked_diagnostic, unsupported_format_diagnostic,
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
fn invalid_and_duplicate_attributes_are_reported_without_missing_standard_cascades() {
    let invalid = include_str!("../test_data/err/attributes/invalid_side.acf");
    let (_, diagnostics) = check_acf(&[file(invalid, 1)], Some(Board::Au), None);
    assert_eq!(codes(&diagnostics), vec!["C0101"]);

    let duplicate = include_str!("../test_data/err/attributes/duplicate_nested.acf");
    let (_, diagnostics) = check_acf(&[file(duplicate, 1)], Some(Board::Au), None);
    assert_eq!(codes(&diagnostics), vec!["C0102"]);

    let unknown = include_str!("../test_data/err/attributes/unknown_attribute.acf");
    let (_, diagnostics) = check_acf(&[file(unknown, 1)], None, None);
    assert_eq!(codes(&diagnostics), vec!["C0101"]);
}

#[test]
fn missing_standard_pin_and_ice40_pull_rules_are_checked() {
    let (_, diagnostics) = check_acf(
        &[file(
            include_str!("../test_data/err/pins/missing_standard.acf"),
            1,
        )],
        Some(Board::Au),
        None,
    );
    assert_eq!(codes(&diagnostics), vec!["C0203"]);

    let (_, diagnostics) = check_acf(
        &[file(
            include_str!("../test_data/err/pins/unknown_pin.acf"),
            1,
        )],
        Some(Board::Au),
        None,
    );
    assert_eq!(codes(&diagnostics), vec!["C0202"]);

    let (_, diagnostics) = check_acf(
        &[file("pin clk A2 STANDARD(LVCMOS33) PULL(DOWN)\n", 1)],
        Some(Board::Cu),
        None,
    );
    assert_eq!(codes(&diagnostics), vec!["C0206"]);
}

#[test]
fn converter_combinations_and_io_standard_capabilities_are_validated() {
    let (_, diagnostics) = check_acf(
        &[file(
            include_str!("../test_data/err/converters/unsupported_combo.acf"),
            1,
        )],
        Some(Board::PtV2T100),
        None,
    );
    assert_eq!(codes(&diagnostics), vec!["C0201"]);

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

    let (_, diagnostics) = check_acf(
        &[file(
            include_str!("../test_data/err/standards/unsupported_slew.acf"),
            1,
        )],
        Some(Board::Au),
        Some(&top),
    );
    assert_eq!(codes(&diagnostics), vec!["C0208"]);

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
fn port_selection_width_bounds_unknown_and_standard_direction_are_checked() {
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

    let (_, diagnostics) = check_acf(
        &[file("pin data[4][3] A2 STANDARD(LVCMOS33)\n", 1)],
        Some(Board::Au),
        Some(&top),
    );
    assert_eq!(codes(&diagnostics), vec!["C0301"]);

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
    assert_eq!(diagnostics[0].code, "C0304");
    assert_eq!(diagnostics[0].severity, Severity::Warning);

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
fn duplicate_pin_and_port_and_cross_file_vcco_conflicts_are_found() {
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
fn native_substitutions_resolve_board_pins_and_top_ports() {
    let source = include_str!("../test_data/ok/native_substitutions.acf");
    let top = TopPorts {
        ports: vec![top_port("clk", PortDirection::Input, PortType::Bits(1))],
    };
    let (constraints, diagnostics) = check_acf(&[file(source, 1)], Some(Board::Au), Some(&top));
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    assert_eq!(constraints.native.len(), 1);
    assert!(constraints.native[0].text.contains("[T8]"));
    assert!(constraints.native[0].text.contains("[clk]"));

    let source = include_str!("../test_data/err/native/unknown_pin.acf");
    let (_, diagnostics) = check_acf(&[file(source, 1)], Some(Board::Au), None);
    assert_eq!(codes(&diagnostics), vec!["C0401"]);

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
fn native_format_extension_point_emits_an_info_diagnostic() {
    let diagnostic = not_checked_diagnostic(
        FileId(1),
        TextRange::new(TextSize::from(1), TextSize::from(2)),
        ConstraintFormat::Xdc,
    );
    assert_eq!(diagnostic.origin, Origin::Constraint);
    assert_eq!(diagnostic.severity, Severity::Info);
    assert_eq!(diagnostic.message, "XDC constraints are not checked yet.");
}

#[test]
fn constraint_formats_report_board_family_compatibility_and_errors() {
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
fn constraint_set_type_remains_public_and_format_neutral() {
    let (_constraints, diagnostics) =
        check_acf(&[file("pin clk A2 STANDARD(LVCMOS33)\n", 1)], None, None);
    assert!(diagnostics.is_empty());
    let _: Vec<PinConstraint> = Vec::new();
}
