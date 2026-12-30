use std::{
    fs,
    path::{Path, PathBuf},
};

use lucid_syntax::{
    SyntaxKind,
    ast::{
        AlwaysStat, AstNode, BinExpr, BinOp, CaseStat, Connection, Expr, GlobalStat, Item, Module,
        PrefixExpr, PrefixOp, Stat,
    },
    parse,
};

fn module_from(source: &str) -> Module {
    let parsed = parse(source);
    parsed
        .tree()
        .items()
        .find_map(|item| match item {
            Item::Module(module) => Some(module),
            Item::Global(_) | Item::HlsModule(_) => None,
        })
        .expect("module fixture should contain a module")
}

fn param_expr(module: &Module, name: &str) -> Expr {
    module
        .param_list()
        .unwrap()
        .params()
        .find(|param| {
            param
                .name()
                .is_some_and(|param_name| param_name.text() == name)
        })
        .and_then(|param| param.default())
        .and_then(|default| default.expr())
        .unwrap()
}

#[test]
fn module_header_and_sig_dec_accessors() {
    let source = include_str!("../test_data/parser/ok/statements.luc");
    let parsed = parse(source);
    assert!(parsed.errors().is_empty());

    let module = module_from(source);
    assert_eq!(module.name().unwrap().text(), "statements");
    assert_eq!(module.port_list().unwrap().ports().count(), 0);

    let body = module.body().unwrap();
    let signed_signal = body
        .stats()
        .find_map(|stat| match stat {
            Stat::Sig(signal)
                if signal
                    .name()
                    .is_some_and(|name| name.text() == "signedData") =>
            {
                Some(signal)
            }
            _ => None,
        })
        .unwrap();
    assert!(signed_signal.is_signed());
    assert!(signed_signal.width().is_some());
    assert!(signed_signal.init().is_some());
}

#[test]
fn repeat_stat_accessors() {
    let source = include_str!("../test_data/parser/ok/statements.luc");
    let module = module_from(source);
    let always = module
        .body()
        .unwrap()
        .stats()
        .find_map(|stat| match stat {
            Stat::Always(always) => Some(always),
            _ => None,
        })
        .unwrap();
    let repeat = always
        .block()
        .unwrap()
        .statements()
        .find_map(|stat| match stat {
            AlwaysStat::Repeat(repeat) => Some(repeat),
            _ => None,
        })
        .unwrap();
    assert_eq!(repeat.expressions().count(), 2);
    assert!(repeat.block().is_some());
}

#[test]
fn case_stat_and_case_junk_accessors() {
    let source = include_str!("../test_data/parser/ok/statements.luc");
    let module = module_from(source);
    let always = module
        .body()
        .unwrap()
        .stats()
        .find_map(|stat| match stat {
            Stat::Always(always) => Some(always),
            _ => None,
        })
        .unwrap();
    let block = always.block().unwrap();
    let mut cases = block.statements().filter_map(|stat| match stat {
        AlwaysStat::Case(case) => Some(case),
        _ => None,
    });

    let case = cases.next().unwrap();
    assert!(case.expr().is_some());
    assert_eq!(case.elements().count(), 2);
    assert!(!case.elements().next().unwrap().is_default());
    assert!(case.elements().next().unwrap().expr().is_some());
    assert!(case.elements().nth(1).unwrap().is_default());
    assert!(
        case.elements()
            .next()
            .unwrap()
            .block()
            .unwrap()
            .statements()
            .next()
            .is_some()
    );

    let case_with_junk = cases.next().unwrap();
    let first_element = case_with_junk.elements().next().unwrap();
    assert!(first_element.block().unwrap().junk().is_some());
}

#[test]
fn assignment_accessor_returns_the_right_hand_expression() {
    let module = module_from(
        "module m () {\n    sig target\n    always {\n        target = missing + 1\n    }\n}\n",
    );
    let always = module
        .body()
        .unwrap()
        .stats()
        .find_map(|stat| match stat {
            Stat::Always(always) => Some(always),
            _ => None,
        })
        .unwrap();
    let assignment = always
        .block()
        .unwrap()
        .statements()
        .find_map(|stat| match stat {
            AlwaysStat::Assign(assignment) => Some(assignment),
            _ => None,
        })
        .unwrap();

    assert_eq!(
        assignment.target().unwrap().name().unwrap().text(),
        "target"
    );
    assert!(
        assignment
            .value()
            .unwrap()
            .syntax()
            .text()
            .to_string()
            .contains("missing + 1")
    );
}

#[test]
fn prefix_and_binary_precedence_accessors() {
    let source = include_str!("../test_data/parser/ok/expressions.luc");
    let module = module_from(source);

    let Expr::Bin(negated_multiply) = param_expr(&module, "NEGATE") else {
        panic!("expected a multiplication expression");
    };
    assert_eq!(negated_multiply.op(), Some(BinOp::Multiply));
    let Expr::Prefix(negate) = negated_multiply.lhs().unwrap() else {
        panic!("expected unary negation on the left");
    };
    assert_eq!(negate.op(), Some(PrefixOp::Negate));

    let Expr::Bin(reduce_or_and) = param_expr(&module, "REDUCE_OR") else {
        panic!("expected bitwise-and expression with reduction-or lhs");
    };
    assert_eq!(reduce_or_and.op(), Some(BinOp::BitAnd));
    let Expr::Prefix(reduce_or) = reduce_or_and.lhs().unwrap() else {
        panic!("expected reduction-or prefix expression on the left");
    };
    assert_eq!(reduce_or.op(), Some(PrefixOp::ReduceOr));

    let Expr::Bin(reduce_and_or) = param_expr(&module, "REDUCE_AND") else {
        panic!("expected bitwise-or expression with reduction-and lhs");
    };
    assert_eq!(reduce_and_or.op(), Some(BinOp::BitOr));
    let Expr::Prefix(reduce_and) = reduce_and_or.lhs().unwrap() else {
        panic!("expected reduction-and prefix expression on the left");
    };
    assert_eq!(reduce_and.op(), Some(PrefixOp::ReduceAnd));
}

#[test]
fn systemverilog_operator_precedence_for_comparisons_and_bitwise() {
    let source = "\
module prec #(
    AND_EQ = a & b == c,
    OR_NE = a | b != c,
    XOR_LT = a ^ b < c,
    EQ_LT = a == b < c,
    LT_EQ_GT = a < b == c > d,
    BITWISE = a | b ^ c & d,
    REDUCE_XOR_AND = ^a & b,
    INV_REDUCE = ~&a
) () {}
";
    let parsed = parse(source);
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());
    let module = module_from(source);

    // a & b == c  =>  a & (b == c)
    let Expr::Bin(and_eq) = param_expr(&module, "AND_EQ") else {
        panic!("expected BinExpr");
    };
    assert_eq!(and_eq.op(), Some(BinOp::BitAnd));
    let Expr::Bin(eq_rhs) = and_eq.rhs().unwrap() else {
        panic!("expected equality on rhs of &");
    };
    assert_eq!(eq_rhs.op(), Some(BinOp::Equal));

    // a | b != c  =>  a | (b != c)
    let Expr::Bin(or_ne) = param_expr(&module, "OR_NE") else {
        panic!("expected BinExpr");
    };
    assert_eq!(or_ne.op(), Some(BinOp::BitOr));
    let Expr::Bin(ne_rhs) = or_ne.rhs().unwrap() else {
        panic!("expected != on rhs of |");
    };
    assert_eq!(ne_rhs.op(), Some(BinOp::NotEqual));

    // a ^ b < c  =>  a ^ (b < c)
    let Expr::Bin(xor_lt) = param_expr(&module, "XOR_LT") else {
        panic!("expected BinExpr");
    };
    assert_eq!(xor_lt.op(), Some(BinOp::BitXor));
    let Expr::Bin(lt_rhs) = xor_lt.rhs().unwrap() else {
        panic!("expected < on rhs of ^");
    };
    assert_eq!(lt_rhs.op(), Some(BinOp::LessThan));

    // a == b < c  =>  a == (b < c)
    let Expr::Bin(eq_lt) = param_expr(&module, "EQ_LT") else {
        panic!("expected BinExpr");
    };
    assert_eq!(eq_lt.op(), Some(BinOp::Equal));
    let Expr::Bin(lt_rhs) = eq_lt.rhs().unwrap() else {
        panic!("expected < on rhs of ==");
    };
    assert_eq!(lt_rhs.op(), Some(BinOp::LessThan));

    // a < b == c > d  =>  (a < b) == (c > d)
    let Expr::Bin(lt_eq_gt) = param_expr(&module, "LT_EQ_GT") else {
        panic!("expected BinExpr");
    };
    assert_eq!(lt_eq_gt.op(), Some(BinOp::Equal));
    assert!(matches!(lt_eq_gt.lhs(), Some(Expr::Bin(ref b)) if b.op() == Some(BinOp::LessThan)));
    assert!(matches!(lt_eq_gt.rhs(), Some(Expr::Bin(ref b)) if b.op() == Some(BinOp::GreaterThan)));

    // a | b ^ c & d  =>  a | (b ^ (c & d))
    let Expr::Bin(bitwise) = param_expr(&module, "BITWISE") else {
        panic!("expected BinExpr");
    };
    assert_eq!(bitwise.op(), Some(BinOp::BitOr));
    let Expr::Bin(xor) = bitwise.rhs().unwrap() else {
        panic!("expected ^ on rhs of |");
    };
    assert_eq!(xor.op(), Some(BinOp::BitXor));
    assert!(matches!(xor.rhs(), Some(Expr::Bin(ref b)) if b.op() == Some(BinOp::BitAnd)));

    // ^a & b  =>  (^a) & b
    let Expr::Bin(rx_and) = param_expr(&module, "REDUCE_XOR_AND") else {
        panic!("expected BinExpr");
    };
    assert_eq!(rx_and.op(), Some(BinOp::BitAnd));
    assert!(
        matches!(rx_and.lhs(), Some(Expr::Prefix(ref p)) if p.op() == Some(PrefixOp::ReduceXor))
    );

    // ~&a  =>  ~(&a)
    let Expr::Prefix(inv_red) = param_expr(&module, "INV_REDUCE") else {
        panic!("expected PrefixExpr");
    };
    assert_eq!(inv_red.op(), Some(PrefixOp::Invert));
    assert!(
        matches!(inv_red.operand(), Some(Expr::Prefix(ref p)) if p.op() == Some(PrefixOp::ReduceAnd))
    );
}

#[test]
fn ternary_right_associativity_accessors() {
    let source = include_str!("../test_data/parser/ok/expressions.luc");
    let module = module_from(source);

    let Expr::Ternary(ternary) = param_expr(&module, "TERNARY") else {
        panic!("expected ternary expression");
    };
    assert!(ternary.condition().is_some());
    assert!(ternary.then_expr().is_some());
    assert!(matches!(ternary.else_expr(), Some(Expr::Ternary(_))));
}

#[test]
fn bit_selection_accessors() {
    let source = include_str!("../test_data/parser/ok/expressions.luc");
    let module = module_from(source);

    let Expr::Signal(signal) = param_expr(&module, "SELECT_PLUS") else {
        panic!("expected signal with fixed-width selection");
    };
    let selection = signal.bit_selection().unwrap();
    assert_eq!(selection.fixed_width_selectors().count(), 1);
    assert!(selection.array_indices().next().is_none());

    let Expr::Signal(indexed) = param_expr(&module, "SELECT_INDEX") else {
        panic!("expected indexed signal");
    };
    assert_eq!(indexed.bit_selection().unwrap().array_indices().count(), 2);
}

#[test]
fn dup_expr_accessors() {
    let source = include_str!("../test_data/parser/ok/expressions.luc");
    let module = module_from(source);

    let Expr::Dup(dup) = param_expr(&module, "DUP") else {
        panic!("expected duplication expression");
    };
    assert!(dup.lhs().is_some());
    assert!(dup.rhs().is_some());
}

#[test]
fn all_binary_and_prefix_operators_map_to_typed_variants() {
    let bin_cases = [
        ("*", BinOp::Multiply),
        ("/", BinOp::Divide),
        ("+", BinOp::Add),
        ("-", BinOp::Subtract),
        (">>", BinOp::ShiftRight),
        ("<<", BinOp::ShiftLeft),
        (">>>", BinOp::ShiftRightArithmetic),
        ("<<<", BinOp::ShiftLeftArithmetic),
        ("&", BinOp::BitAnd),
        ("^", BinOp::BitXor),
        ("|", BinOp::BitOr),
        ("<", BinOp::LessThan),
        (">", BinOp::GreaterThan),
        ("==", BinOp::Equal),
        ("!=", BinOp::NotEqual),
        (">=", BinOp::GreaterEqual),
        ("<=", BinOp::LessEqual),
        ("&&", BinOp::LogicalAnd),
        ("||", BinOp::LogicalOr),
    ];
    for (op_text, expected) in bin_cases {
        let source = format!("module m () {{ const X = a {op_text} b }}\n");
        let parsed = parse(&source);
        assert!(parsed.errors().is_empty(), "{source}");
        let module = module_from(&source);
        let Some(Stat::Const(const_dec)) = module.body().unwrap().stats().next() else {
            panic!("expected const dec for {op_text}");
        };
        let Expr::Bin(bin) = const_dec.value().unwrap() else {
            panic!("expected BinExpr for {op_text}");
        };
        assert_eq!(bin.op(), Some(expected), "{op_text}");
        assert_eq!(bin.lhs().unwrap().syntax().text().to_string(), "a");
        assert_eq!(bin.rhs().unwrap().syntax().text().to_string(), "b");
    }

    let prefix_cases = [
        ("~", PrefixOp::Invert),
        ("!", PrefixOp::Not),
        ("-", PrefixOp::Negate),
        ("|", PrefixOp::ReduceOr),
        ("&", PrefixOp::ReduceAnd),
        ("^", PrefixOp::ReduceXor),
    ];
    for (op_text, expected) in prefix_cases {
        let source = format!("module m () {{ const X = {op_text}a }}\n");
        let parsed = parse(&source);
        assert!(parsed.errors().is_empty(), "{source}");
        let module = module_from(&source);
        let Some(Stat::Const(const_dec)) = module.body().unwrap().stats().next() else {
            panic!("expected const dec for {op_text}");
        };
        let Expr::Prefix(prefix) = const_dec.value().unwrap() else {
            panic!("expected PrefixExpr for {op_text}");
        };
        assert_eq!(prefix.op(), Some(expected), "{op_text}");
        assert_eq!(prefix.operand().unwrap().syntax().text().to_string(), "a");
    }
}

#[test]
fn header_declaration_and_connection_accessors_cover_all_forms() {
    let source = "module m #(W = 8 : W > 0) (\n\
                  signed input data[W]<G.pixel>,\n\
                  output out,\n\
                  inout pad\n\
                  ) {\n\
                  const C = <G.pixel>(.r(8d1), .g(8d2))\n\
                  enum State { IDLE, RUN }\n\
                  struct pixel { signed r[8], g[8] }\n\
                  signed dff reg[4] (.clk(clk), .rst(), .en)\n\
                  child inst[2] (#A(1), #B(), #C, .clk(clk))\n\
                  .clk(clk), #P(2) {\n\
                      dff inner_dff\n\
                      child inner_inst\n\
                      .rst(rst) { dff nested_dff }\n\
                  }\n\
                  }\n";
    let parsed = parse(source);
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());
    let module = module_from(source);

    let param = module.param_list().unwrap().params().next().unwrap();
    assert_eq!(param.name().unwrap().text(), "W");
    assert!(param.default().unwrap().expr().is_some());
    assert!(param.constraint().unwrap().expr().is_some());

    let ports: Vec<_> = module.port_list().unwrap().ports().collect();
    assert_eq!(ports.len(), 3);
    assert!(ports[0].is_signed());
    assert_eq!(
        ports[0].direction().unwrap().token().unwrap().kind(),
        SyntaxKind::INPUT_KW
    );
    assert_eq!(ports[0].name().unwrap().text(), "data");
    let width = ports[0].width().unwrap();
    assert_eq!(width.array_sizes().count(), 1);
    assert!(width.array_sizes().next().unwrap().expr().is_some());
    let struct_ty = width.struct_type().unwrap();
    let struct_names: Vec<_> = struct_ty.names().map(|name| name.text()).collect();
    assert_eq!(struct_names, vec!["G", "pixel"]);
    assert_eq!(
        ports[1].direction().unwrap().token().unwrap().kind(),
        SyntaxKind::OUTPUT_KW
    );
    assert_eq!(
        ports[2].direction().unwrap().token().unwrap().kind(),
        SyntaxKind::INOUT_KW
    );

    let stats: Vec<_> = module.body().unwrap().stats().collect();
    let Stat::Const(const_dec) = &stats[0] else {
        panic!("expected ConstDec");
    };
    assert_eq!(const_dec.name().unwrap().text(), "C");
    let Expr::StructConst(struct_const) = const_dec.value().unwrap() else {
        panic!("expected StructConst");
    };
    assert_eq!(struct_const.struct_type().unwrap().names().count(), 2);
    let sc_members: Vec<_> = struct_const.members().collect();
    assert_eq!(sc_members.len(), 2);
    assert_eq!(sc_members[0].name().unwrap().text(), "r");
    assert!(sc_members[0].value().is_some());

    let Stat::Enum(enum_dec) = &stats[1] else {
        panic!("expected EnumDec");
    };
    assert_eq!(enum_dec.name().unwrap().text(), "State");
    let variants: Vec<_> = enum_dec.variants().map(|name| name.text()).collect();
    assert_eq!(variants, vec!["IDLE", "RUN"]);

    let Stat::Struct(struct_dec) = &stats[2] else {
        panic!("expected StructDec");
    };
    assert_eq!(struct_dec.name().unwrap().text(), "pixel");
    let members: Vec<_> = struct_dec.members().collect();
    assert_eq!(members.len(), 2);
    assert!(members[0].is_signed());
    assert_eq!(members[0].name().unwrap().text(), "r");
    assert!(members[0].width().is_some());
    assert!(!members[1].is_signed());

    let Stat::Dff(dff) = &stats[3] else {
        panic!("expected DffDec");
    };
    assert!(dff.is_signed());
    assert_eq!(dff.name().unwrap().text(), "reg");
    assert!(dff.width().is_some());
    let sig_cons: Vec<_> = dff
        .inst_cons()
        .unwrap()
        .connections()
        .filter_map(|conn| match conn {
            Connection::Sig(sig) => Some(sig),
            Connection::Param(_) => None,
        })
        .collect();
    assert_eq!(sig_cons.len(), 3);
    assert_eq!(sig_cons[0].name().unwrap().text(), "clk");
    assert!(sig_cons[0].has_parens());
    assert!(sig_cons[0].value().is_some());
    assert_eq!(sig_cons[1].name().unwrap().text(), "rst");
    assert!(sig_cons[1].has_parens());
    assert!(sig_cons[1].value().is_none());
    assert_eq!(sig_cons[2].name().unwrap().text(), "en");
    assert!(!sig_cons[2].has_parens());
    assert!(sig_cons[2].value().is_none());

    let Stat::ModuleInst(inst) = &stats[4] else {
        panic!("expected ModuleInst");
    };
    assert_eq!(inst.module_name().unwrap().text(), "child");
    assert_eq!(inst.name().unwrap().text(), "inst");
    assert_eq!(inst.array_sizes().count(), 1);
    let param_cons: Vec<_> = inst
        .inst_cons()
        .unwrap()
        .connections()
        .filter_map(|conn| match conn {
            Connection::Param(param) => Some(param),
            Connection::Sig(_) => None,
        })
        .collect();
    assert_eq!(param_cons.len(), 3);
    assert_eq!(param_cons[0].name().unwrap().text(), "A");
    assert!(param_cons[0].has_parens());
    assert!(param_cons[0].value().is_some());
    assert_eq!(param_cons[1].name().unwrap().text(), "B");
    assert!(param_cons[1].has_parens());
    assert!(param_cons[1].value().is_none());
    assert_eq!(param_cons[2].name().unwrap().text(), "C");
    assert!(!param_cons[2].has_parens());
    assert!(param_cons[2].value().is_none());

    let Stat::AssignBlock(assign_block) = &stats[5] else {
        panic!("expected AssignBlock");
    };
    assert_eq!(assign_block.con_list().unwrap().connections().count(), 2);
    assert_eq!(assign_block.dff_declarations().count(), 1);
    assert_eq!(assign_block.module_instances().count(), 1);
    assert_eq!(assign_block.nested_blocks().count(), 1);
}

#[test]
fn always_statement_and_expression_node_accessors_cover_remaining_types() {
    let source = "module m (input a[8], input b, output o) {\n\
                  const LIT = 8hFF\n\
                  const GRP = (a)\n\
                  const CAT = c{a, b}\n\
                  const ARR = {a, b}\n\
                  const RNG = a[7:0]\n\
                  const FIX = a[4-:2]\n\
                  const IDX = a[1]\n\
                  const PATH = top.mid.leaf\n\
                  const TERN = b ? a : o\n\
                  always {\n\
                      if (b) {\n\
                          o = 1\n\
                      } else if (a[0]) {\n\
                          o = 0\n\
                      } else {\n\
                          $display(a, b)\n\
                      }\n\
                  }\n\
                  }\n";
    let parsed = parse(source);
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());
    let module = module_from(source);

    let const_expr = |name: &str| {
        module
            .body()
            .unwrap()
            .stats()
            .find_map(|stat| match stat {
                Stat::Const(c) if c.name().is_some_and(|n| n.text() == name) => c.value(),
                _ => None,
            })
            .unwrap()
    };

    let Expr::Literal(lit) = const_expr("LIT") else {
        panic!("expected Literal");
    };
    assert_eq!(lit.token().unwrap().text(), "8hFF");

    let Expr::Group(group) = const_expr("GRP") else {
        panic!("expected GroupExpr");
    };
    assert!(group.expr().is_some());

    let Expr::Concat(concat) = const_expr("CAT") else {
        panic!("expected ConcatExpr");
    };
    assert_eq!(concat.elements().count(), 2);

    let Expr::Array(array) = const_expr("ARR") else {
        panic!("expected ArrayExpr");
    };
    assert_eq!(array.elements().count(), 2);

    let Expr::Signal(rng) = const_expr("RNG") else {
        panic!("expected Signal");
    };
    let const_sel = rng
        .bit_selection()
        .unwrap()
        .const_selectors()
        .next()
        .unwrap();
    assert_eq!(const_sel.exprs().count(), 2);

    let Expr::Signal(fix) = const_expr("FIX") else {
        panic!("expected Signal");
    };
    let fix_sel = fix
        .bit_selection()
        .unwrap()
        .fixed_width_selectors()
        .next()
        .unwrap();
    assert_eq!(fix_sel.exprs().count(), 2);
    assert_eq!(fix_sel.direction().unwrap().kind(), SyntaxKind::MINUS);

    let Expr::Signal(idx) = const_expr("IDX") else {
        panic!("expected Signal");
    };
    assert!(
        idx.bit_selection()
            .unwrap()
            .array_indices()
            .next()
            .unwrap()
            .expr()
            .is_some()
    );

    let Expr::Signal(path) = const_expr("PATH") else {
        panic!("expected Signal");
    };
    let names: Vec<_> = path.names().map(|name| name.text()).collect();
    assert_eq!(names, vec!["top", "mid", "leaf"]);

    let Expr::Ternary(tern) = const_expr("TERN") else {
        panic!("expected TernaryExpr");
    };
    assert!(tern.condition().is_some());
    assert!(tern.then_expr().is_some());
    assert!(tern.else_expr().is_some());

    let always = module
        .body()
        .unwrap()
        .stats()
        .find_map(|stat| match stat {
            Stat::Always(always) => Some(always),
            _ => None,
        })
        .unwrap();
    let AlwaysStat::If(if_stat) = always.block().unwrap().statements().next().unwrap() else {
        panic!("expected IfStat");
    };
    assert!(if_stat.condition().is_some());
    assert!(if_stat.then_block().is_some());
    let else_if_branch = if_stat.else_stat().unwrap();
    assert!(else_if_branch.if_stat().is_none());
    assert!(else_if_branch.block().is_some());
    let AlwaysStat::If(nested_if) = else_if_branch.block().unwrap().statements().next().unwrap()
    else {
        panic!("expected nested IfStat inside else block");
    };
    let final_else = nested_if.else_stat().unwrap();
    let AlwaysStat::Function(func_stat) = final_else.block().unwrap().statements().next().unwrap()
    else {
        panic!("expected FunctionStat");
    };
    let call = func_stat.call().unwrap();
    assert_eq!(call.function_id().unwrap().text(), "$display");
    assert_eq!(call.args().count(), 2);
}

#[test]
fn global_accessors_expose_declarations() {
    let parsed = parse(include_str!("../test_data/parser/ok/global_header.luc"));
    let Some(Item::Global(global)) = parsed.tree().items().next() else {
        panic!("expected a global item");
    };
    assert_eq!(global.name().unwrap().text(), "Pins");
    let declarations: Vec<GlobalStat> = global.stats().collect();
    assert_eq!(declarations.len(), 2);
    assert!(parsed.errors().is_empty());
}

#[test]
fn every_corpus_cst_node_has_a_typed_wrapper() {
    let cast_kinds: &[fn(SyntaxKind) -> bool] = &[
        lucid_syntax::ast::SourceFile::can_cast,
        lucid_syntax::ast::Global::can_cast,
        Module::can_cast,
        lucid_syntax::ast::ParamList::can_cast,
        lucid_syntax::ast::ParamDec::can_cast,
        lucid_syntax::ast::ParamDefault::can_cast,
        lucid_syntax::ast::ParamConstraint::can_cast,
        lucid_syntax::ast::PortList::can_cast,
        lucid_syntax::ast::PortDec::can_cast,
        lucid_syntax::ast::PortDirection::can_cast,
        lucid_syntax::ast::SignalWidth::can_cast,
        lucid_syntax::ast::ArraySize::can_cast,
        lucid_syntax::ast::StructType::can_cast,
        lucid_syntax::ast::StructConst::can_cast,
        lucid_syntax::ast::StructMemberConst::can_cast,
        lucid_syntax::ast::Attribute::can_cast,
        lucid_syntax::ast::ModuleBody::can_cast,
        lucid_syntax::ast::ConstDec::can_cast,
        lucid_syntax::ast::SigDec::can_cast,
        lucid_syntax::ast::DffDec::can_cast,
        lucid_syntax::ast::EnumDec::can_cast,
        lucid_syntax::ast::ModuleInst::can_cast,
        lucid_syntax::ast::InstCons::can_cast,
        lucid_syntax::ast::ConList::can_cast,
        lucid_syntax::ast::SigCon::can_cast,
        lucid_syntax::ast::ParamCon::can_cast,
        lucid_syntax::ast::AssignBlock::can_cast,
        lucid_syntax::ast::StructDec::can_cast,
        lucid_syntax::ast::StructMember::can_cast,
        lucid_syntax::ast::AlwaysBlock::can_cast,
        lucid_syntax::ast::Block::can_cast,
        lucid_syntax::ast::AssignStat::can_cast,
        CaseStat::can_cast,
        lucid_syntax::ast::CaseElem::can_cast,
        lucid_syntax::ast::CaseBlock::can_cast,
        lucid_syntax::ast::CaseJunk::can_cast,
        lucid_syntax::ast::IfStat::can_cast,
        lucid_syntax::ast::ElseStat::can_cast,
        lucid_syntax::ast::RepeatStat::can_cast,
        lucid_syntax::ast::FunctionStat::can_cast,
        lucid_syntax::ast::Signal::can_cast,
        lucid_syntax::ast::BitSelection::can_cast,
        lucid_syntax::ast::ArrayIndex::can_cast,
        lucid_syntax::ast::BitSelectorConst::can_cast,
        lucid_syntax::ast::BitSelectorFixWidth::can_cast,
        lucid_syntax::ast::Name::can_cast,
        lucid_syntax::ast::FunctionCall::can_cast,
        lucid_syntax::ast::Literal::can_cast,
        lucid_syntax::ast::GroupExpr::can_cast,
        lucid_syntax::ast::ConcatExpr::can_cast,
        lucid_syntax::ast::DupExpr::can_cast,
        lucid_syntax::ast::ArrayExpr::can_cast,
        lucid_syntax::ast::HlsModule::can_cast,
        lucid_syntax::ast::HlsBody::can_cast,
        lucid_syntax::ast::Attribute::can_cast,
        lucid_syntax::ast::AttrArg::can_cast,
        lucid_syntax::ast::FixedType::can_cast,
        lucid_syntax::ast::FloatType::can_cast,
        lucid_syntax::ast::VarDec::can_cast,
        lucid_syntax::ast::MemDec::can_cast,
        lucid_syntax::ast::WhileStat::can_cast,
        lucid_syntax::ast::ForStat::can_cast,
        lucid_syntax::ast::ParStat::can_cast,
        lucid_syntax::ast::CallExpr::can_cast,
        lucid_syntax::ast::CallStat::can_cast,
        PrefixExpr::can_cast,
        BinExpr::can_cast,
        lucid_syntax::ast::TernaryExpr::can_cast,
        lucid_syntax::ast::ErrorNode::can_cast,
    ];
    for file in corpus_directories()
        .into_iter()
        .flat_map(|directory| luc_files(&directory))
    {
        let source = fs::read_to_string(&file).unwrap();
        let parsed = parse(&source);
        for node in parsed.syntax_node().descendants() {
            assert!(
                cast_kinds.iter().any(|can_cast| can_cast(node.kind())),
                "untyped node {:?} in {}",
                node.kind(),
                file.display()
            );
        }
    }
}

#[test]
fn node_ranges_exclude_leading_trivia() {
    let source = "module m (\n    input a // in\n) {\n    sig b = a  &  /* c */ a\n}\n";
    let parsed = parse(source);
    let sig = parsed
        .syntax_node()
        .descendants()
        .find(|node| node.kind() == SyntaxKind::SIG_DEC)
        .unwrap();
    assert!(sig.text().to_string().starts_with("sig b"));

    for path in corpus_directories()
        .into_iter()
        .flat_map(|directory| luc_files(&directory))
    {
        let text = fs::read_to_string(&path).unwrap();
        let root = parse(&text).syntax_node();
        for node in root.descendants().skip(1) {
            if let Some(token) = node.first_token() {
                assert!(
                    !token.kind().is_trivia(),
                    "{} node {:?} at {:?} starts with trivia",
                    path.display(),
                    node.kind(),
                    node.text_range()
                );
            }
        }
    }
}

#[test]
fn parses_and_formats_cdc_attributes() {
    use lucid_syntax::ast::{AttrEndpoint, TimingAttribute};
    let source = "\
#[cdc_max_delay(gwsync -> rsync[0])]
#[cdc_max_delay(grsync -> wsync[0], 5ns)]
#[false_path(in -> stage)]
module sync_demo (
    input clk,
    input in,
    output out
) {
    .clk(clk) {
        #[async_reg]
        dff stage[4]
        #[async_reg]
        dff rsync[2][5]
        dff gwsync[5]
        #[async_reg]
        pipeline sync(#DEPTH(2))
    }
    always {
        out = stage.q[0]
    }
}
";
    let parsed = parse(source);
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());
    assert_eq!(parsed.syntax_node().text().to_string(), source);

    let module = module_from(source);
    let mod_attrs: Vec<_> = module
        .attributes()
        .map(|attr| attr.parse_timing().unwrap())
        .collect();
    assert_eq!(
        mod_attrs,
        vec![
            TimingAttribute::CdcMaxDelay {
                from: AttrEndpoint {
                    name: "gwsync".into(),
                    indices: vec![],
                },
                to: AttrEndpoint {
                    name: "rsync".into(),
                    indices: vec![0],
                },
                max_ps: None,
            },
            TimingAttribute::CdcMaxDelay {
                from: AttrEndpoint {
                    name: "grsync".into(),
                    indices: vec![],
                },
                to: AttrEndpoint {
                    name: "wsync".into(),
                    indices: vec![0],
                },
                max_ps: Some(5000),
            },
            TimingAttribute::FalsePath {
                from: AttrEndpoint {
                    name: "in".into(),
                    indices: vec![],
                },
                to: AttrEndpoint {
                    name: "stage".into(),
                    indices: vec![],
                },
            },
        ]
    );

    let formatted = lucid_syntax::format::format(source);
    assert_eq!(lucid_syntax::format::format(&formatted), formatted);
}

fn corpus_directories() -> [PathBuf; 1] {
    [Path::new(env!("CARGO_MANIFEST_DIR")).join("../alchitry_library/library")]
}

fn luc_files(directory: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(luc_files(&path));
        } else if path.extension().is_some_and(|extension| extension == "luc") {
            files.push(path);
        }
    }
    files.sort();
    files
}
