use alchitry_diagnostics::FileId;
use alchitry_project::{FileRole, Workspace};
use text_size::TextSize;

fn add_lucid(workspace: &mut Workspace, path: &str, text: &str) -> FileId {
    workspace.upsert_file(path, text, FileRole::Source).unwrap()
}

#[test]
fn hls_workspace_hover_definition_rename_and_hierarchy() {
    let helper_src = r#"hls module mac_unit #(WIDTH = 16) (
    signed fixed<8, 8> input a,
    signed fixed<8, 8> input b,
    signed fixed<8, 8> output prod
) {
    signed fixed<8, 8> var tmp = a * b
    prod = tmp
}
"#;
    let dot_src = r#"hls module dot_calc (
    signed fixed<8, 8> mem vec_a[8],
    signed fixed<8, 8> output total
) {
    mac_unit u_mac
    signed fixed<8, 8> var acc = 0.0
    for (idx, 8) {
        acc = acc + u_mac(vec_a[idx], vec_a[idx])
    }
    total = acc
}
"#;
    let top_src = r#"module top (
    input clk,
    input rst,
    input go,
    input rdata[16],
    output addr[3],
    output res[16],
    output done_out
) {
    .clk(clk), .rst(rst) {
        dot_calc u_dot (.start(go), .vec_a_rdata(rdata))
    }
    always {
        addr = u_dot.vec_a_addr
        res = u_dot.total
        done_out = u_dot.done
    }
}
"#;

    let mut workspace = Workspace::new();
    let f_helper = add_lucid(&mut workspace, "mac_unit.luc", helper_src);
    let f_dot = add_lucid(&mut workspace, "dot_calc.luc", dot_src);
    let f_top = add_lucid(&mut workspace, "top.luc", top_src);
    workspace.set_top(Some("top".to_owned()));

    let diags = workspace.diagnostics();
    assert!(
        diags
            .iter()
            .all(|d| d.severity != alchitry_diagnostics::Severity::Error),
        "unexpected workspace errors: {diags:#?}"
    );

    // Hover on `dot_calc` reference in top.luc formats the HLS module header
    let dot_ref_offset = TextSize::from(top_src.find("dot_calc").unwrap() as u32);
    let mod_hover = workspace
        .hover(f_top, dot_ref_offset)
        .expect("hover on HLS module ref");
    let mod_decl = mod_hover.declaration.expect("hover declaration").line;
    assert!(
        mod_decl.starts_with("hls module dot_calc"),
        "expected 'hls module dot_calc ...', got: {mod_decl}"
    );
    assert!(
        mod_decl.contains("signed fixed<8, 8> mem vec_a[8]"),
        "expected fixed mem port in hover: {mod_decl}"
    );

    // Hover on `acc` reference inside dot_calc.luc formats `signed fixed<8, 8> var acc`
    let acc_ref_offset = TextSize::from(dot_src.rfind("acc").unwrap() as u32);
    let var_hover = workspace
        .hover(f_dot, acc_ref_offset)
        .expect("hover on HLS var ref");
    let var_decl = var_hover.declaration.expect("var hover decl").line;
    assert_eq!(var_decl, "signed fixed<8, 8> var acc");

    // Go-to-definition from `u_mac(...)` call jumps to `mac_unit u_mac` declaration
    let call_offset = TextSize::from(dot_src.rfind("u_mac").unwrap() as u32);
    let def = workspace
        .definition(f_dot, call_offset)
        .expect("u_mac definition");
    assert_eq!(def.file, f_dot);
    assert!(def.decl);
    assert_eq!(
        u32::from(def.range.start()) as usize,
        dot_src.find("u_mac").unwrap()
    );

    // Rename `tmp` inside mac_unit.luc updates both declaration and use
    let tmp_ref_offset = TextSize::from(helper_src.rfind("tmp").unwrap() as u32);
    let edits = workspace
        .rename(f_helper, tmp_ref_offset, "product")
        .expect("rename tmp");
    assert_eq!(edits.len(), 2);
    assert!(edits.iter().all(|(_, _, text)| text == "product"));

    // Design hierarchy resolves top -> u_dot (dot_calc) -> u_mac (mac_unit)
    let hierarchy = workspace.design_hierarchy();
    let root = hierarchy.root.expect("hierarchy root");
    assert_eq!(root.module_name, "top");
    let dot_child = root
        .children
        .iter()
        .find(|c| c.instance_name == "u_dot" && c.module_name == "dot_calc")
        .expect("u_dot in hierarchy");
    assert!(
        dot_child
            .children
            .iter()
            .any(|c| c.instance_name == "u_mac" && c.module_name == "mac_unit"),
        "expected u_mac under u_dot in hierarchy: {dot_child:#?}"
    );
}
