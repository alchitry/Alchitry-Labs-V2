use std::collections::HashSet;

use alchitry_boards::{
    ARTIX7_IO_STANDARDS, BOARD_DISPLAY_ORDER, BOARDS, Board, BoardSide, ConverterVersion,
    FpgaFamily, ICE40_IO_STANDARDS, IO_V1_PINOUT, IO_V2_PINOUT, IoPinout, PinDirection, PinSlew,
    Toolchain,
};

fn all_io_pinout_pins(pinout: &IoPinout) -> Vec<&'static str> {
    pinout
        .leds
        .iter()
        .flatten()
        .chain(pinout.dips.iter().flatten())
        .chain(pinout.buttons.iter())
        .chain(pinout.selects.iter())
        .chain(pinout.segments.iter())
        .copied()
        .collect()
}

#[test]
fn board_from_name_resolves_canonical_names_and_aliases_case_insensitively() {
    assert_eq!(Board::from_name("Alchitry Au V2"), Some(Board::AuV2T35));
    assert_eq!(Board::from_name("auv2-50t"), Some(Board::AuV2T50));
    assert_eq!(Board::from_name("Cu"), Some(Board::Cu));
    assert_eq!(Board::from_name("PtV2-200T"), Some(Board::PtV2T200));
    assert_eq!(Board::from_name(""), None);
    assert_eq!(Board::from_name("Unknown Board"), None);

    let mut seen_names = HashSet::new();
    for board in BOARDS {
        let canonical = board.name();
        assert!(
            seen_names.insert(canonical.to_ascii_lowercase()),
            "duplicate board identifier {canonical:?}"
        );
        assert_eq!(Board::from_name(canonical), Some(board));
        assert_eq!(
            Board::from_name(&canonical.to_ascii_lowercase()),
            Some(board)
        );
        assert_eq!(
            Board::from_name(&canonical.to_ascii_uppercase()),
            Some(board)
        );
        for &alias in board.aliases() {
            assert!(
                seen_names.insert(alias.to_ascii_lowercase()),
                "colliding board alias {alias:?} for {board}"
            );
            assert_eq!(Board::from_name(alias), Some(board));
            assert_eq!(Board::from_name(&alias.to_ascii_lowercase()), Some(board));
            assert_eq!(Board::from_name(&alias.to_ascii_uppercase()), Some(board));
        }
    }
}

#[test]
fn boards_report_expected_fpga_parts_and_families() {
    assert_eq!(BOARDS.len(), 8);
    assert_eq!(Board::Au.fpga_part(), "xc7a35tftg256-1");
    assert_eq!(Board::AuPlus.fpga_part(), "xc7a100tftg256-1");
    assert_eq!(Board::AuV2T35.fpga_part(), "xc7a35tftg256-2");
    assert_eq!(Board::AuV2T50.fpga_part(), "xc7a50tftg256-2");
    assert_eq!(Board::Cu.fpga_part(), "ICE40HX8K-CB132IC");
    assert_eq!(Board::CuV2.fpga_part(), "ICE40HX8K-CB132IC");
    assert_eq!(Board::PtV2T100.fpga_part(), "xc7a100tfgg484-2");
    assert_eq!(Board::PtV2T200.fpga_part(), "xc7a200tfbg484-2");

    assert_eq!(Board::Au.family(), FpgaFamily::Artix7);
    assert_eq!(Board::AuPlus.family(), FpgaFamily::Artix7);
    assert_eq!(Board::AuV2T35.family(), FpgaFamily::Artix7);
    assert_eq!(Board::AuV2T50.family(), FpgaFamily::Artix7);
    assert_eq!(Board::Cu.family(), FpgaFamily::Ice40);
    assert_eq!(Board::CuV2.family(), FpgaFamily::Ice40);
    assert_eq!(Board::PtV2T100.family(), FpgaFamily::Artix7);
    assert_eq!(Board::PtV2T200.family(), FpgaFamily::Artix7);
}

#[test]
fn board_display_order_matches_boards_catalog() {
    assert_eq!(BOARD_DISPLAY_ORDER.len(), BOARDS.len());
    let ordered: HashSet<Board> = BOARD_DISPLAY_ORDER.into_iter().collect();
    let catalog: HashSet<Board> = BOARDS.into_iter().collect();
    assert_eq!(ordered.len(), 8);
    assert_eq!(ordered, catalog);
}

#[test]
fn board_display_and_converter_version_strings_match_canonical_names() {
    for board in BOARDS {
        assert_eq!(board.to_string(), board.name());
    }
    assert_eq!(ConverterVersion::V1.as_str(), "V1");
    assert_eq!(ConverterVersion::V2.as_str(), "V2");
    assert_eq!(ConverterVersion::PtAlpha.as_str(), "PT_ALPHA");
}

#[test]
fn boards_select_expected_toolchain_and_ice40_device_package() {
    assert_eq!(Board::Au.toolchain(), Toolchain::Vivado);
    assert_eq!(Board::Au.ice_device(), None);
    assert_eq!(Board::Au.ice_package(), None);

    assert_eq!(Board::Cu.toolchain(), Toolchain::IceCube2);
    assert_eq!(Board::Cu.ice_device(), Some("iCE40HX8K"));
    assert_eq!(Board::Cu.ice_package(), Some("CB132"));

    assert_eq!(Board::CuV2.toolchain(), Toolchain::IceCube2);
    assert_eq!(Board::CuV2.ice_device(), Some("iCE40HX8K"));
    assert_eq!(Board::CuV2.ice_package(), Some("CB132"));
}

#[test]
fn boards_report_expected_spi_bus_widths() {
    // SPI bus widths match the values Alchitry Labs applies per board.
    assert_eq!(Board::Au.spi_bus_width(), 2);
    assert_eq!(Board::AuPlus.spi_bus_width(), 2);
    assert_eq!(Board::AuV2T35.spi_bus_width(), 4);
    assert_eq!(Board::AuV2T50.spi_bus_width(), 4);
    assert_eq!(Board::PtV2T100.spi_bus_width(), 4);
    assert_eq!(Board::PtV2T200.spi_bus_width(), 4);
    assert_eq!(Board::Cu.spi_bus_width(), 1);
    assert_eq!(Board::CuV2.spi_bus_width(), 1);
}

#[test]
fn board_converters_match_expected_sides_versions_and_pin_counts() {
    assert_eq!(Board::Au.converters().len(), 1);
    assert_eq!(Board::Au.converters()[0].pins.len(), 170);

    assert_eq!(Board::AuV2T35.converters().len(), 2);
    assert_eq!(Board::AuV2T35.converters()[0].pins.len(), 172);

    assert_eq!(Board::Cu.converters().len(), 1);
    assert_eq!(Board::Cu.converters()[0].pins.len(), 95);

    assert_eq!(Board::CuV2.converters().len(), 2);
    assert_eq!(Board::CuV2.converters()[0].pins.len(), 95);

    let pt100 = Board::PtV2T100.converters();
    assert_eq!(pt100.len(), 3);
    assert_eq!(pt100[0].side, BoardSide::Top);
    assert_eq!(pt100[0].version, ConverterVersion::V2);
    assert_eq!(pt100[0].pins.len(), 191);
    assert_eq!(pt100[1].side, BoardSide::Bottom);
    assert_eq!(pt100[1].version, ConverterVersion::V2);
    assert_eq!(pt100[1].pins.len(), 112);
    assert_eq!(pt100[2].side, BoardSide::Top);
    assert_eq!(pt100[2].version, ConverterVersion::PtAlpha);
    assert_eq!(pt100[2].pins.len(), 191);

    let pt200 = Board::PtV2T200.converters();
    assert_eq!(pt200.len(), 2);
    assert_eq!(pt200[0].side, BoardSide::Top);
    assert_eq!(pt200[0].version, ConverterVersion::V2);
    assert_eq!(pt200[0].pins.len(), 191);
    assert_eq!(pt200[1].side, BoardSide::Bottom);
    assert_eq!(pt200[1].version, ConverterVersion::V2);
    assert_eq!(pt200[1].pins.len(), 112);
}

#[test]
fn v1_adapter_converters_map_board_pins_to_v2_fpga_pins() {
    let au_adapter = Board::AuV2T35
        .converters()
        .iter()
        .find(|converter| converter.version == ConverterVersion::V1)
        .unwrap();
    assert_eq!(au_adapter.side, BoardSide::Top);
    assert_eq!(au_adapter.pin("A2").unwrap().fpga_pin, "N6");
    assert_eq!(au_adapter.pin("LED0").unwrap().fpga_pin, "K13");

    let cu_adapter = Board::CuV2
        .converters()
        .iter()
        .find(|converter| converter.version == ConverterVersion::V1)
        .unwrap();
    assert_eq!(cu_adapter.side, BoardSide::Top);
    assert_eq!(cu_adapter.pin("A2").unwrap().fpga_pin, "C1");
    assert_eq!(cu_adapter.pin("A2").unwrap().bank, 3);
}

#[test]
fn converter_pin_lookup_returns_fpga_pin_and_bank() {
    let cu_converter = Board::Cu.converters()[0];
    let cu = cu_converter.pin("A2").unwrap();
    assert_eq!((cu.fpga_pin, cu.bank), ("M1", 3));
    assert_eq!(cu_converter.pin("NONEXISTENT"), None);
}

#[test]
fn converter_bank_voltages_match_board_hardware_specs() {
    let au_v1 = Board::Au.converters()[0];
    assert_eq!(au_v1.bank_voltages(34), Some(["3.3", "1.8"].as_slice()));
    assert_eq!(au_v1.bank_voltages(15), Some(["1.35"].as_slice()));
    assert_eq!(au_v1.bank_voltages(99), None);

    let au_v2 = Board::AuV2T35.converters()[0];
    assert_eq!(
        au_v2.bank_voltages(34),
        Some(["3.3", "2.5", "1.8"].as_slice())
    );
}

#[test]
fn io_standard_tables_expose_drive_and_direction_capabilities() {
    let lvcmos = ARTIX7_IO_STANDARDS
        .iter()
        .find(|standard| standard.name == "LVCMOS33")
        .unwrap();
    assert_eq!(lvcmos.drive, Some([4, 8, 12, 16].as_slice()));
    assert_eq!(lvcmos.slew, Some([PinSlew::Fast, PinSlew::Slow].as_slice()));
    assert!(lvcmos.directions.contains(&PinDirection::InOut));

    let ice_lvcmos = ICE40_IO_STANDARDS
        .iter()
        .find(|standard| standard.name == "LVCMOS33")
        .unwrap();
    assert_eq!(ice_lvcmos.vcco, "3.3");
    assert_eq!(ice_lvcmos.drive, None);
    assert_eq!(ice_lvcmos.slew, None);
    assert!(!ice_lvcmos.diff_term);
    assert!(ice_lvcmos.directions.contains(&PinDirection::InOut));
}

#[test]
fn io_pinout_selects_version_and_maps_65_unique_pins_in_board_converters() {
    assert_eq!(IoPinout::for_version(ConverterVersion::V1), &IO_V1_PINOUT);
    assert_eq!(IoPinout::for_version(ConverterVersion::V2), &IO_V2_PINOUT);
    assert_eq!(
        IoPinout::for_version(ConverterVersion::PtAlpha),
        &IO_V2_PINOUT
    );

    let v1_pins = all_io_pinout_pins(&IO_V1_PINOUT);
    assert_eq!(v1_pins.len(), 65);
    assert_eq!(v1_pins.iter().copied().collect::<HashSet<_>>().len(), 65);

    let v2_pins = all_io_pinout_pins(&IO_V2_PINOUT);
    assert_eq!(v2_pins.len(), 65);
    assert_eq!(v2_pins.iter().copied().collect::<HashSet<_>>().len(), 65);

    for board in BOARDS {
        for converter in board.converters() {
            if converter.side != BoardSide::Top {
                continue;
            }
            let expected_pins = all_io_pinout_pins(IoPinout::for_version(converter.version));
            for pin_name in expected_pins {
                assert!(
                    converter.pin(pin_name).is_some(),
                    "IoPinout pin {pin_name} missing from {} ({}) converter",
                    board.name(),
                    converter.name
                );
            }
        }
    }
}

#[test]
fn board_converters_and_io_standard_tables_satisfy_integrity_invariants() {
    for board in BOARDS {
        let expected_standards = match board.family() {
            FpgaFamily::Artix7 => ARTIX7_IO_STANDARDS,
            FpgaFamily::Ice40 => ICE40_IO_STANDARDS,
        };
        for converter in board.converters() {
            assert_eq!(
                converter.standards,
                expected_standards,
                "standards mismatch on {} ({})",
                board.name(),
                converter.name
            );

            let mut seen_banks = HashSet::new();
            for bank_voltage in converter.bank_vcco {
                assert!(
                    seen_banks.insert(bank_voltage.bank),
                    "duplicate bank {} in {} ({})",
                    bank_voltage.bank,
                    board.name(),
                    converter.name
                );
            }

            let mut seen_pins = HashSet::new();
            for pin in converter.pins {
                assert!(
                    !pin.name.is_empty(),
                    "empty pin name in {} ({})",
                    board.name(),
                    converter.name
                );
                assert!(
                    !pin.fpga_pin.is_empty(),
                    "empty fpga_pin for {} in {} ({})",
                    pin.name,
                    board.name(),
                    converter.name
                );
                assert!(
                    seen_pins.insert(pin.name),
                    "duplicate pin {} in {} ({})",
                    pin.name,
                    board.name(),
                    converter.name
                );
                assert!(
                    converter.bank_voltages(pin.bank).is_some(),
                    "pin {} references undefined bank {} in {} ({})",
                    pin.name,
                    pin.bank,
                    board.name(),
                    converter.name
                );
            }
        }
    }

    for (label, table) in [
        ("ARTIX7_IO_STANDARDS", ARTIX7_IO_STANDARDS),
        ("ICE40_IO_STANDARDS", ICE40_IO_STANDARDS),
    ] {
        let mut seen_names = HashSet::new();
        for standard in table {
            assert!(!standard.name.is_empty(), "empty standard name in {label}");
            assert!(
                seen_names.insert(standard.name),
                "duplicate standard {} in {label}",
                standard.name
            );
            assert!(
                !standard.vcco.is_empty(),
                "empty vcco for {} in {label}",
                standard.name
            );
            assert!(
                !standard.directions.is_empty(),
                "empty directions for {} in {label}",
                standard.name
            );
        }
    }
}
