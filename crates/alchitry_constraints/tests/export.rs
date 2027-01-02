use std::{fs, path::PathBuf};

use alchitry_boards::Board;
use alchitry_constraints::{
    ConstraintFile, PortDirection, PortType, TopPort, TopPorts, check_acf, to_pcf, to_sdc, to_xdc,
};
use alchitry_diagnostics::FileId;
use text_size::{TextRange, TextSize};

#[test]
fn clean_template_acf_exports_have_a_stable_format_neutral_snapshot() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../alchitry_project/test_data/projects/clean/constraints/pins.acf");
    let text = fs::read_to_string(&path).unwrap();
    let (constraints, diagnostics) = check_acf(
        &[ConstraintFile {
            file: FileId(1),
            path,
            text,
            library: false,
        }],
        Some(Board::Au),
        Some(&TopPorts {
            ports: vec![TopPort {
                name: "clk".to_owned(),
                direction: PortDirection::Input,
                width: PortType::Bits(1),
                sv_shape: None,
                file: FileId(2),
                range: TextRange::new(TextSize::from(0), TextSize::from(3)),
            }],
        }),
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    let top = TopPorts {
        ports: vec![TopPort {
            name: "clk".to_owned(),
            direction: PortDirection::Input,
            width: PortType::Bits(1),
            sv_shape: None,
            file: FileId(2),
            range: TextRange::new(TextSize::from(0), TextSize::from(3)),
        }],
    };
    let rendered = format!(
        "XDC:\n{}\nPCF:\n{}\nSDC:\n{}",
        to_xdc(&constraints, &top, Board::Au.spi_bus_width()),
        to_pcf(&constraints, &top),
        to_sdc(&constraints, &top)
    );
    insta::assert_snapshot!(rendered);
}
