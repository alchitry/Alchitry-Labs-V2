use std::collections::HashMap;

use lucid_analysis::value::BitList;
use lucid_syntax::ast;
use num_bigint::BigInt;
use num_traits::ToPrimitive;

use crate::signal_name;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WExpr {
    Const(u64),
    Param(String),
    Global(String, String),
    Add(Box<Self>, Box<Self>),
    Sub(Box<Self>, Box<Self>),
    Mul(Box<Self>, Box<Self>),
    Max(Box<Self>, Box<Self>),
    Clog2(Box<Self>),
    Pow(Box<Self>, Box<Self>),
    CDiv(Box<Self>, Box<Self>),
    BitsOf(String),
}

impl WExpr {
    pub fn from_expr(expression: &ast::Expr) -> Option<Self> {
        match expression {
            ast::Expr::Literal(literal) => {
                let token = literal.token()?;
                parse_number(token.text()).map(Self::Const)
            }
            ast::Expr::Signal(signal) => {
                let names = signal.names().map(|name| name.text()).collect::<Vec<_>>();
                match names.as_slice() {
                    [name] => Some(Self::Param(name.clone())),
                    [namespace, name] => Some(Self::Global(namespace.clone(), name.clone())),
                    _ => None,
                }
            }
            ast::Expr::Group(group) => Self::from_expr(&group.expr()?),
            ast::Expr::Bin(binary) => {
                let left = Box::new(Self::from_expr(&binary.lhs()?)?);
                let right = Box::new(Self::from_expr(&binary.rhs()?)?);
                Some(match binary.op()? {
                    ast::BinOp::Add => Self::Add(left, right),
                    ast::BinOp::Subtract => Self::Sub(left, right),
                    ast::BinOp::Multiply => Self::Mul(left, right),
                    _ => return None,
                })
            }
            ast::Expr::FunctionCall(call) => {
                let args = call.args().collect::<Vec<_>>();
                match (call.function_id()?.text(), args.as_slice()) {
                    ("$clog2", [argument]) => {
                        Some(Self::Clog2(Box::new(Self::from_expr(argument)?)))
                    }
                    ("$pow", [base, exponent]) => Some(Self::Pow(
                        Box::new(Self::from_expr(base)?),
                        Box::new(Self::from_expr(exponent)?),
                    )),
                    ("$cdiv", [numerator, denominator]) => Some(Self::CDiv(
                        Box::new(Self::from_expr(numerator)?),
                        Box::new(Self::from_expr(denominator)?),
                    )),
                    ("$width", [ast::Expr::Signal(signal)]) => {
                        let names = signal.names().map(|name| name.text()).collect::<Vec<_>>();
                        match names.as_slice() {
                            [name] => Some(Self::BitsOf(name.clone())),
                            _ => None,
                        }
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    pub fn eval(&self, params: &HashMap<String, u64>) -> Option<u64> {
        match self {
            Self::Const(value) => Some(*value),
            Self::Param(name) => params.get(name).copied(),
            Self::Global(_, _) => None,
            Self::Add(left, right) => left.eval(params)?.checked_add(right.eval(params)?),
            Self::Sub(left, right) => left.eval(params)?.checked_sub(right.eval(params)?),
            Self::Mul(left, right) => left.eval(params)?.checked_mul(right.eval(params)?),
            Self::Max(left, right) => Some(left.eval(params)?.max(right.eval(params)?)),
            Self::Clog2(value) => {
                let value = value.eval(params)?;
                Some(if value <= 1 {
                    0
                } else {
                    u64::BITS as u64 - (value - 1).leading_zeros() as u64
                })
            }
            Self::Pow(base, exponent) => base
                .eval(params)?
                .checked_pow(u32::try_from(exponent.eval(params)?).ok()?),
            Self::CDiv(numerator, denominator) => {
                let numerator = numerator.eval(params)?;
                let denominator = denominator.eval(params)?;
                (denominator != 0)
                    .then(|| numerator.checked_add(denominator - 1))
                    .flatten()
                    .map(|numerator| numerator / denominator)
            }
            Self::BitsOf(_) => None,
        }
    }

    /// Renders the width with Lucid parameters mapped to their SystemVerilog names.
    pub fn to_sv(&self, params: &HashMap<String, String>) -> String {
        self.to_sv_inner(params, None)
    }

    pub fn to_sv_with_context(
        &self,
        params: &HashMap<String, String>,
        global_namespace: Option<&str>,
    ) -> String {
        self.to_sv_inner(params, global_namespace)
    }

    fn to_sv_inner(
        &self,
        params: &HashMap<String, String>,
        global_namespace: Option<&str>,
    ) -> String {
        let render = |expression: &Self| expression.to_sv_inner(params, global_namespace);
        let name_of = |name: &String| {
            if let Some(mapped) = params.get(name) {
                mapped.clone()
            } else if let Some(namespace) = global_namespace {
                format!("G_{namespace}_{name}")
            } else {
                signal_name(std::slice::from_ref(name))
            }
        };
        match self {
            Self::Const(value) => value.to_string(),
            Self::Param(name) => name_of(name),
            Self::Global(namespace, name) => {
                format!("lucid_globals::G_{namespace}_{name}")
            }
            Self::Add(left, right) => format!("({} + {})", render(left), render(right)),
            Self::Sub(left, right) => format!("({} - {})", render(left), render(right)),
            Self::Mul(left, right) => format!("({} * {})", render(left), render(right)),
            Self::Max(left, right) => {
                let (left, right) = (render(left), render(right));
                format!("(({left}) > ({right}) ? ({left}) : ({right}))")
            }
            Self::Clog2(value) => format!("$clog2({})", render(value)),
            Self::Pow(base, exponent) => format!("({} ** {})", render(base), render(exponent)),
            Self::CDiv(numerator, denominator) => {
                let (numerator, denominator) = (render(numerator), render(denominator));
                format!("(({numerator} + {denominator} - 1) / {denominator})")
            }
            Self::BitsOf(name) => format!("$bits({})", name_of(name)),
        }
    }
}

fn parse_number(text: &str) -> Option<u64> {
    let compact = text.replace('_', "").to_ascii_lowercase();
    let (marker, prefix, digits) = if let Some((prefix, digits)) = compact.split_once('h') {
        ('h', prefix, digits)
    } else if let Some((prefix, digits)) = compact.split_once('b') {
        ('b', prefix, digits)
    } else if let Some((prefix, digits)) = compact.split_once('d') {
        ('d', prefix, digits)
    } else {
        return BigInt::parse_bytes(compact.as_bytes(), 10)?.to_u64();
    };
    let (width_str, signed) = match prefix.strip_suffix('s') {
        Some(width) => (width, true),
        None => (prefix, false),
    };
    let explicit_width = if width_str.is_empty() {
        None
    } else {
        Some(
            width_str
                .parse::<u32>()
                .ok()
                .filter(|&width| width <= 1_048_576)?,
        )
    };
    let bits = match marker {
        'h' => {
            let width = explicit_width.unwrap_or_else(|| {
                u32::try_from(digits.len().saturating_mul(4))
                    .unwrap_or(u32::MAX)
                    .max(1)
            });
            BitList::from_hex_digits(digits, width, signed)?
        }
        'b' => {
            let width = explicit_width
                .unwrap_or_else(|| u32::try_from(digits.len()).unwrap_or(u32::MAX).max(1));
            BitList::from_binary_digits(digits, width, signed)?
        }
        'd' => {
            let value = BigInt::parse_bytes(digits.as_bytes(), 10)?;
            let width = explicit_width.unwrap_or_else(|| {
                if signed {
                    BitList::minimum_signed_bits(&value)
                } else {
                    BitList::minimum_bits(&value)
                }
            });
            BitList::from_bigint(&value, width, signed)
        }
        _ => return None,
    };
    bits.to_bigint(bits.signed)?.to_u64()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use lucid_syntax::{ast, parse};

    use super::WExpr;

    #[test]
    fn symbolic_width_expressions_evaluate_and_render() {
        let expression = WExpr::Add(
            Box::new(WExpr::Param("WIDTH".to_owned())),
            Box::new(WExpr::Const(1)),
        );
        assert_eq!(
            expression.eval(&HashMap::from([("WIDTH".to_owned(), 8)])),
            Some(9)
        );
        let params = HashMap::from([("WIDTH".to_owned(), "_MP_ctr_WIDTH".to_owned())]);
        assert_eq!(expression.to_sv(&params), "(_MP_ctr_WIDTH + 1)");
    }

    #[test]
    fn width_of_signal_and_parameter_uses_their_translated_names() {
        let parsed = parse(
            "module widths #(WIDTH = 8) (input data[8]) {\n    sig signal[$width(data)]\n    sig other[$width(WIDTH)]\n}\n",
        );
        assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());
        let module = parsed
            .tree()
            .items()
            .find_map(|item| match item {
                ast::Item::Module(module) => Some(module),
                _ => None,
            })
            .unwrap();
        let sizes = module
            .body()
            .unwrap()
            .stats()
            .filter_map(|stat| match stat {
                ast::Stat::Sig(signal) => signal.width()?.array_sizes().next()?.expr(),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(sizes.len(), 2);
        let parameters = HashMap::from([("WIDTH".to_owned(), "WIDTH".to_owned())]);
        assert_eq!(
            WExpr::from_expr(&sizes[0]).unwrap().to_sv(&parameters),
            "$bits(data)"
        );
        assert_eq!(
            WExpr::from_expr(&sizes[1]).unwrap().to_sv(&parameters),
            "$bits(WIDTH)"
        );
    }

    fn parse_const_expr(expr: &str) -> ast::Expr {
        let parsed = parse(&format!("module m () {{\n    const C = {expr}\n}}\n"));
        assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());
        parsed
            .tree()
            .items()
            .find_map(|item| match item {
                ast::Item::Module(module) => Some(module),
                _ => None,
            })
            .unwrap()
            .body()
            .unwrap()
            .stats()
            .find_map(|stat| match stat {
                ast::Stat::Const(constant) => constant.value(),
                _ => None,
            })
            .unwrap()
    }

    #[test]
    fn from_expr_parses_literals_globals_groups_binary_ops_and_builtins() {
        assert_eq!(
            WExpr::from_expr(&parse_const_expr("8h10")),
            Some(WExpr::Const(16))
        );
        assert_eq!(
            WExpr::from_expr(&parse_const_expr("4b10_10")),
            Some(WExpr::Const(10))
        );
        assert_eq!(
            WExpr::from_expr(&parse_const_expr("8d12")),
            Some(WExpr::Const(12))
        );
        assert_eq!(
            WExpr::from_expr(&parse_const_expr("sd8")),
            Some(WExpr::Const(8))
        );
        assert_eq!(
            WExpr::from_expr(&parse_const_expr("4sb0010")),
            Some(WExpr::Const(2))
        );
        assert_eq!(
            WExpr::from_expr(&parse_const_expr("8shF")),
            Some(WExpr::Const(15))
        );
        assert_eq!(WExpr::from_expr(&parse_const_expr("sb1011")), None);
        assert_eq!(WExpr::from_expr(&parse_const_expr("8shFF")), None);
        assert_eq!(WExpr::from_expr(&parse_const_expr("4sd8")), None);
        assert_eq!(
            WExpr::from_expr(&parse_const_expr("Cfg.SIZE")),
            Some(WExpr::Global("Cfg".to_owned(), "SIZE".to_owned()))
        );
        assert_eq!(
            WExpr::from_expr(&parse_const_expr("((A - B) * 2)")),
            Some(WExpr::Mul(
                Box::new(WExpr::Sub(
                    Box::new(WExpr::Param("A".to_owned())),
                    Box::new(WExpr::Param("B".to_owned())),
                )),
                Box::new(WExpr::Const(2)),
            ))
        );
        assert_eq!(
            WExpr::from_expr(&parse_const_expr("$clog2(N)")),
            Some(WExpr::Clog2(Box::new(WExpr::Param("N".to_owned()))))
        );
        assert_eq!(
            WExpr::from_expr(&parse_const_expr("$pow(2, K)")),
            Some(WExpr::Pow(
                Box::new(WExpr::Const(2)),
                Box::new(WExpr::Param("K".to_owned())),
            ))
        );
        assert_eq!(
            WExpr::from_expr(&parse_const_expr("$cdiv(N, 4)")),
            Some(WExpr::CDiv(
                Box::new(WExpr::Param("N".to_owned())),
                Box::new(WExpr::Const(4)),
            ))
        );
        assert_eq!(WExpr::from_expr(&parse_const_expr("A / B")), None);
        assert_eq!(WExpr::from_expr(&parse_const_expr("A.B.C")), None);
    }

    #[test]
    fn eval_supports_all_operations_and_handles_underflow_overflow_and_div_by_zero() {
        let params = HashMap::from([("A".to_owned(), 10), ("B".to_owned(), 3)]);
        let a = || Box::new(WExpr::Param("A".to_owned()));
        let b = || Box::new(WExpr::Param("B".to_owned()));

        assert_eq!(WExpr::Sub(a(), b()).eval(&params), Some(7));
        assert_eq!(WExpr::Sub(b(), a()).eval(&params), None);
        assert_eq!(WExpr::Mul(a(), b()).eval(&params), Some(30));
        assert_eq!(
            WExpr::Mul(Box::new(WExpr::Const(u64::MAX)), Box::new(WExpr::Const(2))).eval(&params),
            None
        );
        assert_eq!(WExpr::Max(a(), b()).eval(&params), Some(10));
        assert_eq!(
            WExpr::Clog2(Box::new(WExpr::Const(0))).eval(&params),
            Some(0)
        );
        assert_eq!(
            WExpr::Clog2(Box::new(WExpr::Const(1))).eval(&params),
            Some(0)
        );
        assert_eq!(
            WExpr::Clog2(Box::new(WExpr::Const(8))).eval(&params),
            Some(3)
        );
        assert_eq!(
            WExpr::Clog2(Box::new(WExpr::Const(9))).eval(&params),
            Some(4)
        );
        assert_eq!(
            WExpr::Pow(Box::new(WExpr::Const(2)), b()).eval(&params),
            Some(8)
        );
        assert_eq!(
            WExpr::Pow(Box::new(WExpr::Const(2)), Box::new(WExpr::Const(64))).eval(&params),
            None
        );
        assert_eq!(WExpr::CDiv(a(), b()).eval(&params), Some(4));
        assert_eq!(
            WExpr::CDiv(a(), Box::new(WExpr::Const(0))).eval(&params),
            None
        );
        assert_eq!(
            WExpr::Global("G".to_owned(), "X".to_owned()).eval(&params),
            None
        );
        assert_eq!(WExpr::BitsOf("x".to_owned()).eval(&params), None);
    }

    #[test]
    fn to_sv_and_to_sv_with_context_render_all_variants() {
        let params = HashMap::from([("P".to_owned(), "_MP_u_P".to_owned())]);
        let expr = WExpr::Max(
            Box::new(WExpr::Sub(
                Box::new(WExpr::Param("P".to_owned())),
                Box::new(WExpr::Const(1)),
            )),
            Box::new(WExpr::CDiv(
                Box::new(WExpr::Pow(
                    Box::new(WExpr::Const(2)),
                    Box::new(WExpr::Clog2(Box::new(WExpr::Global(
                        "Cfg".to_owned(),
                        "N".to_owned(),
                    )))),
                )),
                Box::new(WExpr::BitsOf("LOCAL".to_owned())),
            )),
        );
        assert_eq!(
            expr.to_sv(&params),
            "(((_MP_u_P - 1)) > ((((2 ** $clog2(lucid_globals::G_Cfg_N)) + $bits(LOCAL) - 1) / $bits(LOCAL))) ? ((_MP_u_P - 1)) : ((((2 ** $clog2(lucid_globals::G_Cfg_N)) + $bits(LOCAL) - 1) / $bits(LOCAL))))"
        );
        assert_eq!(
            WExpr::Param("LOCAL".to_owned()).to_sv_with_context(&params, Some("Bus")),
            "G_Bus_LOCAL"
        );
        assert_eq!(
            WExpr::Param("P".to_owned()).to_sv_with_context(&params, Some("Bus")),
            "_MP_u_P"
        );
    }
}
