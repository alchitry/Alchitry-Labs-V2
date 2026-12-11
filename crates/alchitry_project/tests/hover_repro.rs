use alchitry_project::{FileRole, Workspace};
use text_size::TextSize;

fn at(text: &str, needle: &str) -> TextSize {
    TextSize::from(text.find(needle).unwrap() as u32)
}

#[test]
fn repro_non_ansi_sv_port_hover() {
    let sv = "module child (clk, data, valid);\n    input clk;\n    input [7:0] data;\n    output reg valid;\n    always @(posedge clk) valid <= |data;\nendmodule\n";
    let mut workspace = Workspace::new();
    let file = workspace
        .upsert_file("child.sv", sv, FileRole::Source)
        .unwrap();
    for needle in ["|data", "valid <=", "posedge clk"] {
        let offset = at(sv, needle) + TextSize::from(if needle.starts_with('|') { 2 } else if needle.starts_with("posedge") { 9 } else { 1 });
        let hover = workspace.hover(file, offset);
        eprintln!("{needle}: {hover:#?}");
    }
    let lucid = "module top (input clk, output led[8]) {\n    const W = $clog2(16)\n    always {\n        led = $resize(W, 8)\n    }\n}\n";
    let lfile = workspace.upsert_file("top.luc", lucid, FileRole::Source).unwrap();
    for needle in ["$clog2", "$resize"] {
        let hover = workspace.hover(lfile, at(lucid, needle) + TextSize::from(2));
        eprintln!("{needle}: {hover:#?}");
    }
}
