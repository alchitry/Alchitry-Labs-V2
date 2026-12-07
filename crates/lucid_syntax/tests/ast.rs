use std::{
    fs,
    path::{Path, PathBuf},
};

use lucid_syntax::{
    SyntaxKind,
    ast::{
        AstNode, BinExpr, BinOp, CaseStat, Expr, GlobalStat, Item, Module, PrefixExpr, PrefixOp,
        Stat,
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
            Item::Global(_) => None,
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
fn item_and_statement_accessors_return_typed_children() {
    let source = include_str!("../test_data/parser/ok/statements.luc");
    let parsed = parse(source);
    let module = module_from(source);
    assert_eq!(module.name().unwrap().text(), "statements");
    assert_eq!(module.port_list().unwrap().ports().count(), 0);

    let body = module.body().unwrap();
    let stats: Vec<_> = body.stats().collect();
    let signed_signal = stats
        .iter()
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

    let always = stats
        .iter()
        .find_map(|stat| match stat {
            Stat::Always(always) => Some(always),
            _ => None,
        })
        .unwrap();
    let statements: Vec<_> = always.block().unwrap().statements().collect();
    let repeat = statements
        .iter()
        .find_map(|stat| match stat {
            lucid_syntax::ast::AlwaysStat::Repeat(repeat) => Some(repeat),
            _ => None,
        })
        .unwrap();
    assert_eq!(repeat.expressions().count(), 2);

    let case = statements
        .iter()
        .find_map(|stat| match stat {
            lucid_syntax::ast::AlwaysStat::Case(case) => Some(case),
            _ => None,
        })
        .unwrap();
    assert_eq!(case.elements().count(), 2);
    assert!(case.elements().nth(1).unwrap().is_default());

    let case_with_junk = statements
        .iter()
        .filter_map(|stat| match stat {
            lucid_syntax::ast::AlwaysStat::Case(case) => Some(case),
            _ => None,
        })
        .nth(1)
        .unwrap();
    let first_element = case_with_junk.elements().next().unwrap();
    assert!(first_element.block().unwrap().junk().is_some());

    assert!(parsed.errors().is_empty());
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
            lucid_syntax::ast::AlwaysStat::Assign(assignment) => Some(assignment),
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
fn expression_accessors_report_operator_associativity_and_selectors() {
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

    let Expr::Prefix(reduce_or) = param_expr(&module, "REDUCE_OR") else {
        panic!("expected reduction-or prefix expression");
    };
    assert_eq!(reduce_or.op(), Some(PrefixOp::ReduceOr));
    let Expr::Bin(and_expr) = reduce_or.operand().unwrap() else {
        panic!("expected the reduction operand to include bitwise and");
    };
    assert_eq!(and_expr.op(), Some(BinOp::BitAnd));

    let Expr::Ternary(ternary) = param_expr(&module, "TERNARY") else {
        panic!("expected ternary expression");
    };
    assert!(matches!(ternary.else_expr(), Some(Expr::Ternary(_))));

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

    let Expr::Dup(dup) = param_expr(&module, "DUP") else {
        panic!("expected duplication expression");
    };
    assert!(dup.lhs().is_some());
    assert!(dup.rhs().is_some());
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
