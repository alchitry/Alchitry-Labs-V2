use lucid_syntax::{
    SyntaxElement, SyntaxKind as K,
    ast::{self, HlsKind, HlsStat, Item},
    format::format,
    parse,
};

fn valid(source: &str) -> lucid_syntax::Parse {
    let parsed = parse(source);
    assert_eq!(parsed.syntax_node().text().to_string(), source);
    assert!(
        parsed.errors().is_empty(),
        "unexpected parse errors: {:?}\n{}",
        parsed.errors(),
        parsed.debug_tree()
    );
    parsed
}

fn count(source: &str, kind: K) -> usize {
    valid(source)
        .syntax_node()
        .descendants()
        .filter(|node| node.kind() == kind)
        .count()
}

#[test]
fn parses_hls_module_gcd_with_typed_ast() {
    let source = r#"hls module gcd #(
    WIDTH = 16 : WIDTH > 0
) (
    input a_in[WIDTH],
    input b_in[WIDTH],
    output result[WIDTH]
) {
    var a[WIDTH] = a_in
    var b[WIDTH] = b_in
    while (a != b) {
        if (a > b) {
            a = a - b
        } else {
            b = b - a
        }
    }
    result = a
}
"#;
    let parsed = valid(source);
    let tree = parsed.tree();
    let mut items = tree.items();
    let Some(Item::HlsModule(hls)) = items.next() else {
        panic!("expected Item::HlsModule");
    };
    assert!(items.next().is_none());
    assert_eq!(hls.kind(), HlsKind::Module);
    assert!(!hls.is_pipeline());
    assert_eq!(hls.name().unwrap().text(), "gcd");
    assert_eq!(hls.param_list().unwrap().params().count(), 1);
    assert_eq!(hls.port_list().unwrap().ports().count(), 3);

    let stats: Vec<_> = hls.body().unwrap().stats().collect();
    assert_eq!(stats.len(), 4);
    assert!(matches!(stats[0], HlsStat::Var(_)));
    assert!(matches!(stats[1], HlsStat::Var(_)));
    let HlsStat::While(while_stat) = &stats[2] else {
        panic!("expected WhileStat");
    };
    assert!(while_stat.condition().is_some());
    assert_eq!(while_stat.block().unwrap().hls_statements().count(), 1);
    assert!(matches!(stats[3], HlsStat::Assign(_)));
}

#[test]
fn parses_hls_pipeline_with_attributes_streams_and_fixed_point() {
    let source = r#"#[backpressure]
#[pipeline(ii = 1, depth = 4)]
hls pipeline fir_filter #(
    TAPS = 8,
    INT_BITS = 8,
    FRAC_BITS = 8
) (
    signed fixed<INT_BITS, FRAC_BITS> stream input sample,
    signed fixed<INT_BITS, FRAC_BITS> mem coeffs[TAPS],
    signed fixed<INT_BITS, FRAC_BITS> stream output out
) {
    struct Complex {
        signed fixed<8, 8> re,
        signed fixed<8, 8> im
    }
    signed fixed<INT_BITS + 4, FRAC_BITS> var acc = 0.0
    signed fixed<8, 8> sig gain = 1.5
    signed fixed<8, 8> mem delay_line[TAPS]

    #[ii(1)]
    pipeline for (i, TAPS) {
        par {
            {
                var x[16] = delay_line[i]
                var c[16] = coeffs[i]
            }
            acc = acc + x * c
        }
    }
    out = acc * gain
}
"#;
    let parsed = valid(source);
    let Some(Item::HlsModule(hls)) = parsed.tree().items().next() else {
        panic!("expected Item::HlsModule");
    };
    assert_eq!(hls.kind(), HlsKind::Pipeline);
    assert!(hls.is_pipeline());
    assert_eq!(hls.name().unwrap().text(), "fir_filter");

    let attrs: Vec<_> = hls.attributes().collect();
    assert_eq!(attrs.len(), 2);
    assert_eq!(attrs[0].name().unwrap().text(), "backpressure");
    assert_eq!(attrs[0].args().count(), 0);
    assert_eq!(attrs[1].name().unwrap().text(), "pipeline");
    let attr_args: Vec<_> = attrs[1].args().collect();
    assert_eq!(attr_args.len(), 2);
    assert_eq!(attr_args[0].name().unwrap().text(), "ii");
    assert_eq!(attr_args[1].name().unwrap().text(), "depth");

    let ports: Vec<_> = hls.port_list().unwrap().ports().collect();
    assert_eq!(ports.len(), 3);
    assert!(ports[0].is_signed());
    assert!(ports[0].is_stream());
    assert!(!ports[0].is_mem());
    assert!(ports[0].fixed_type().is_some());
    assert!(ports[1].is_signed());
    assert!(!ports[1].is_stream());
    assert!(ports[1].is_mem());
    assert!(ports[1].fixed_type().is_some());
    assert!(ports[2].is_stream());

    let stats: Vec<_> = hls.body().unwrap().stats().collect();
    assert!(matches!(stats[0], HlsStat::Struct(_)));
    let HlsStat::Var(acc) = &stats[1] else {
        panic!("expected VarDec");
    };
    assert!(acc.is_signed());
    let ft = acc.fixed_type().expect("fixed type on var");
    assert!(ft.int_bits().is_some());
    assert!(ft.frac_bits().is_some());
    assert!(acc.init().is_some());

    let HlsStat::Sig(gain) = &stats[2] else {
        panic!("expected SigDec");
    };
    assert!(gain.is_signed());
    assert!(gain.fixed_type().is_some());

    let HlsStat::Mem(delay_line) = &stats[3] else {
        panic!("expected MemDec");
    };
    assert!(delay_line.is_signed());
    assert!(delay_line.fixed_type().is_some());

    let HlsStat::For(for_stat) = &stats[4] else {
        panic!("expected ForStat");
    };
    assert!(for_stat.is_pipelined());
    assert_eq!(for_stat.attributes().count(), 1);
    assert_eq!(for_stat.expressions().count(), 2);
    let body_stats: Vec<_> = for_stat.block().unwrap().hls_statements().collect();
    assert_eq!(body_stats.len(), 1);
    let HlsStat::Par(par_stat) = &body_stats[0] else {
        panic!("expected ParStat");
    };
    let par_branches: Vec<_> = par_stat.block().unwrap().hls_statements().collect();
    assert_eq!(par_branches.len(), 2);
    assert!(matches!(par_branches[0], HlsStat::Block(_)));
    assert!(matches!(par_branches[1], HlsStat::Assign(_)));
}

#[test]
fn parses_sub_hls_instances_calls_case_and_repeat() {
    let source = r#"hls module caller (
    input mode[2],
    input a[16],
    input b[16],
    output y[16]
) {
    const LIMIT = 4
    enum Mode { ADD, SUB }
    helper sub(#WIDTH(16))
    var acc[16] = 0

    for (i, LIMIT, 0, 1) {
        acc = acc + sub(a, b)
    }

    repeat (k, 2) {
        sub(a, b)
    }

    case (mode) {
        Mode.ADD:
            y = sub(acc, a)
        Mode.SUB:
            par {
                y = acc - b
                sub(b, a)
            }
        default:
            y = 0
    }
}
"#;
    let parsed = valid(source);
    assert_eq!(count(source, K::HLS_MODULE), 1);
    assert_eq!(count(source, K::MODULE_INST), 1);
    assert_eq!(count(source, K::FOR_STAT), 1);
    assert_eq!(count(source, K::REPEAT_STAT), 1);
    assert_eq!(count(source, K::CASE_STAT), 1);
    assert_eq!(count(source, K::PAR_STAT), 1);
    assert_eq!(count(source, K::CALL_EXPR), 4);
    assert_eq!(count(source, K::CALL_STAT), 2);
    assert!(
        parsed
            .syntax_node()
            .descendants()
            .all(|node| node.kind() != K::CASE_JUNK)
    );
}

#[test]
fn rtl_modules_remain_backwards_compatible_with_contextual_hls_keywords() {
    let source = r#"module pipeline #(
    DEPTH = 3 : DEPTH >= 0
) (
    input clk,
    input in,
    output out
) {
    struct Other {
        a[8]
    }
    struct Wrapper {
        fixed<Other>,
        var[4],
        mem[8]
    }
    sig hls
    sig var
    sig mem
    sig while
    sig for
    sig par
    sig stream
    sig fixed
    .clk(clk) {
        pipeline my_pipe(#DEPTH(DEPTH))
    }
    always {
        hls = in
        var = hls
        mem = var
        while = mem
        for = while
        par = for
        stream = par
        fixed = stream
        out = fixed
    }
}
"#;
    let parsed = valid(source);
    let Some(Item::Module(module)) = parsed.tree().items().next() else {
        panic!("expected standard RTL Item::Module");
    };
    assert_eq!(module.name().unwrap().text(), "pipeline");
    // No HLS contextual keyword tokens should be emitted inside a regular RTL module.
    for element in parsed.syntax_node().descendants_with_tokens() {
        if let SyntaxElement::Token(token) = element {
            assert!(
                !matches!(
                    token.kind(),
                    K::HLS_KW
                        | K::PIPELINE_KW
                        | K::VAR_KW
                        | K::MEM_KW
                        | K::WHILE_KW
                        | K::FOR_KW
                        | K::PAR_KW
                        | K::FIXED_KW
                        | K::STREAM_KW
                ),
                "unexpected HLS token {:?} ({:?}) inside RTL module",
                token.kind(),
                token.text()
            );
        }
    }
}

#[test]
fn formats_hls_module_and_pipeline_idempotently() {
    let input = "#[backpressure]\n#[pipeline(ii=1)]\nhls pipeline mac #(\nWIDTH=16,\n) (\nsigned fixed<8,8> stream input x,\nsigned fixed<8,8> mem c[4],\nsigned fixed<8,8> stream output y,\n) {\nsigned fixed<8,8> var acc=0.0\n#[ii(1)]\npipeline for(i,4){\npar{\n{\nvar t=c[i]\n}\nacc=acc+x*t\n}\n}\nwhile(acc>0){\nacc=acc-1\n}\ny=sub(acc,x)\n}\n";
    valid(input);

    let formatted = format(input);
    let expected = "#[backpressure]\n#[pipeline(ii = 1)]\nhls pipeline mac #(\n    WIDTH = 16,\n) (\n    signed fixed<8, 8> stream input x,\n    signed fixed<8, 8> mem c[4],\n    signed fixed<8, 8> stream output y,\n) {\n    signed fixed<8, 8> var acc = 0.0\n    #[ii(1)]\n    pipeline for(i, 4){\n        par{\n            {\n                var t = c[i]\n            }\n            acc = acc + x * t\n        }\n    }\n    while(acc > 0){\n        acc = acc - 1\n    }\n    y = sub(acc, x)\n}\n";
    assert_eq!(formatted, expected);
    assert_eq!(format(&formatted), formatted);
}

#[test]
fn hls_error_recovery_and_prefix_truncations_are_lossless() {
    let bad_sources = [
        "hls foo () {}\n",
        "#[backpressure]\nglobal not_hls {}\n",
        "hls module broken (input a[8]) {\n    #[ii(1)]\n    var x = 1\n    var y = 2\n}\n",
        "hls module unclosed (input a[8]) {\n    while (a > 0) {\n        a = a - 1\n",
    ];
    for source in bad_sources {
        let parsed = parse(source);
        assert_eq!(parsed.syntax_node().text().to_string(), source);
        assert!(
            !parsed.errors().is_empty(),
            "expected error for malformed HLS source:\n{source}"
        );
    }

    let sample = r#"#[backpressure]
hls pipeline dot #(N = 8) (
    signed fixed<8, 8> mem a[N],
    output y[16]
) {
    var acc[16] = 0
    pipeline for (i, N) {
        par {
            acc = acc + a[i]
        }
    }
    y = acc
}
"#;
    for end in sample
        .char_indices()
        .map(|(offset, _)| offset)
        .chain(std::iter::once(sample.len()))
    {
        let prefix = &sample[..end];
        let parsed = parse(prefix);
        assert_eq!(parsed.syntax_node().text().to_string(), prefix);
    }
}

#[test]
fn mixed_file_with_global_hls_module_and_rtl_module_parses() {
    let source = r#"global Cfg {
    const WIDTH = 16
}

hls module gcd (
    input a[Cfg.WIDTH],
    input b[Cfg.WIDTH],
    output result[Cfg.WIDTH]
) {
    var x[Cfg.WIDTH] = a
    var y[Cfg.WIDTH] = b
    while (x != y) {
        if (x > y) x = x - y
        else y = y - x
    }
    result = x
}

module top (
    input clk,
    input rst,
    input start,
    output done,
    output result[Cfg.WIDTH]
) {
    .clk(clk), .rst(rst) {
        gcd u_gcd
    }
    always {
        u_gcd.a = 48
        u_gcd.b = 18
        u_gcd.start = start
        done = u_gcd.done
        result = u_gcd.result
    }
}
"#;
    let parsed = valid(source);
    let items: Vec<_> = parsed.tree().items().collect();
    assert_eq!(items.len(), 3);
    assert!(matches!(items[0], Item::Global(_)));
    assert!(matches!(items[1], Item::HlsModule(_)));
    assert!(matches!(items[2], Item::Module(_)));
    assert_eq!(
        ast::HlsModule::cast(items[1].syntax().clone())
            .unwrap()
            .name()
            .unwrap()
            .text(),
        "gcd"
    );
}

#[test]
fn parses_and_formats_float32_float16_and_bfloat16_qualifiers() {
    let source = r#"hls module fp_demo (
    float32 input a,
    float16 input b,
    bfloat16 input c,
    float32 mem buf[16],
    float32 output y
) {
    struct Vec3 {
        float32 x,
        float16 y,
        bfloat16 z
    }
    float32 var acc = 0.0
    float16 sig h = b
    bfloat16 mem lut[8]
    acc = a + $to_float(h) + $to_float(c)
    y = $sqrt(acc)
}
module compat (
    input float32,
    input float16,
    output bfloat16
) {
    sig x
    always {
        x = float32 ^ float16
        bfloat16 = x
    }
}
"#;
    let parsed = valid(source);
    let items: Vec<_> = parsed.tree().items().collect();
    assert_eq!(items.len(), 2);

    let Item::HlsModule(fp_mod) = &items[0] else {
        panic!("expected HlsModule");
    };
    let ports: Vec<_> = fp_mod.port_list().unwrap().ports().collect();
    assert_eq!(
        ports[0].float_type().and_then(|f| f.kind()),
        Some(ast::FloatKind::Float32)
    );
    assert_eq!(
        ports[1].float_type().and_then(|f| f.kind()),
        Some(ast::FloatKind::Float16)
    );
    assert_eq!(
        ports[2].float_type().and_then(|f| f.kind()),
        Some(ast::FloatKind::BFloat16)
    );
    assert_eq!(
        ports[3].float_type().and_then(|f| f.kind()),
        Some(ast::FloatKind::Float32)
    );
    assert_eq!(
        ports[4].float_type().and_then(|f| f.kind()),
        Some(ast::FloatKind::Float32)
    );

    // Formatting must be idempotent and preserve float qualifiers.
    let formatted_once = lucid_syntax::format::format(source);
    let formatted_twice = lucid_syntax::format::format(&formatted_once);
    assert_eq!(formatted_once, formatted_twice);
    assert!(formatted_once.contains("float32 input a"));
    assert!(formatted_once.contains("float16 input b"));
    assert!(formatted_once.contains("bfloat16 input c"));
    assert!(formatted_once.contains("float32 var acc = 0.0"));
}

#[test]
fn parses_real_subtraction_without_whitespace_scientific_notation_and_builtin_expr_args() {
    let source = r#"
hls module real_lex_parse (
    float32 input x,
    float32 output y,
    output i[8],
    output hex_ok[12]
) {
    float32 var a = 1.0-0.5
    float32 var b = x-1.5
    float32 var c = 1e-5 + 2.5e3 - .25 + 4.
    y = $sqrt(1.0 + 3.0) + a + b + c
    i = $to_int(2.0 * x, 8)
    hex_ok = 12h1e5 + $fixed_point(-2.5, 12, 4) + $fixed_point(1.0 + 1.5, 12, 4)
}
"#;
    let parsed = valid(source);
    assert!(parsed.errors().is_empty(), "{:?}", parsed.errors());
}

#[test]
fn fixed_type_arguments_allow_bitwise_and_equality_while_delimiting_angle_brackets() {
    let source = r#"
hls module fx_expr_args #(A = 8, B = 4) (
    signed fixed<A & 15, B | 4> input x,
    signed fixed<A ^ 4, A == 8 ? 8 : 4> input y,
    signed fixed<A != 0 ? 8 : 4, (A > B) ? 8 : 4> output z
) {
    z = x + y
}
"#;
    let parsed = valid(source);
    assert!(parsed.errors().is_empty(), "{:?}", parsed.errors());
}
