use std::collections::{HashMap, HashSet};

use lucid_syntax::ast;
use num_bigint::BigInt;
use num_traits::ToPrimitive;

use crate::{parameter_name, signal_name};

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

    pub fn to_sv(&self, module: &str) -> String {
        self.to_sv_with_params(module, &HashSet::new())
    }

    pub fn to_sv_with_params(&self, module: &str, params: &HashSet<String>) -> String {
        match self {
            Self::Const(value) => value.to_string(),
            Self::Param(name) => parameter_name(module, name),
            Self::Global(namespace, name) => {
                format!("lucid_globals::G_{namespace}_{name}")
            }
            Self::Add(left, right) => format!(
                "({} + {})",
                left.to_sv_with_params(module, params),
                right.to_sv_with_params(module, params)
            ),
            Self::Sub(left, right) => format!(
                "({} - {})",
                left.to_sv_with_params(module, params),
                right.to_sv_with_params(module, params)
            ),
            Self::Mul(left, right) => format!(
                "({} * {})",
                left.to_sv_with_params(module, params),
                right.to_sv_with_params(module, params)
            ),
            Self::Max(left, right) => format!(
                "(({}) > ({}) ? ({}) : ({}))",
                left.to_sv_with_params(module, params),
                right.to_sv_with_params(module, params),
                left.to_sv_with_params(module, params),
                right.to_sv_with_params(module, params)
            ),
            Self::Clog2(value) => format!("$clog2({})", value.to_sv_with_params(module, params)),
            Self::Pow(base, exponent) => {
                format!(
                    "({} ** {})",
                    base.to_sv_with_params(module, params),
                    exponent.to_sv_with_params(module, params)
                )
            }
            Self::CDiv(numerator, denominator) => format!(
                "(({} + {} - 1) / {})",
                numerator.to_sv_with_params(module, params),
                denominator.to_sv_with_params(module, params),
                denominator.to_sv_with_params(module, params)
            ),
            Self::BitsOf(name) => {
                let value = if params.contains(name) {
                    parameter_name(module, name)
                } else {
                    signal_name(std::slice::from_ref(name))
                };
                format!("$bits({value})")
            }
        }
    }
}

fn parse_number(text: &str) -> Option<u64> {
    let compact = text.replace('_', "");
    let (radix, digits) = if let Some((_, digits)) = compact.split_once('h') {
        (16, digits)
    } else if let Some((_, digits)) = compact.split_once('b') {
        (2, digits)
    } else if let Some((_, digits)) = compact.split_once('d') {
        (10, digits)
    } else {
        (10, compact.as_str())
    };
    BigInt::parse_bytes(digits.as_bytes(), radix)?.to_u64()
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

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
        assert_eq!(expression.to_sv("counter"), "(_MP_counter_WIDTH + 1)");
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
        let parameters = HashSet::from(["WIDTH".to_owned()]);
        assert_eq!(
            WExpr::from_expr(&sizes[0])
                .unwrap()
                .to_sv_with_params("widths", &parameters),
            "$bits(data)"
        );
        assert_eq!(
            WExpr::from_expr(&sizes[1])
                .unwrap()
                .to_sv_with_params("widths", &parameters),
            "$bits(_MP_widths_WIDTH)"
        );
    }
}
