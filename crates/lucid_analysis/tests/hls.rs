use std::path::PathBuf;

use alchitry_diagnostics::{FileId, Severity};
use lucid_analysis::{
    AnalysisDatabase, Direction, HlsAttributes, LucidCompletionKind, LucidSymbolKey, ModuleKind,
    ModuleRef, ParamEnv, Project, SourceFile, codes, default_env, elaborate, lucid_completions,
    module_interface, module_signature, project_diagnostics, project_index, project_lucid_symbols,
    value::Width,
};
use lucid_syntax::parse;
use salsa::{Database as _, Setter as _};
use text_size::TextSize;

fn check_sources(
    sources: &[(&str, &str)],
    top: Option<&str>,
) -> Vec<alchitry_diagnostics::Diagnostic> {
    let db = AnalysisDatabase::default();
    let files: Vec<SourceFile> = sources
        .iter()
        .enumerate()
        .map(|(idx, (name, text))| {
            let parsed = parse(text);
            assert!(
                parsed.errors().is_empty(),
                "parse errors in {name}:\n{:?}\n{}",
                parsed.errors(),
                parsed.debug_tree()
            );
            SourceFile::new(
                &db,
                FileId(idx as u32),
                PathBuf::from(name),
                (*text).to_owned(),
            )
        })
        .collect();
    let project = Project::new(&db, files, Vec::new(), Vec::new(), top.map(str::to_owned));
    project_diagnostics(&db, project)
}

fn error_codes(diags: &[alchitry_diagnostics::Diagnostic]) -> Vec<&'static str> {
    diags
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.code)
        .collect()
}

#[test]
fn hls_module_and_pipeline_synthesize_expected_interfaces() {
    let db = AnalysisDatabase::default();
    let src = r#"
hls module gcd #(WIDTH = 16) (
    input a[WIDTH],
    input b[WIDTH],
    output result[WIDTH]
) {
    result = a + b
}

#[backpressure]
#[ii(2)]
#[target_freq("125MHz")]
#[clock_margin(0.25)]
#[share(false)]
hls pipeline fir #(N = 16) (
    signed fixed<4, 12> input sample,
    signed fixed<8, 8> mem coeffs[N],
    signed fixed<4, 12> output filtered
) {
    filtered = sample + coeffs[0]
}
"#;
    let file = SourceFile::new(&db, FileId(0), PathBuf::from("hls.luc"), src.to_owned());
    let project = Project::new(&db, vec![file], Vec::new(), Vec::new(), None);
    let index = project_index(&db, project);

    let ModuleRef::Lucid(gcd_id) = index.module("gcd").unwrap() else {
        panic!("expected Lucid gcd module");
    };
    let gcd_sig = module_signature(&db, project, gcd_id);
    assert_eq!(gcd_sig.kind, ModuleKind::HlsModule);
    let gcd_iface = module_interface(
        &db,
        project,
        ModuleRef::Lucid(gcd_id),
        *default_env(&db, project, gcd_id),
    );
    let gcd_ports: Vec<(&str, Direction, Width)> = gcd_iface
        .ports
        .iter()
        .map(|p| (p.name.as_str(), p.direction, p.width.clone()))
        .collect();
    assert_eq!(
        gcd_ports,
        vec![
            ("clk", Direction::Input, Width::Bits(1)),
            ("rst", Direction::Input, Width::Bits(1)),
            ("start", Direction::Input, Width::Bits(1)),
            ("done", Direction::Output, Width::Bits(1)),
            ("busy", Direction::Output, Width::Bits(1)),
            ("a", Direction::Input, Width::Bits(16)),
            ("b", Direction::Input, Width::Bits(16)),
            ("result", Direction::Output, Width::Bits(16)),
        ]
    );

    let ModuleRef::Lucid(fir_id) = index.module("fir").unwrap() else {
        panic!("expected Lucid fir pipeline");
    };
    let fir_sig = module_signature(&db, project, fir_id);
    assert_eq!(fir_sig.kind, ModuleKind::HlsPipeline);
    assert_eq!(
        fir_sig.hls_attrs,
        HlsAttributes {
            backpressure: true,
            target_ii: Some(2),
            target_freq_hz: Some(125_000_000),
            clock_margin_bps: Some(2500),
            share: Some(false),
        }
    );
    let fir_iface = module_interface(
        &db,
        project,
        ModuleRef::Lucid(fir_id),
        *default_env(&db, project, fir_id),
    );
    let fir_ports: Vec<(&str, Direction, bool, Width)> = fir_iface
        .ports
        .iter()
        .map(|p| (p.name.as_str(), p.direction, p.signed, p.width.clone()))
        .collect();
    assert_eq!(
        fir_ports,
        vec![
            ("clk", Direction::Input, false, Width::Bits(1)),
            ("rst", Direction::Input, false, Width::Bits(1)),
            ("in_valid", Direction::Input, false, Width::Bits(1)),
            ("out_valid", Direction::Output, false, Width::Bits(1)),
            ("in_ready", Direction::Output, false, Width::Bits(1)),
            ("out_ready", Direction::Input, false, Width::Bits(1)),
            ("sample", Direction::Input, true, Width::Bits(16)),
            ("coeffs_addr", Direction::Output, false, Width::Bits(4)),
            ("coeffs_rdata", Direction::Input, true, Width::Bits(16)),
            ("coeffs_wdata", Direction::Output, true, Width::Bits(16)),
            ("coeffs_we", Direction::Output, false, Width::Bits(1)),
            ("coeffs_ce", Direction::Output, false, Width::Bits(1)),
            ("filtered", Direction::Output, true, Width::Bits(16)),
        ]
    );
}

#[test]
fn rtl_module_instantiating_hls_module_and_pipeline_checks_and_elaborates() {
    let gcd_src = r#"
hls module gcd #(WIDTH = 16) (
    input a[WIDTH],
    input b[WIDTH],
    output result[WIDTH]
) {
    var x[WIDTH] = a
    var y[WIDTH] = b
    while (y != 0) {
        if (x > y) {
            x = x - y
        } else {
            y = y - x
        }
    }
    result = x
}
"#;
    let fir_src = r#"
#[backpressure]
hls pipeline scale (
    signed fixed<4, 12> input sample,
    signed fixed<4, 12> output scaled
) {
    scaled = sample
}
"#;
    let top_src = r#"
module top (
    input clk,
    input rst,
    input go,
    input a[8],
    input b[8],
    output out_gcd[8],
    output out_done,
    output out_busy,
    input in_v,
    input out_r,
    input s_in[16],
    output s_out[16],
    output out_v,
    output in_r
) {
    .clk(clk), .rst(rst) {
        gcd u_gcd (#WIDTH(8))
        scale u_scale
    }
    always {
        u_gcd.start = go
        u_gcd.a = a
        u_gcd.b = b
        out_gcd = u_gcd.result
        out_done = u_gcd.done
        out_busy = u_gcd.busy

        u_scale.in_valid = in_v
        u_scale.out_ready = out_r
        u_scale.sample = s_in
        s_out = u_scale.scaled
        out_v = u_scale.out_valid
        in_r = u_scale.in_ready
    }
}
"#;
    let diags = check_sources(
        &[
            ("gcd.luc", gcd_src),
            ("scale.luc", fir_src),
            ("top.luc", top_src),
        ],
        Some("top"),
    );
    assert!(
        error_codes(&diags).is_empty(),
        "expected zero errors, got: {diags:#?}"
    );

    // Also verify elaboration discovers concrete specialization gcd(#WIDTH(8)).
    let db = AnalysisDatabase::default();
    let f0 = SourceFile::new(&db, FileId(0), PathBuf::from("gcd.luc"), gcd_src.to_owned());
    let f1 = SourceFile::new(
        &db,
        FileId(1),
        PathBuf::from("scale.luc"),
        fir_src.to_owned(),
    );
    let f2 = SourceFile::new(&db, FileId(2), PathBuf::from("top.luc"), top_src.to_owned());
    let project = Project::new(
        &db,
        vec![f0, f1, f2],
        Vec::new(),
        Vec::new(),
        Some("top".into()),
    );
    let tree = elaborate(&db, project)
        .as_ref()
        .expect("elaboration should succeed");
    assert_eq!(tree.root.children.len(), 2);
    let gcd_node = tree
        .root
        .children
        .iter()
        .find(|n| n.path.ends_with("u_gcd"))
        .expect("u_gcd child");
    assert!(matches!(gcd_node.module, ModuleRef::Lucid(id) if id.name(&db) == "gcd"));
    let width_param = gcd_node
        .env
        .values(&db)
        .iter()
        .find(|(k, _)| k == "WIDTH")
        .expect("WIDTH param");
    assert_eq!(
        width_param.1.value.integer().map(|v| v.to_string()),
        Some("8".to_owned())
    );
}

#[test]
fn rtl_instantiation_of_hls_missing_synthesized_port_reports_l0406() {
    let src = r#"
hls module adder (
    input a[8],
    input b[8],
    output y[8]
) {
    y = a + b
}

module top (
    input clk,
    input rst,
    input a[8],
    input b[8],
    output y[8]
) {
    .clk(clk), .rst(rst) {
        adder u_add (.a(a), .b(b))
    }
    always {
        y = u_add.y
    }
}
"#;
    let diags = check_sources(&[("top.luc", src)], Some("top"));
    assert!(
        diags
            .iter()
            .any(|d| d.code == codes::MISSING_PORT && d.message.contains("start")),
        "expected missing 'start' port L0406, got: {diags:#?}"
    );
}

#[test]
fn hls_dot_product_fixed_mac_and_sub_hls_calls_pass_cleanly() {
    let src = r#"
hls module mul_add #(WIDTH = 16) (
    input a[WIDTH],
    input b[WIDTH],
    input c[WIDTH],
    output res[WIDTH]
) {
    res = a * b + c
}

hls module dot_product #(N = 8, WIDTH = 16) (
    mem a[N][WIDTH],
    mem b[N][WIDTH],
    output acc[WIDTH]
) {
    mul_add u_mac (#WIDTH(WIDTH))
    var sum[WIDTH] = 0
    pipeline for (i, N) {
        sum = u_mac(a[i], b[i], sum)
    }
    acc = sum
}

hls module fixed_mac (
    signed fixed<8, 8> input a,
    signed fixed<8, 8> input b,
    signed fixed<8, 8> output acc
) {
    signed fixed<8, 8> var prod = a * b
    signed fixed<8, 8> var total = 0.0
    total = total + prod
    acc = total
}
"#;
    let diags = check_sources(&[("dsp.luc", src)], None);
    assert!(
        error_codes(&diags).is_empty(),
        "expected zero errors, got: {diags:#?}"
    );

    // Transitive elaboration from dot_product discovers u_mac specialization.
    let db = AnalysisDatabase::default();
    let f0 = SourceFile::new(&db, FileId(0), PathBuf::from("dsp.luc"), src.to_owned());
    let project = Project::new(
        &db,
        vec![f0],
        Vec::new(),
        Vec::new(),
        Some("dot_product".into()),
    );
    let tree = elaborate(&db, project)
        .as_ref()
        .expect("elaborate dot_product");
    assert!(
        tree.root.children.iter().any(|child| {
            child.path.ends_with("u_mac")
                && matches!(child.module, ModuleRef::Lucid(id) if id.name(&db) == "mul_add")
        }),
        "expected u_mac in elaborated tree: {tree:#?}"
    );
}

#[test]
fn hls_invalid_attributes_fixed_mem_loops_calls_and_rtl_insts_report_errors() {
    // 1. #[backpressure] on hls module, #[ii(0)], unknown attr
    let attrs_src = r#"
#[backpressure]
#[ii(0)]
#[clock_margin(1.5)]
#[unknown_attr]
hls module bad_attrs (
    input x[8],
    output y[8]
) {
    y = x
}
"#;
    let diags = check_sources(&[("attrs.luc", attrs_src)], None);
    let l0604_count = diags
        .iter()
        .filter(|d| d.code == codes::HLS_INVALID_ATTRIBUTE)
        .count();
    assert!(
        l0604_count >= 4,
        "expected >= 4 L0604 diagnostics, got: {diags:#?}"
    );

    // 2. fixed<0, 0>, mem without width, while in pipeline, dynamic for in pipeline
    let pipe_src = r#"
hls pipeline bad_pipe (
    fixed<0, 0> input bad_fx,
    input n[8],
    mem bad_mem[16],
    output y[8]
) {
    mem local_bad[8]
    while (n > 0) {
        y = n
    }
    for (i, n) {
        y = i[7:0]
    }
    for (j, 4, 0, 0) {
        y = bad_fx[7:0] + bad_mem[0] + local_bad[0] + j[7:0]
    }
}
"#;
    let diags = check_sources(&[("pipe.luc", pipe_src)], None);
    let err_codes = error_codes(&diags);
    assert!(
        err_codes.contains(&codes::HLS_INVALID_FIXED_TYPE),
        "expected L0605: {diags:#?}"
    );
    assert!(
        err_codes.contains(&codes::HLS_INVALID_MEM_PORT),
        "expected L0607: {diags:#?}"
    );
    assert!(
        diags
            .iter()
            .filter(|d| d.code == codes::HLS_INVALID_FOR_LOOP)
            .count()
            >= 3,
        "expected >= 3 L0608 (while, dynamic for, step 0): {diags:#?}"
    );

    // 3. Instantiating RTL module inside HLS, bad call arg count, calling 0-output module in expr, writing to input & for-var
    let calls_src = r#"
module rtl_mod (input x[8], output y[8]) {
    always { y = x }
}

hls module sink (input x[8]) {
    var t[8] = x
    t = t + 1
}

hls module caller (input a[8], output y[8]) {
    rtl_mod u_rtl
    sink u_sink
    y = u_sink(a)
    u_sink(a, a)
    y = unknown_callee(a)
    a = 8d1
    for (k, 4) {
        k = 32d0
    }
}
"#;
    let diags = check_sources(&[("calls.luc", calls_src)], None);
    let err_codes = error_codes(&diags);
    assert!(
        err_codes.contains(&codes::HLS_RTL_INSTANCE_FORBIDDEN),
        "expected L0609: {diags:#?}"
    );
    assert!(
        diags
            .iter()
            .filter(|d| d.code == codes::HLS_INVALID_CALL)
            .count()
            >= 3,
        "expected >= 3 L0606: {diags:#?}"
    );
    assert!(
        diags
            .iter()
            .filter(|d| d.code == codes::WRITE_READ_ONLY)
            .count()
            >= 2,
        "expected >= 2 L0303 (writing input 'a' and loop var 'k'): {diags:#?}"
    );
}

#[test]
fn hls_par_static_hazard_checker_detects_write_mem_and_call_conflicts() {
    let bad_par = r#"
hls module helper (input x[8], output y[8]) {
    y = x + 1
}

hls module hazards (
    input in_a[8],
    mem m[16][8],
    output out_a[8],
    output out_b[8]
) {
    helper u_h
    var v1[8] = 0
    var v2[8] = 0

    // Write-write conflict on v1 (L0601)
    par {
        v1 = in_a
        v1 = in_a + 1
    }

    // Read-write race on v2 (L0601)
    par {
        out_a = v2
        v2 = in_a
    }

    // Single-port memory conflict on m (L0602)
    par {
        out_a = m[0]
        out_b = m[1]
    }

    // Concurrent call to same sub-HLS instance u_h (L0603)
    par {
        out_a = u_h(in_a)
        out_b = u_h(v1)
    }
}
"#;
    let diags = check_sources(&[("hazards.luc", bad_par)], None);
    let write_conflicts: Vec<_> = diags
        .iter()
        .filter(|d| d.code == codes::HLS_PAR_WRITE_CONFLICT)
        .collect();
    let mem_conflicts: Vec<_> = diags
        .iter()
        .filter(|d| d.code == codes::HLS_PAR_MEM_CONFLICT)
        .collect();
    let call_conflicts: Vec<_> = diags
        .iter()
        .filter(|d| d.code == codes::HLS_PAR_CALL_CONFLICT)
        .collect();

    assert_eq!(write_conflicts.len(), 2, "expected 2 L0601: {diags:#?}");
    assert!(write_conflicts.iter().all(|d| !d.labels.is_empty()));
    assert_eq!(mem_conflicts.len(), 1, "expected 1 L0602: {diags:#?}");
    assert!(!mem_conflicts[0].labels.is_empty());
    assert_eq!(call_conflicts.len(), 1, "expected 1 L0603: {diags:#?}");
    assert!(!call_conflicts[0].labels.is_empty());

    // Safe par patterns must produce zero errors.
    let safe_par = r#"
hls module helper (input x[8], output y[8]) {
    y = x + 1
}

hls module safe_hazards (
    input in_a[8],
    mem m_a[16][8],
    mem m_b[16][8],
    output out_a[8],
    output out_b[8]
) {
    helper u_h1
    helper u_h2
    var shared_read[8] = in_a

    par {
        {
            var local_tmp[8] = m_a[0]
            local_tmp = local_tmp + shared_read
            out_a = u_h1(local_tmp)
        }
        {
            var local_tmp[8] = m_b[0]
            local_tmp = local_tmp + shared_read
            out_b = u_h2(local_tmp)
        }
    }
}
"#;
    let safe_diags = check_sources(&[("safe.luc", safe_par)], None);
    assert!(
        error_codes(&safe_diags).is_empty(),
        "expected zero errors for safe par, got: {safe_diags:#?}"
    );
}

#[test]
fn hls_symbols_and_completions_work_inside_hls_and_from_rtl() {
    let db = AnalysisDatabase::default();
    let helper_src = r#"hls module inc (input x[8], output y[8]) {
    y = x + 1
}
"#;
    let hls_src = r#"hls module worker (input a[8], mem buf[16][8], output out[8]) {
    inc u_inc
    var acc[8] = 0
    for (idx, 4) {
        acc = u_inc(acc) + buf[idx] + a
    }
    out = acc
}
"#;
    let rtl_src = r#"module top (input clk, input rst, input go, output done_o) {
    .clk(clk), .rst(rst) {
        worker u_w (.start(go))
    }
    always {
        done_o = u_w.done
        u_w.
        done_o = u_w.
    }
}
"#;
    let f0 = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("inc.luc"),
        helper_src.to_owned(),
    );
    let f1 = SourceFile::new(
        &db,
        FileId(1),
        PathBuf::from("worker.luc"),
        hls_src.to_owned(),
    );
    let f2 = SourceFile::new(&db, FileId(2), PathBuf::from("top.luc"), rtl_src.to_owned());
    let project = Project::new(
        &db,
        vec![f0, f1, f2],
        Vec::new(),
        Vec::new(),
        Some("top".into()),
    );

    // 1. Symbols: hls module, sub-HLS call, var, mem, for-var, and synthesized ports in RTL
    let symbols = project_lucid_symbols(&db, project);
    assert!(
        symbols
            .iter()
            .any(|o| o.key == LucidSymbolKey::Module("worker".into())
                && o.decl
                && o.file == FileId(1)),
        "worker module decl missing"
    );
    assert!(
        symbols
            .iter()
            .any(|o| o.key == LucidSymbolKey::Module("worker".into())
                && !o.decl
                && o.file == FileId(2)),
        "worker module ref in RTL missing"
    );
    assert!(
        symbols.iter().any(
            |o| o.key == LucidSymbolKey::Port("worker".into(), "start".into())
                && !o.decl
                && o.file == FileId(2)
        ),
        "synthesized start port ref in RTL missing"
    );
    assert!(
        symbols.iter().any(
            |o| o.key == LucidSymbolKey::Port("worker".into(), "done".into())
                && !o.decl
                && o.file == FileId(2)
        ),
        "synthesized done port ref in RTL missing"
    );

    // Check u_inc declaration and CallExpr reference share the same symbol key
    let u_inc_decl_pos = hls_src.find("u_inc").unwrap() as u32;
    let u_inc_call_pos = hls_src.rfind("u_inc").unwrap() as u32;
    let decl_occ = symbols
        .iter()
        .find(|o| {
            o.file == FileId(1) && o.decl && o.range.start() == TextSize::from(u_inc_decl_pos)
        })
        .expect("u_inc decl");
    let call_occ = symbols
        .iter()
        .find(|o| {
            o.file == FileId(1) && !o.decl && o.range.start() == TextSize::from(u_inc_call_pos)
        })
        .expect("u_inc call ref");
    assert_eq!(decl_occ.key, call_occ.key);

    // Check `idx` for-loop variable declaration & reference share the same symbol key
    let idx_decl_pos = hls_src.find("idx").unwrap() as u32;
    let idx_ref_pos = hls_src.rfind("idx").unwrap() as u32;
    let idx_decl = symbols
        .iter()
        .find(|o| o.file == FileId(1) && o.decl && o.range.start() == TextSize::from(idx_decl_pos))
        .expect("idx decl");
    let idx_ref = symbols
        .iter()
        .find(|o| o.file == FileId(1) && !o.decl && o.range.start() == TextSize::from(idx_ref_pos))
        .expect("idx ref");
    assert_eq!(idx_decl.key, idx_ref.key);

    // 2. Completions on RTL instance `u_w.` filter synthesized HLS ports by write (LHS) vs read (RHS)
    let lhs_dot = (rtl_src.find("        u_w.\n").unwrap() + "        u_w.".len()) as u32;
    let lhs_labels: Vec<String> = lucid_completions(&db, project, f2, TextSize::from(lhs_dot))
        .into_iter()
        .map(|c| c.label)
        .collect();
    assert!(
        lhs_labels.iter().any(|l| l == "start"),
        "missing start: {lhs_labels:?}"
    );
    assert!(
        lhs_labels.iter().any(|l| l == "buf_rdata"),
        "missing buf_rdata: {lhs_labels:?}"
    );

    let rhs_dot = (rtl_src.find("done_o = u_w.\n").unwrap() + "done_o = u_w.".len()) as u32;
    let rhs_labels: Vec<String> = lucid_completions(&db, project, f2, TextSize::from(rhs_dot))
        .into_iter()
        .map(|c| c.label)
        .collect();
    assert!(
        rhs_labels.iter().any(|l| l == "done"),
        "missing done: {rhs_labels:?}"
    );
    assert!(
        rhs_labels.iter().any(|l| l == "busy"),
        "missing busy: {rhs_labels:?}"
    );
    assert!(
        rhs_labels.iter().any(|l| l == "buf_addr"),
        "missing buf_addr: {rhs_labels:?}"
    );

    // 3. Completions inside HLS body offer local vars, mems, for-var, sub-HLS instances, and HLS keywords
    let hls_edit_src = r#"hls module worker (input a[8], mem buf[16][8], output out[8]) {
    inc u_inc
    var acc[8] = 0
    for (idx, 4) {
        
    }
}
"#;
    let f1_comp = SourceFile::new(
        &db,
        FileId(10),
        PathBuf::from("worker2.luc"),
        hls_edit_src.to_owned(),
    );
    let project2 = Project::new(&db, vec![f0, f1_comp], Vec::new(), Vec::new(), None);
    let inside_for = (hls_edit_src.find("        \n").unwrap() + 8) as u32;
    let hls_comps = lucid_completions(&db, project2, f1_comp, TextSize::from(inside_for));
    let labels: Vec<&str> = hls_comps.iter().map(|c| c.label.as_str()).collect();
    assert!(labels.contains(&"acc"), "missing var acc: {labels:?}");
    assert!(labels.contains(&"buf"), "missing mem buf: {labels:?}");
    assert!(
        labels.contains(&"u_inc"),
        "missing instance u_inc: {labels:?}"
    );
    assert!(
        labels.contains(&"while"),
        "missing keyword while: {labels:?}"
    );
    assert!(labels.contains(&"par"), "missing keyword par: {labels:?}");
    assert!(
        hls_comps
            .iter()
            .any(|c| c.label == "inc" && c.kind == LucidCompletionKind::Module),
        "missing HLS module inc: {hls_comps:?}"
    );
}

#[test]
fn editing_hls_module_body_does_not_reexecute_module_signature() {
    let mut db = AnalysisDatabase::default();
    let initial = "hls module fast #(W = 8) (input x[W], output y[W]) {\n    y = x\n}\n";
    let file = SourceFile::new(
        &db,
        FileId(0),
        PathBuf::from("fast.luc"),
        initial.to_owned(),
    );
    let project = Project::new(&db, vec![file], Vec::new(), Vec::new(), None);

    let sig_key = {
        let index = project_index(&db, project);
        let ModuleRef::Lucid(fast_id) = index.module("fast").unwrap() else {
            panic!("expected Lucid module");
        };
        db.start_event_log();
        let _ = module_signature(&db, project, fast_id);
        db.take_event_log()
            .into_iter()
            .find_map(|(ingredient, key)| {
                db.ingredient_debug_name(ingredient)
                    .contains("module_signature")
                    .then_some(key)
            })
            .expect("module_signature executed during prime")
    };

    db.start_event_log();
    file.set_text(&mut db).to(
        "hls module fast #(W = 8) (input x[W], output y[W]) {\n    var t[W] = x + 1\n    y = t\n}\n"
            .to_owned(),
    );
    let index = project_index(&db, project);
    let ModuleRef::Lucid(fast_id) = index.module("fast").unwrap() else {
        panic!("expected Lucid module");
    };
    let _ = module_signature(&db, project, fast_id);
    let _ = module_interface(
        &db,
        project,
        ModuleRef::Lucid(fast_id),
        ParamEnv::new(&db, default_env(&db, project, fast_id).values(&db).clone()),
    );
    let executed: Vec<_> = db
        .take_event_log()
        .into_iter()
        .map(|(ingredient, key)| (db.ingredient_debug_name(ingredient).to_string(), key))
        .collect();

    assert!(
        executed
            .iter()
            .all(|(name, key)| !(name.contains("module_signature") && key == &sig_key)),
        "module_signature should not re-execute on HLS body edit: {executed:#?}"
    );
}

#[test]
fn hls_float32_float16_and_bfloat16_valid_operations_and_casts() {
    let src = r#"
hls module float_ops (
    float32 input a,
    float32 input b,
    float16 input h,
    bfloat16 input bf,
    signed input n[16],
    signed fixed<8, 8> input fx,
    float32 mem buf[16],
    float32 output f_out,
    float16 output h_out,
    bfloat16 output bf_out,
    signed output i_out[32],
    output u_out[16],
    signed fixed<8, 8> output fx_out
) {
    float32 var acc = 0.0
    float16 var h_tmp = -1.5
    bfloat16 var bf_tmp = 2.25

    acc = a * b + 1.5 - (-a) / (b + 0.5)
    acc = $sqrt(acc)
    acc = acc + buf[0]
    buf[1] = acc

    h_tmp = h * h_tmp + $to_float16(acc)
    bf_tmp = bf + bf_tmp + $to_bfloat(n) + $to_bfloat(fx)

    if (acc > 0.0 && h_tmp != 0.0) {
        f_out = acc + $to_float(h_tmp) + $to_float(bf_tmp)
    } else {
        f_out = 0.0
    }

    h_out = $sqrt(h_tmp)
    bf_out = $sqrt(bf_tmp)
    i_out = $to_signed(f_out)
    u_out = $to_int(h_out, 16)
    fx_out = $to_fixed(f_out, 8, 8)
}

module rtl_caller (
    input clk,
    input rst,
    input start,
    input a[32],
    input b[32],
    input h[16],
    input bf[16],
    signed input n[16],
    signed input fx[16],
    output f_out[32],
    output h_out[16],
    output bf_out[16],
    output i_out[32],
    output u_out[16],
    output fx_out[16],
    output done
) {
    float_ops u (.clk(clk), .rst(rst))
    always {
        u.start = start
        u.a = a
        u.b = b
        u.h = h
        u.bf = bf
        u.n = n
        u.fx = fx
        u.buf_rdata = 32d0
        f_out = u.f_out
        h_out = u.h_out
        bf_out = u.bf_out
        i_out = u.i_out
        u_out = u.u_out
        fx_out = u.fx_out
        done = u.done
    }
}
"#;
    let diags = check_sources(&[("float_ops.luc", src)], None);
    assert!(
        error_codes(&diags).is_empty(),
        "expected zero errors for valid float32/float16/bfloat16 HLS module, got: {diags:#?}"
    );
}

#[test]
fn hls_float_type_mismatch_and_invalid_ops_diagnostics() {
    let src = r#"
hls module bad_floats (
    float32 input f32,
    float16 input f16,
    bfloat16 input bf16,
    input n[32],
    float32 output out_f,
    output out_i[32]
) {
    // L0610: mixing float32 and integer
    out_f = f32 + n

    // L0610: mixing float32 and float16
    out_f = f32 + f16

    // L0610: mixing float16 and bfloat16
    float16 var h = f16 + bf16

    // L0610: assigning float to integer without cast
    out_i = f32

    // L0610: assigning integer to float without cast
    out_f = n

    // L0610: float used directly as if condition
    if (f32) {
        out_f = 1.0
    }

    // L0611: bitwise operator on float
    out_f = f32 & 32hffff0000

    // L0611: shift operator on float
    out_f = f32 << 1

    // L0611: bitwise invert on float
    out_f = ~f32

    // L0611: $sqrt on integer
    out_i = $sqrt(n)

    // L0611: $to_int on integer
    out_i = $to_int(n)
}
"#;
    let diags = check_sources(&[("bad_floats.luc", src)], None);
    let l0610_count = diags
        .iter()
        .filter(|d| d.code == codes::HLS_FLOAT_TYPE_MISMATCH)
        .count();
    let l0611_count = diags
        .iter()
        .filter(|d| d.code == codes::HLS_INVALID_FLOAT_OP)
        .count();
    assert!(
        l0610_count >= 6,
        "expected at least 6 L0610 diagnostics, got {l0610_count}: {diags:#?}"
    );
    assert!(
        l0611_count >= 4,
        "expected at least 4 L0611 diagnostics, got {l0611_count}: {diags:#?}"
    );
}

#[test]
fn rejects_hls_float_builtins_and_real_literals_in_rtl_globals_and_consts() {
    let rtl_src = r#"
global BadGlobal {
    const BAD_REAL = 3.14
}

module rtl_bad (
    input x[8],
    output y[32],
    output z[16]
) {
    always {
        y = $to_float(x)
        z = $fixed_point(-2.5, 16, 4) + $fixed_point(1.0 + 1.5, 16, 4)
    }
}

hls module hls_bad_const (
    float32 output out_f
) {
    const PI = 3.14
    out_f = 1.0
}
"#;
    let diags = check_sources(&[("rtl_bad.luc", rtl_src)], None);
    let codes = error_codes(&diags);
    // BAD_REAL (L0202), $to_float in RTL (L0611), const PI = 3.14 in HLS (L0202)
    assert!(
        codes.contains(&codes::HLS_INVALID_FLOAT_OP),
        "expected L0611 for $to_float in RTL: {diags:#?}"
    );
    let l0202_count = diags.iter().filter(|d| d.code == "L0202").count();
    assert!(
        l0202_count >= 2,
        "expected L0202 for non-HLS real constants in global and const, got {diags:#?}"
    );
}

#[test]
fn validates_float_arrays_structs_real_domain_holes_and_fixed_calls() {
    let valid_src = r#"
global Geo {
    struct vec2 {
        float32 x,
        float16 y
    }
}

hls pipeline fixed_callee (
    signed fixed<8, 8> input v,
    signed fixed<8, 8> output r
) {
    r = v
}

hls module valid_aggregates (
    input idx[1],
    float32 output out_f
) {
    struct local_pair {
        float32 a,
        bfloat16 b
    }
    fixed_callee fc
    float32 var mat[2][2] = {{1.0, 2.0}, {3.0, 4.0}}
    float32 mem lut[2] = {1.5, -2.5}
    var g<Geo.vec2> = <Geo.vec2>(.x(1.0), .y(0.5))
    var lp<local_pair> = <local_pair>(.a(2.0), .b(1.25))
    signed fixed<8, 8> var fx
    fx = fc(1.5)
    mat[idx][1] = mat[0][idx] + lut[idx] + g.x + lp.a
    out_f = $sqrt(1.0 + 3.0) + mat[idx][1] + $to_float(g.y) + $to_float(lp.b) + $to_float(fx)
}
"#;
    let valid_diags = check_sources(&[("valid_aggregates.luc", valid_src)], None);
    assert!(
        error_codes(&valid_diags).is_empty(),
        "expected zero errors for valid float arrays/structs/fixed calls, got: {valid_diags:#?}"
    );

    let invalid_src = r#"
hls module invalid_holes (
    float32 input f,
    input n[8],
    float32 output out_f,
    output out_n[8]
) {
    struct vec2 {
        float32 x,
        float32 y
    }
    float32 var arr4[4]
    float32 var arr8[8]
    mem int_mem[2][8] = {1.5, 2.5}
    var v<vec2>

    // Array vs scalar / mismatched array lengths
    out_f = arr4
    arr4 = arr8
    out_f = $to_float(arr4)

    // Zero-width $to_fixed
    out_n = $to_fixed(f, 0, 0)

    // Real literal mixed with int, assigned to int mem, concat/dup/non-float builtin, loop bounds
    out_n = n + 1.5
    int_mem[0] = 1.5
    out_n = c{1.5}
    out_n = 2x{f}
    out_n = $signed(1.5)
    v.x = 42
    for (1.5) {
        out_f = f
    }
    repeat (1.5) {
        out_f = f
    }
}
"#;
    let bad_diags = check_sources(&[("invalid_holes.luc", invalid_src)], None);
    let count_code = |code: &str| bad_diags.iter().filter(|d| d.code == code).count();
    assert!(
        count_code("L0201") >= 3,
        "expected >= 3 L0201 dimension diagnostics (scalar=arr4, arr4=arr8, $to_float(arr4)), got: {bad_diags:#?}"
    );
    assert!(
        count_code(codes::HLS_INVALID_FIXED_TYPE) >= 1,
        "expected L0608 for $to_fixed(f, 0, 0), got: {bad_diags:#?}"
    );
    assert!(
        count_code(codes::HLS_FLOAT_TYPE_MISMATCH) >= 6,
        "expected >= 6 L0610 diagnostics (int_mem init, n+1.5, int_mem[0]=1.5, v.x=42, for/repeat 1.5), got: {bad_diags:#?}"
    );
    assert!(
        count_code(codes::HLS_INVALID_FLOAT_OP) >= 3,
        "expected >= 3 L0611 diagnostics (c{{1.5}}, 2x{{f}}, $signed(1.5)), got: {bad_diags:#?}"
    );
}
