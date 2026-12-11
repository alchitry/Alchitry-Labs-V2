use alchitry_boards::{
    ARTIX7_IO_STANDARDS, Board, BoardSide, ConverterVersion, FpgaFamily, PinDirection, Toolchain,
};

#[test]
fn board_aliases_parts_and_families_match_the_catalog() {
    assert_eq!(Board::from_name("Alchitry Au V2"), Some(Board::AuV2T35));
    assert_eq!(Board::from_name("auv2-50t"), Some(Board::AuV2T50));
    assert_eq!(Board::from_name("Cu"), Some(Board::Cu));
    assert_eq!(Board::from_name("PtV2-200T"), Some(Board::PtV2T200));
    assert_eq!(Board::AuPlus.fpga_part(), "xc7a100tftg256-1");
    assert_eq!(Board::CuV2.family(), FpgaFamily::Ice40);
    assert_eq!(Board::PtV2T100.family(), FpgaFamily::Artix7);
    assert_eq!(alchitry_boards::BOARDS.len(), 8);
}

#[test]
fn boards_select_their_vendor_flow_and_configuration_parts() {
    assert_eq!(Board::Au.toolchain(), Toolchain::Vivado);
    assert_eq!(Board::CuV2.toolchain(), Toolchain::IceCube2);
    assert_eq!(Board::Cu.ice_device(), Some("iCE40HX8K"));
    assert_eq!(Board::Cu.ice_package(), Some("CB132"));
    assert_eq!(Board::Au.ice_device(), None);
    // SPI bus widths match the values Alchitry Labs applies per board.
    assert_eq!(Board::Au.spi_bus_width(), 2);
    assert_eq!(Board::AuPlus.spi_bus_width(), 2);
    assert_eq!(Board::AuV2T35.spi_bus_width(), 4);
    assert_eq!(Board::AuV2T50.spi_bus_width(), 4);
    assert_eq!(Board::PtV2T100.spi_bus_width(), 4);
    assert_eq!(Board::PtV2T200.spi_bus_width(), 4);
}

#[test]
fn converter_tables_have_expected_sizes_and_keep_v1_adapter_mappings() {
    assert_eq!(Board::Au.converters()[0].pins.len(), 170);
    assert_eq!(Board::AuV2T35.converters()[0].pins.len(), 172);
    assert_eq!(Board::Cu.converters()[0].pins.len(), 95);
    assert_eq!(Board::CuV2.converters()[0].pins.len(), 95);

    let adapter = Board::AuV2T35
        .converters()
        .iter()
        .find(|converter| converter.version == ConverterVersion::V1)
        .unwrap();
    assert_eq!(adapter.pin("A2").unwrap().fpga_pin, "N6");
    assert_eq!(adapter.pin("LED0").unwrap().fpga_pin, "K13");

    let cu = Board::Cu.converters()[0].pin("A2").unwrap();
    assert_eq!((cu.fpga_pin, cu.bank), ("M1", 3));

    let pt = Board::PtV2T100.converters();
    assert_eq!(pt[1].side, BoardSide::Bottom);
    assert_eq!(pt[2].version, ConverterVersion::PtAlpha);
    assert_eq!(pt[0].pins.len(), 191);
    assert_eq!(pt[1].pins.len(), 112);
    assert_eq!(pt[2].pins.len(), 191);
}

#[test]
fn converter_voltage_and_io_standard_capabilities_match_labs() {
    let au_v1 = Board::Au.converters()[0];
    assert_eq!(au_v1.bank_voltages(34), Some(["3.3", "1.8"].as_slice()));
    assert_eq!(au_v1.bank_voltages(15), Some(["1.35"].as_slice()));
    assert_eq!(au_v1.bank_voltages(99), None);

    let au_v2 = Board::AuV2T35.converters()[0];
    assert_eq!(
        au_v2.bank_voltages(34),
        Some(["3.3", "2.5", "1.8"].as_slice())
    );

    let lvcmos = ARTIX7_IO_STANDARDS
        .iter()
        .find(|standard| standard.name == "LVCMOS33")
        .unwrap();
    assert_eq!(lvcmos.drive, Some([4, 8, 12, 16].as_slice()));
    assert!(lvcmos.directions.contains(&PinDirection::InOut));
}
