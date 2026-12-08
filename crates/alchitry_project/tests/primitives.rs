use alchitry_boards::Board;
use alchitry_diagnostics::Severity;
use alchitry_project::{FileRole, Workspace};

#[test]
fn family_primitives_are_analysis_only_and_switch_with_the_board() {
    let mut workspace = Workspace::new();
    assert_eq!(
        workspace
            .files()
            .filter(|file| file.role == FileRole::Primitive)
            .count(),
        2
    );

    let source = workspace
        .upsert_file(
            "rtl/top.sv",
            "module top(input i, output o, output ser_o); OBUFDS buffer(.I(i), .O(o), .OB()); OSERDESE2 serializer(.RST(i), .CLK(i), .CLKDIV(i), .D1(i), .D2(i), .D3(i), .D4(i), .D5(i), .D6(i), .D7(i), .D8(i), .TCE(i), .OCE(i), .T1(i), .T2(i), .T3(i), .T4(i), .OQ(ser_o), .SHIFTIN1(i), .SHIFTIN2(i), .SHIFTOUT1(), .SHIFTOUT2()); endmodule\n",
            FileRole::Source,
        )
        .unwrap();
    workspace.set_board(Some(Board::Au));
    let primitives: Vec<_> = workspace
        .files()
        .filter(|file| file.role == FileRole::Primitive)
        .collect();
    assert_eq!(primitives.len(), 1);
    assert!(primitives[0].text.contains("module OBUFDS"));
    let primitive_id = primitives[0].id;
    drop(primitives);

    let diagnostics = workspace.diagnostics();
    assert!(
        !diagnostics
            .iter()
            .any(|diagnostic| diagnostic.file == primitive_id)
    );
    assert!(!diagnostics.iter().any(|diagnostic| {
        diagnostic.severity == Severity::Error && diagnostic.code == "unknown-definition"
    }));
    assert!(
        workspace
            .build_inputs()
            .source_files
            .iter()
            .all(|file| file.role != FileRole::Primitive)
    );
    assert!(
        workspace
            .rename(primitive_id, 1.into(), "renamed")
            .unwrap_err()
            .contains("renameable")
    );

    workspace.set_board(Some(Board::Cu));
    let primitives: Vec<_> = workspace
        .files()
        .filter(|file| file.role == FileRole::Primitive)
        .collect();
    assert_eq!(primitives.len(), 1);
    assert!(primitives[0].text.contains("module SB_IO"));
    assert!(workspace.file(source).is_some());
}
