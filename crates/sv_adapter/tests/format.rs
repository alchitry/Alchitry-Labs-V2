use std::path::Path;

use sv_adapter::format;

#[test]
fn formats_systemverilog_without_exposing_astli_types() {
    let formatted = format(
        Path::new("top.sv"),
        "module top; logic a; assign a=1; endmodule\n",
    )
    .unwrap();
    assert!(formatted.contains("assign a = 1;"), "{formatted}");
}

#[test]
fn preserves_escaped_identifier_tokens_while_formatting() {
    let formatted = format(
        Path::new("escaped.sv"),
        "module m;\nlogic \\a+b ;\nendmodule\n",
    )
    .unwrap();
    assert!(formatted.contains("logic \\a+b ;"), "{formatted}");
}

#[test]
fn preserves_invalid_systemverilog_verbatim_without_panicking() {
    let invalid = "module broken(;\n";
    assert_eq!(
        format(Path::new("broken.sv"), invalid),
        Ok(invalid.to_owned())
    );
}

#[test]
fn formatting_valid_systemverilog_is_idempotent() {
    let input = "module top(input logic clk, output logic q);\nalways_ff @(posedge clk) q<=1'b1;\nendmodule\n";
    let once = format(Path::new("top.sv"), input).unwrap();
    let twice = format(Path::new("top.sv"), &once).unwrap();
    assert_eq!(twice, once);
}
