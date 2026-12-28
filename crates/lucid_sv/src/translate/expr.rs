use std::collections::HashMap;

use lucid_analysis::value::{Bit, BitList, Constness, Value, Width};
use lucid_syntax::ast;
use num_bigint::BigInt;
use num_traits::ToPrimitive;

use crate::{
    names::{dff_name, instance_port_name, signal_name},
    width::WExpr,
};

use super::{
    Translator, enum_member_name, strip_dff_suffix,
    types::{
        literal_width, minimum_unsigned_width, product_width, sized_cast, symbolic_max,
        type_bit_count, width_dimension_size,
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SignalMode {
    Read,
    Write,
    /// The plain net name, used for port connections that must not be wrapped.
    Raw,
}

impl<'ctx, 'a> Translator<'ctx, 'a> {
    fn reverse_shape(&mut self, expression: &ast::Expr, value: &str) -> (String, String) {
        if let Some(info) = self.expression_info(expression) {
            match info.info.width() {
                Width::Bits(width) if width > 0 => return (width.to_string(), "1".to_owned()),
                Width::Array(count, element) => {
                    let element_width = element
                        .bit_count()
                        .map(|width| width.to_string())
                        .unwrap_or_else(|| format!("$bits({value}) / {count}"));
                    return (count.to_string(), element_width);
                }
                Width::UnknownArray(_) => {
                    let signal_dimensions = if let ast::Expr::Signal(signal) = expression {
                        let joined = signal
                            .names()
                            .map(|name| name.text())
                            .collect::<Vec<_>>()
                            .join(".");
                        let root = super::strip_dff_suffix(&joined);
                        self.state
                            .symbolic_dimensions
                            .get(&joined)
                            .or_else(|| self.state.symbolic_dimensions.get(root))
                            .cloned()
                    } else {
                        None
                    };
                    if let Some(dimensions) = signal_dimensions {
                        let count = dimensions[0].clone();
                        let element_width = if dimensions.len() == 1 {
                            "1".to_owned()
                        } else {
                            dimensions[1..].join(" * ")
                        };
                        return (count, element_width);
                    }
                }
                Width::Bits(_) | Width::UnknownBits | Width::Unknown | Width::Struct(_) => {}
            }
        }
        if let ast::Expr::Signal(signal) = expression {
            let joined = signal
                .names()
                .map(|name| name.text())
                .collect::<Vec<_>>()
                .join(".");
            let root = super::strip_dff_suffix(&joined);
            if let Some(dimensions) = self
                .state
                .symbolic_dimensions
                .get(&joined)
                .or_else(|| self.state.symbolic_dimensions.get(root))
            {
                let count = dimensions[0].clone();
                let element_width = if dimensions.len() == 1 {
                    "1".to_owned()
                } else {
                    dimensions[1..].join(" * ")
                };
                return (count, element_width);
            }
        }
        (format!("$bits({value})"), "1".to_owned())
    }

    pub(super) fn expression(&mut self, expression: &ast::Expr) -> String {
        let laid_out_struct_constant = matches!(expression, ast::Expr::StructConst(_))
            && self.expression_info(expression).is_some_and(|info| {
                matches!(info.info.value.width(), Width::Struct(id) if self.ctx.struct_layouts.contains_key(&id))
            });
        if !laid_out_struct_constant
            && !self.references_locals(expression)
            && let Some(info) = self.expression_info(expression)
            && matches!(info.info.constness, Constness::Constant | Constness::Known)
            && let Some(literal) =
                self.constant_literal_for_expr(&info.info.value, Some(expression))
        {
            return literal;
        }
        match expression {
            ast::Expr::Signal(signal) => self.signal(signal, true),
            ast::Expr::Literal(literal) => literal
                .token()
                .map(|token| {
                    if token.kind() == lucid_syntax::SyntaxKind::INT {
                        let text = token.text().replace('_', "");
                        let width = self
                            .expression_info(expression)
                            .and_then(|info| match info.info.width() {
                                Width::Bits(width) => Some(width),
                                _ => None,
                            })
                            .or_else(|| {
                                BigInt::parse_bytes(text.as_bytes(), 10)
                                    .map(|value| value.bits().max(1) as u32)
                            })
                            .unwrap_or(32);
                        format!("{width}'d{text}")
                    } else {
                        translate_literal(token.text(), token.kind())
                    }
                })
                .unwrap_or_else(|| "'x".to_owned()),
            ast::Expr::Group(group) => group
                .expr()
                .map(|value| format!("({})", self.expression(&value)))
                .unwrap_or_else(|| "'x".to_owned()),
            ast::Expr::Prefix(prefix) => {
                let operator = prefix
                    .op()
                    .map(|op| match op {
                        ast::PrefixOp::Invert => "~",
                        ast::PrefixOp::Not => "!",
                        ast::PrefixOp::Negate => "-",
                        ast::PrefixOp::ReduceOr => "|",
                        ast::PrefixOp::ReduceAnd => "&",
                        ast::PrefixOp::ReduceXor => "^",
                    })
                    .unwrap_or("");
                let operand = prefix
                    .expr()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "'x".to_owned());
                let result = format!("{operator}({operand})");
                match prefix.op() {
                    Some(ast::PrefixOp::Invert) => self.cast_to_lucid_width(expression, &result),
                    Some(ast::PrefixOp::Negate) => {
                        let result = self.cast_to_lucid_width(expression, &result);
                        format!("$signed({result})")
                    }
                    _ => result,
                }
            }
            ast::Expr::Bin(binary) => {
                let left = binary
                    .lhs()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "'x".to_owned());
                let right = binary
                    .rhs()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "'x".to_owned());
                let operator = binary
                    .op()
                    .map(|op| match op {
                        ast::BinOp::Multiply => "*",
                        ast::BinOp::Divide => "/",
                        ast::BinOp::Add => "+",
                        ast::BinOp::Subtract => "-",
                        ast::BinOp::ShiftRight => ">>",
                        ast::BinOp::ShiftLeft => "<<",
                        ast::BinOp::ShiftRightArithmetic => ">>>",
                        ast::BinOp::ShiftLeftArithmetic => "<<<",
                        ast::BinOp::BitAnd => "&",
                        ast::BinOp::BitXor => "^",
                        ast::BinOp::BitOr => "|",
                        ast::BinOp::LessThan => "<",
                        ast::BinOp::GreaterThan => ">",
                        ast::BinOp::Equal => "==",
                        ast::BinOp::NotEqual => "!=",
                        ast::BinOp::GreaterEqual => ">=",
                        ast::BinOp::LessEqual => "<=",
                        ast::BinOp::LogicalAnd => "&&",
                        ast::BinOp::LogicalOr => "||",
                    })
                    .unwrap_or("+");
                let result = format!("({left} {operator} {right})");
                if matches!(
                    binary.op(),
                    Some(
                        ast::BinOp::Multiply
                            | ast::BinOp::Divide
                            | ast::BinOp::Add
                            | ast::BinOp::Subtract
                            | ast::BinOp::ShiftRight
                            | ast::BinOp::ShiftLeft
                            | ast::BinOp::ShiftRightArithmetic
                            | ast::BinOp::ShiftLeftArithmetic
                    )
                ) {
                    self.cast_to_lucid_width(expression, &result)
                } else {
                    result
                }
            }
            ast::Expr::Ternary(ternary) => {
                let condition = ternary
                    .condition()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "1'bx".to_owned());
                let then_expr = ternary.then_expr();
                let else_expr = ternary.else_expr();
                let then_signed = then_expr
                    .as_ref()
                    .is_some_and(|value| self.expression_signed(value));
                let else_signed = else_expr
                    .as_ref()
                    .is_some_and(|value| self.expression_signed(value));
                let mut then_value = then_expr
                    .as_ref()
                    .map(|value| self.expression(value))
                    .unwrap_or_else(|| "'x".to_owned());
                let mut else_value = else_expr
                    .as_ref()
                    .map(|value| self.expression(value))
                    .unwrap_or_else(|| "'x".to_owned());
                if then_signed != else_signed {
                    if then_signed {
                        then_value = format!("$unsigned({then_value})");
                    } else {
                        else_value = format!("$unsigned({else_value})");
                    }
                } else if then_signed && let Some(width) = self.expression_width(expression) {
                    let then_width = then_expr
                        .as_ref()
                        .and_then(|value| self.expression_width(value));
                    let else_width = else_expr
                        .as_ref()
                        .and_then(|value| self.expression_width(value));
                    if then_width.as_deref() != Some(width.as_str()) {
                        then_value = self.cast_to_lucid_width(expression, &then_value);
                    }
                    if else_width.as_deref() != Some(width.as_str()) {
                        else_value = self.cast_to_lucid_width(expression, &else_value);
                    }
                }
                format!("({condition} ? {then_value} : {else_value})")
            }
            ast::Expr::Concat(concat) => {
                let elements = concat
                    .elements()
                    .map(|value| self.expression(&value))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{{{elements}}}")
            }
            ast::Expr::Dup(dup) => {
                let count = dup
                    .lhs()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "1".to_owned());
                let value = dup
                    .rhs()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "'x".to_owned());
                format!("{{{count}{{{value}}}}}")
            }
            ast::Expr::Array(array) => {
                // Lucid resizes elements to the merged element width before packing them.
                let element_width =
                    self.expression_info(expression)
                        .and_then(|info| match info.info.width() {
                            Width::Array(_, element) => match *element {
                                Width::Bits(bits) => Some(bits),
                                _ => None,
                            },
                            _ => None,
                        });
                let elements = array
                    .elements()
                    .map(|value| {
                        let translated = self.expression(&value);
                        match element_width {
                            Some(width)
                                if self.expression_info(&value).map(|info| info.info.width())
                                    != Some(Width::Bits(width)) =>
                            {
                                format!("{width}'({translated})")
                            }
                            _ => translated,
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{{{elements}}}")
            }
            ast::Expr::FunctionCall(call) => {
                let result = self.function(call);
                if matches!(
                    call.function_id().as_ref().map(|name| name.text()),
                    Some("$clog2" | "$width")
                ) {
                    let sized = self.cast_to_lucid_width(expression, &result);
                    format!("$unsigned({sized})")
                } else {
                    result
                }
            }
            ast::Expr::StructConst(struct_const) => {
                let values = struct_const
                    .members()
                    .filter_map(|member| Some((member.name()?.text(), member.value()?)))
                    .collect::<HashMap<_, _>>();
                let structure = self.expression_info(expression).and_then(|info| {
                    match info.info.value.width() {
                        Width::Struct(id) => self.ctx.struct_layouts.get(&id).cloned(),
                        _ => None,
                    }
                });
                if let Some(structure) = structure {
                    let values = structure
                        .members
                        .iter()
                        .map(|member| {
                            let member_bits =
                                type_bit_count(&member.width, &self.ctx.struct_layouts);
                            values
                                .get(&member.name)
                                .map(|value| {
                                    let translated = self.expression(value);
                                    match member_bits {
                                        Some(bits) => sized_cast(&bits.to_string(), &translated),
                                        None => translated,
                                    }
                                })
                                .unwrap_or_else(|| {
                                    member_bits
                                        .map(|width| format!("{width}'('x)"))
                                        .unwrap_or_else(|| "'x".to_owned())
                                })
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("{{{values}}}")
                } else {
                    let members = struct_const
                        .members()
                        .filter_map(|member| {
                            Some(format!(
                                "{}: {}",
                                crate::names::legal_name(member.name()?.text()),
                                self.expression(&member.value()?)
                            ))
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("'{{{members}}}")
                }
            }
        }
    }

    fn function(&mut self, call: &ast::FunctionCall) -> String {
        let name = call
            .function_id()
            .map(|id| id.text().to_owned())
            .unwrap_or_else(|| "$unknown".to_owned());
        let args = call
            .args()
            .map(|value| self.expression(&value))
            .collect::<Vec<_>>();
        match (name.as_str(), args.as_slice()) {
            ("$is_sim", []) => if self.ctx.options.simulation {
                "1'b1"
            } else {
                "1'b0"
            }
            .to_owned(),
            ("$reverse", [value]) => {
                let argument = call
                    .args()
                    .next()
                    .expect("$reverse has one argument after semantic validation");
                let (count, element_width) = self.reverse_shape(&argument, value);
                let key = (count, element_width);
                let helper = if let Some(helper) = self.state.reverse_functions.get(&key) {
                    helper.clone()
                } else {
                    let helper = format!("_R_reverse_{}", self.state.reverse_functions.len());
                    self.state
                        .reverse_functions
                        .insert(key.clone(), helper.clone());
                    helper
                };
                format!("{helper}({value})")
            }
            ("$resize", [value, width]) => {
                let width = call
                    .args()
                    .nth(1)
                    .and_then(|width| WExpr::from_expr(&width))
                    .map(|width| {
                        width.to_sv_with_context(
                            &self.state.param_map,
                            self.state.current_global.as_deref(),
                        )
                    })
                    .unwrap_or_else(|| width.clone());
                sized_cast(&width, value)
            }
            ("$width", [value]) => call
                .args()
                .next()
                .and_then(|expression| {
                    self.enum_width(&expression)
                        .map(|width| width.to_string())
                        .or_else(|| self.known_dimension_size(&expression, 1))
                })
                .unwrap_or_else(|| {
                    let is_array = call
                        .args()
                        .next()
                        .and_then(|expression| self.expression_info(&expression))
                        .is_some_and(|info| info.info.width().is_array());
                    if is_array {
                        format!("$size({value})")
                    } else {
                        format!("$bits({value})")
                    }
                }),
            ("$width", [value, _dimension]) => {
                let expressions = call.args().collect::<Vec<_>>();
                let [base, dimension_expr] = expressions.as_slice() else {
                    return "1'bx".to_owned();
                };
                let dimension = self
                    .expression_info(dimension_expr)
                    .and_then(|info| info.info.value.integer())
                    .and_then(|dimension| dimension.to_usize())
                    .map(|dimension| dimension + 1);
                if let Some(size) =
                    dimension.and_then(|dimension| self.known_dimension_size(base, dimension))
                {
                    size
                } else {
                    let dimension = dimension.map_or_else(
                        || {
                            WExpr::from_expr(dimension_expr)
                                .map(|dimension| {
                                    format!(
                                        "({} + 1)",
                                        dimension.to_sv_with_context(
                                            &self.state.param_map,
                                            self.state.current_global.as_deref()
                                        )
                                    )
                                })
                                .unwrap_or_else(|| "1".to_owned())
                        },
                        |dimension| dimension.to_string(),
                    );
                    format!("$size({value}, {dimension})")
                }
            }
            ("$cdiv", [numerator, denominator]) => {
                let expressions = call.args().collect::<Vec<_>>();
                let signed = matches!(
                    expressions.as_slice(),
                    [numerator, denominator]
                        if self.expression_signed(numerator)
                            && self.expression_signed(denominator)
                );
                let quotient = format!("(({numerator}) / ({denominator}))");
                if signed {
                    format!(
                        "(((({numerator}) % ({denominator}) != 0) && ((({numerator}) < 0) == (({denominator}) < 0))) ? ({quotient} + 1) : {quotient})"
                    )
                } else {
                    format!(
                        "((({numerator}) % ({denominator}) != 0) ? ({quotient} + 1) : {quotient})"
                    )
                }
            }
            ("$pow", [base, exponent]) => format!("(({base}) ** ({exponent}))"),
            ("$build" | "$flatten", [value, ..]) => value.clone(),
            ("$fixed_point" | "$c_fixed_point" | "$f_fixed_point", [value, width, fractional]) => {
                let scaled = format!("({value}) * (2.0 ** ({fractional}))");
                match name.as_str() {
                    // Nearest with ties rounding up, ceiling and floor, as in Labs.
                    "$fixed_point" => format!("({width})'($rtoi($floor({scaled} + 0.5)))"),
                    "$c_fixed_point" => format!("({width})'($rtoi($ceil({scaled})))"),
                    "$f_fixed_point" => format!("({width})'($rtoi($floor({scaled})))"),
                    _ => unreachable!("matched fixed-point function name"),
                }
            }
            ("$build" | "$flatten" | "$fixed_point" | "$c_fixed_point" | "$f_fixed_point", _) => {
                self.unsupported(
                    call.syntax().text_range(),
                    "This Lucid built-in requires value- or dimension-specific SystemVerilog lowering",
                );
                "'0".to_owned()
            }
            ("$tick" | "$silent_tick" | "$assert" | "$print", _) => {
                self.unsupported(
                    call.syntax().text_range(),
                    "Lucid testbench-only system functions are unsupported",
                );
                "'0".to_owned()
            }
            _ => format!("{name}({})", args.join(", ")),
        }
    }

    pub(super) fn expression_info(
        &self,
        expression: &ast::Expr,
    ) -> Option<&lucid_analysis::ExpressionType> {
        let range = expression.syntax().text_range();
        self.state.types.expressions.iter().find(|info| {
            info.start == u32::from(range.start()) && info.end == u32::from(range.end())
        })
    }

    fn expression_signed(&self, expression: &ast::Expr) -> bool {
        if let Some(info) = self.expression_info(expression)
            && let Value::Bits(bits) = &info.info.value
        {
            return bits.signed;
        }
        match expression {
            ast::Expr::Signal(signal) => {
                let names = signal.names().map(|name| name.text()).collect::<Vec<_>>();
                signal.bit_selection().is_none()
                    && self.state.types.declarations.iter().any(|declaration| {
                        declaration.name == names.join(".") && declaration.signed
                    })
            }
            ast::Expr::Group(group) => group
                .expr()
                .is_some_and(|value| self.expression_signed(&value)),
            ast::Expr::Prefix(prefix) => match prefix.op() {
                Some(ast::PrefixOp::Invert) => prefix
                    .expr()
                    .is_some_and(|value| self.expression_signed(&value)),
                Some(ast::PrefixOp::Negate) => true,
                _ => false,
            },
            ast::Expr::Bin(binary) => match binary.op() {
                Some(
                    ast::BinOp::ShiftRight
                    | ast::BinOp::ShiftLeft
                    | ast::BinOp::ShiftRightArithmetic
                    | ast::BinOp::ShiftLeftArithmetic,
                ) => binary
                    .lhs()
                    .is_some_and(|value| self.expression_signed(&value)),
                Some(
                    ast::BinOp::Multiply
                    | ast::BinOp::Divide
                    | ast::BinOp::Add
                    | ast::BinOp::Subtract
                    | ast::BinOp::BitAnd
                    | ast::BinOp::BitXor
                    | ast::BinOp::BitOr,
                ) => {
                    binary
                        .lhs()
                        .is_some_and(|value| self.expression_signed(&value))
                        && binary
                            .rhs()
                            .is_some_and(|value| self.expression_signed(&value))
                }
                _ => false,
            },
            ast::Expr::Ternary(ternary) => {
                ternary
                    .then_expr()
                    .is_some_and(|value| self.expression_signed(&value))
                    && ternary
                        .else_expr()
                        .is_some_and(|value| self.expression_signed(&value))
            }
            ast::Expr::FunctionCall(call) => {
                match call.function_id().as_ref().map(|name| name.text()) {
                    Some("$signed") => true,
                    Some("$unsigned") => false,
                    Some("$resize" | "$reverse") => call
                        .args()
                        .next()
                        .is_some_and(|value| self.expression_signed(&value)),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn cast_to_lucid_width(&mut self, expression: &ast::Expr, value: &str) -> String {
        let Some(width) = self.expression_width(expression) else {
            return value.to_owned();
        };
        sized_cast(&width, value)
    }

    fn expression_width(&mut self, expression: &ast::Expr) -> Option<String> {
        if let ast::Expr::FunctionCall(call) = expression
            && matches!(
                call.function_id().as_ref().map(|name| name.text()),
                Some("$clog2" | "$width")
            )
        {
            let value = self.function(call);
            return Some(minimum_unsigned_width(&value));
        }
        if let Some(info) = self.expression_info(expression) {
            match info.info.width() {
                Width::Bits(width) if width > 0 => return Some(width.to_string()),
                Width::Unknown | Width::UnknownBits => {}
                _ => return None,
            }
        }
        // Loop variables change every iteration, so they cannot size a SystemVerilog cast.
        if self.references_locals(expression) {
            return None;
        }
        self.symbolic_width(expression)
    }

    fn references_locals(&self, expression: &ast::Expr) -> bool {
        expression
            .syntax()
            .descendants_with_tokens()
            .filter_map(|element| element.into_node())
            .filter_map(ast::Signal::cast)
            .chain(match expression {
                ast::Expr::Signal(signal) => Some(signal.clone()),
                _ => None,
            })
            .filter_map(|signal| signal.name().map(|name| name.text()))
            .any(|name| {
                self.state
                    .local_names
                    .iter()
                    .any(|(local, _)| *local == name)
            })
    }

    fn symbolic_width(&mut self, expression: &ast::Expr) -> Option<String> {
        match expression {
            ast::Expr::Literal(literal) => literal
                .token()
                .and_then(|token| literal_width(token.text(), token.kind())),
            ast::Expr::Signal(signal) => {
                let value = self.signal_with(signal, SignalMode::Raw);
                Some(format!("$bits({value})"))
            }
            ast::Expr::Group(group) => self.expression_width(&group.expr()?),
            ast::Expr::Prefix(prefix) => self.expression_width(&prefix.expr()?),
            ast::Expr::Bin(binary) => {
                let left = self.expression_width(&binary.lhs()?)?;
                let right = self.expression_width(&binary.rhs()?)?;
                Some(match binary.op()? {
                    ast::BinOp::Add | ast::BinOp::Subtract => {
                        format!("({} + 1)", symbolic_max(&left, &right))
                    }
                    ast::BinOp::Multiply => format!("({left} + {right})"),
                    ast::BinOp::Divide
                    | ast::BinOp::ShiftRight
                    | ast::BinOp::ShiftRightArithmetic => left,
                    ast::BinOp::ShiftLeft | ast::BinOp::ShiftLeftArithmetic => {
                        let rhs = binary.rhs()?;
                        let info = self.expression_info(&rhs);
                        let amount = info
                            .and_then(|info| info.info.value.integer())
                            .and_then(|value| value.to_u32());
                        let dynamic =
                            info.is_some_and(|info| info.info.constness == Constness::Dynamic);
                        match amount {
                            Some(amount) => format!("({left} + {amount})"),
                            None if !dynamic => {
                                let amount = self.expression(&rhs);
                                format!("({left} + ({amount}))")
                            }
                            None => left,
                        }
                    }
                    _ => symbolic_max(&left, &right),
                })
            }
            ast::Expr::Ternary(ternary) => Some(symbolic_max(
                &self.expression_width(&ternary.then_expr()?)?,
                &self.expression_width(&ternary.else_expr()?)?,
            )),
            ast::Expr::FunctionCall(call) => {
                let args = call.args().collect::<Vec<_>>();
                match (call.function_id()?.text(), args.as_slice()) {
                    ("$signed" | "$unsigned" | "$reverse", [value]) => self.expression_width(value),
                    ("$resize", [_, width]) => self
                        .expression_info(width)
                        .and_then(|info| info.info.value.integer())
                        .and_then(|value| value.to_u32())
                        .map(|width| width.to_string()),
                    ("$clog2" | "$width", _) => {
                        let value = self.function(call);
                        Some(minimum_unsigned_width(&value))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    pub(super) fn signal(&mut self, signal: &ast::Signal, read: bool) -> String {
        self.signal_with(
            signal,
            if read {
                SignalMode::Read
            } else {
                SignalMode::Write
            },
        )
    }

    pub(super) fn signal_with(&mut self, signal: &ast::Signal, mode: SignalMode) -> String {
        let names = signal
            .names()
            .flat_map(|name| {
                name.text()
                    .split('.')
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        // Names and selections may alternate, as in `points[2].x`.
        let mut head = Vec::new();
        let mut rest = Vec::new();
        for child in signal.syntax().children() {
            if let Some(name) = ast::Name::cast(child.clone()) {
                if rest.is_empty() {
                    head.extend(name.text().split('.').map(str::to_owned));
                } else {
                    rest.extend(name.text().split('.').map(|name| Ok(name.to_owned())));
                }
            } else if let Some(selection) = ast::BitSelection::cast(child) {
                rest.push(Err(selection));
            }
        }
        if let Some(prefix_len) = self.struct_member_prefix_len(&head) {
            let members = head.split_off(prefix_len);
            rest.splice(0..0, members.into_iter().map(Ok));
        }
        let mut value = self.named_signal(&head, mode);
        let mut current_path = head.join(".");
        if !rest.is_empty()
            && self.state.flattened_signals.contains(&current_path)
            && let Some(flattened) = self.packed_flattened_chain(&value, &current_path, &rest)
        {
            value = flattened;
        } else {
            let mut index = 0;
            while index < rest.len() {
                match &rest[index] {
                    Ok(member) => {
                        self.resolve_struct_member_width(&current_path);
                        let selection_count = rest[index + 1..]
                            .iter()
                            .take_while(|segment| segment.is_err())
                            .count();
                        let after = rest[index + 1..index + 1 + selection_count]
                            .iter()
                            .filter_map(|segment| segment.as_ref().err())
                            .collect::<Vec<_>>();
                        if self.state.flattened_signals.contains(&current_path)
                            && let Some(flattened) = self.packed_struct_member_selection(
                                &value,
                                &current_path,
                                member,
                                &[],
                                &after,
                            )
                        {
                            value = flattened;
                            current_path.push('.');
                            current_path.push_str(member);
                            index += selection_count + 1;
                            continue;
                        }
                        value.push('.');
                        value.push_str(&crate::names::legal_name(member.clone()));
                        current_path.push('.');
                        current_path.push_str(member);
                        index += 1;
                    }
                    Err(_) => {
                        self.resolve_struct_member_width(&current_path);
                        let selection_count = rest[index..]
                            .iter()
                            .take_while(|segment| segment.is_err())
                            .count();
                        let selections = rest[index..index + selection_count]
                            .iter()
                            .filter_map(|segment| segment.as_ref().err())
                            .collect::<Vec<_>>();
                        let is_flat = self.state.flattened_signals.contains(&current_path);
                        if is_flat && let Some(Ok(member)) = rest.get(index + selection_count) {
                            let post_start = index + selection_count + 1;
                            let post_count = rest[post_start..]
                                .iter()
                                .take_while(|segment| segment.is_err())
                                .count();
                            let post = rest[post_start..post_start + post_count]
                                .iter()
                                .filter_map(|segment| segment.as_ref().err())
                                .collect::<Vec<_>>();
                            if let Some(flattened) = self.packed_struct_member_selection(
                                &value,
                                &current_path,
                                member,
                                &selections,
                                &post,
                            ) {
                                value = flattened;
                                current_path.push('.');
                                current_path.push_str(member);
                                index += selection_count + 1 + post_count;
                                continue;
                            }
                        }
                        if is_flat
                            && let Some(flattened) =
                                self.packed_array_selection(&value, &selections, &current_path)
                        {
                            value = flattened;
                            index += selection_count;
                            continue;
                        }
                        let base = value.clone();
                        let mut dimension = 1;
                        for selection in &selections {
                            value.push_str(&self.selection_with_dimension(
                                selection,
                                &base,
                                &current_path,
                                dimension,
                            ));
                            dimension += selection.array_indices().count();
                        }
                        index += selection_count;
                    }
                }
            }
        }
        if mode == SignalMode::Read && self.signal_signed(signal, &names) {
            value = format!("$signed({value})");
        }
        value
    }

    fn packed_flattened_chain(
        &mut self,
        base: &str,
        root_path: &str,
        rest: &[Result<String, ast::BitSelection>],
    ) -> Option<String> {
        let mut current_path = root_path.to_owned();
        let mut current_width = self.state.signal_widths.get(&current_path)?.clone();
        let mut offset_terms: Vec<String> = Vec::new();
        let mut selected_width: Option<String> = None;
        let mut index = 0;

        let mut seen_member = false;
        while index < rest.len() {
            match &rest[index] {
                Ok(member_name) => {
                    seen_member = true;
                    let Width::Struct(struct_id) = current_width else {
                        return None;
                    };
                    let (member_type, low_width) = {
                        let structure = self.ctx.struct_layouts.get(&struct_id)?;
                        let member_index = structure
                            .members
                            .iter()
                            .position(|member| member.name == *member_name)?;
                        let member_type = structure.members[member_index].width.clone();
                        let low_width = structure.members[member_index + 1..].iter().try_fold(
                            0u32,
                            |width, member| {
                                type_bit_count(&member.width, &self.ctx.struct_layouts)
                                    .and_then(|member_width| width.checked_add(member_width))
                            },
                        )?;
                        (member_type, low_width)
                    };
                    if low_width > 0 {
                        offset_terms.push(low_width.to_string());
                    }
                    current_path.push('.');
                    current_path.push_str(member_name);
                    self.state
                        .signal_widths
                        .insert(current_path.clone(), member_type.clone());
                    self.state.flattened_signals.insert(current_path.clone());
                    current_width = member_type;
                    selected_width = type_bit_count(&current_width, &self.ctx.struct_layouts)
                        .map(|bits| bits.to_string());
                    index += 1;
                }
                Err(_) => {
                    let selection_count = rest[index..]
                        .iter()
                        .take_while(|segment| segment.is_err())
                        .count();
                    let selections = rest[index..index + selection_count]
                        .iter()
                        .filter_map(|segment| segment.as_ref().err())
                        .collect::<Vec<_>>();
                    let dimensions = self.packed_dimensions(&current_path, &current_width);
                    if dimensions.is_empty() {
                        return None;
                    }
                    let (sel_offset, sel_width) = self.packed_array_offset(
                        base,
                        &selections,
                        &current_path,
                        &current_width,
                        &dimensions,
                    )?;
                    if sel_offset != "0" {
                        offset_terms.push(sel_offset);
                    }
                    let array_index_count: usize = selections
                        .iter()
                        .map(|selection| selection.array_indices().count())
                        .sum();
                    let has_bit_selector = selections.iter().any(|selection| {
                        selection.const_selectors().next().is_some()
                            || selection.fixed_width_selectors().next().is_some()
                    });
                    if has_bit_selector {
                        if index + selection_count != rest.len() {
                            return None;
                        }
                        let combined_offset = if offset_terms.is_empty() {
                            "0".to_owned()
                        } else {
                            offset_terms.join(" + ")
                        };
                        return self.packed_bit_selection(
                            base,
                            &current_path,
                            &combined_offset,
                            array_index_count + 1,
                            &selections,
                        );
                    }
                    for _ in 0..array_index_count {
                        current_width = match current_width {
                            Width::Array(_, element) | Width::UnknownArray(element) => *element,
                            Width::Bits(_) | Width::UnknownBits => Width::Bits(1),
                            Width::Struct(_) | Width::Unknown => return None,
                        };
                    }
                    selected_width = Some(sel_width);
                    index += selection_count;
                }
            }
        }

        let offset = if offset_terms.is_empty() {
            "0".to_owned()
        } else {
            offset_terms.join(" + ")
        };
        let width = selected_width?;
        if width == "1" {
            Some(format!("{base}[{offset}]"))
        } else if seen_member {
            Some(format!("{base}[({offset}) +: ({width})]"))
        } else {
            Some(format!("{base}[{offset} +: ({width})]"))
        }
    }

    fn struct_member_prefix_len(&self, names: &[String]) -> Option<usize> {
        for prefix_len in (1..names.len()).rev() {
            let name = names[..prefix_len].join(".");
            let Some(width) = self.state.signal_widths.get(&name) else {
                continue;
            };
            let mut element = width;
            while let Width::Array(_, next) | Width::UnknownArray(next) = element {
                element = next;
            }
            let Width::Struct(struct_id) = element else {
                continue;
            };
            if self
                .ctx
                .struct_layouts
                .get(struct_id)
                .is_some_and(|structure| {
                    structure
                        .members
                        .iter()
                        .any(|member| member.name == names[prefix_len])
                })
            {
                return Some(prefix_len);
            }
        }
        None
    }

    fn resolve_struct_member_width(&mut self, path: &str) {
        if self.state.signal_widths.contains_key(path) {
            return;
        }
        let Some((parent, member_name)) = path.rsplit_once('.') else {
            return;
        };
        let parent_is_flat = self.state.flattened_signals.contains(parent);
        let Some(parent_width) = self.state.signal_widths.get(parent) else {
            return;
        };
        let mut element = parent_width;
        while let Width::Array(_, next) | Width::UnknownArray(next) = element {
            element = next;
        }
        let Width::Struct(struct_id) = element else {
            return;
        };
        let Some(member) = self
            .ctx
            .struct_layouts
            .get(struct_id)
            .and_then(|structure| {
                structure
                    .members
                    .iter()
                    .find(|member| member.name == member_name)
            })
        else {
            return;
        };
        self.state
            .signal_widths
            .insert(path.to_owned(), member.width.clone());
        if parent_is_flat {
            self.state.flattened_signals.insert(path.to_owned());
        }
    }

    fn packed_struct_member_selection(
        &mut self,
        base: &str,
        parent_path: &str,
        member_name: &str,
        before: &[&ast::BitSelection],
        after: &[&ast::BitSelection],
    ) -> Option<String> {
        let parent_width = self.state.signal_widths.get(parent_path)?.clone();
        let parent_dimensions = self.packed_dimensions(parent_path, &parent_width);
        let mut leaf = &parent_width;
        while let Width::Array(_, element) | Width::UnknownArray(element) = leaf {
            leaf = element;
        }
        let Width::Struct(struct_id) = leaf else {
            return None;
        };
        let struct_id = *struct_id;
        let struct_width = type_bit_count(leaf, &self.ctx.struct_layouts)?;
        let (parent_offset, parent_selection_width) = if parent_dimensions.is_empty() {
            ("0".to_owned(), struct_width.to_string())
        } else {
            self.packed_array_offset(base, before, parent_path, &parent_width, &parent_dimensions)?
        };
        if parent_selection_width != struct_width.to_string() {
            return None;
        }
        let (member_type, low_width) = {
            let structure = self.ctx.struct_layouts.get(&struct_id)?;
            let member_index = structure
                .members
                .iter()
                .position(|member| member.name == member_name)?;
            let member_type = structure.members[member_index].width.clone();
            let low_width =
                structure.members[member_index + 1..]
                    .iter()
                    .try_fold(0u32, |width, member| {
                        type_bit_count(&member.width, &self.ctx.struct_layouts)
                            .and_then(|member_width| width.checked_add(member_width))
                    })?;
            (member_type, low_width)
        };
        let member_path = format!("{parent_path}.{member_name}");
        self.state
            .signal_widths
            .insert(member_path.clone(), member_type.clone());
        let dimensions = self.packed_dimensions(&member_path, &member_type);
        let member_width = type_bit_count(&member_type, &self.ctx.struct_layouts)?;
        let (member_offset, selected_width) = if after.is_empty() {
            ("0".to_owned(), member_width.to_string())
        } else {
            self.packed_array_offset(base, after, &member_path, &member_type, &dimensions)?
        };
        let index = after
            .iter()
            .flat_map(|selection| selection.array_indices())
            .count()
            + 1;
        let offset = [parent_offset, low_width.to_string(), member_offset]
            .into_iter()
            .filter(|offset| offset != "0")
            .collect::<Vec<_>>()
            .join(" + ");
        let offset = if offset.is_empty() {
            "0".to_owned()
        } else {
            offset
        };
        if let Some(selected) = self.packed_bit_selection(base, &member_path, &offset, index, after)
        {
            return Some(selected);
        }
        if selected_width == "1" {
            Some(format!("{base}[{offset}]"))
        } else {
            Some(format!("{base}[({offset}) +: ({selected_width})]"))
        }
    }

    fn packed_array_selection(
        &mut self,
        base: &str,
        selections: &[&ast::BitSelection],
        lucid_base: &str,
    ) -> Option<String> {
        let root = lucid_base;
        let width = self.state.signal_widths.get(root)?.clone();
        let dimensions = self.packed_dimensions(root, &width);
        if dimensions.is_empty() {
            return None;
        }
        let (index, selected_width) =
            self.packed_array_offset(base, selections, lucid_base, &width, &dimensions)?;
        let dimension = selections
            .iter()
            .map(|selection| selection.array_indices().count())
            .sum::<usize>()
            + 1;
        if let Some(selected) =
            self.packed_bit_selection(base, lucid_base, &index, dimension, selections)
        {
            return Some(selected);
        }
        if selected_width == "1" {
            Some(format!("{base}[{index}]"))
        } else {
            Some(format!("{base}[{index} +: ({selected_width})]"))
        }
    }

    fn packed_bit_selection(
        &mut self,
        base: &str,
        lucid_base: &str,
        offset: &str,
        dimension: usize,
        selections: &[&ast::BitSelection],
    ) -> Option<String> {
        let stride = self
            .state
            .signal_widths
            .get(lucid_base)
            .cloned()
            .and_then(|width| {
                let dimensions = self.packed_dimensions(lucid_base, &width);
                let leaf_width = self.packed_leaf_width(&width, dimensions.len())?;
                let dim_idx = dimension.saturating_sub(1);
                if dim_idx < dimensions.len() {
                    Some(product_width(&dimensions[dim_idx + 1..], leaf_width))
                } else {
                    Some("1".to_owned())
                }
            })
            .unwrap_or_else(|| "1".to_owned());

        if let Some(selector) = selections
            .iter()
            .find_map(|selection| selection.fixed_width_selectors().next())
        {
            let expressions = selector.exprs().collect::<Vec<_>>();
            let [start, width] = expressions.as_slice() else {
                return None;
            };
            let start = self.selection_index(start, base, lucid_base, dimension);
            let width = self.expression(width);
            let direction = selector
                .direction()
                .map(|direction| direction.text().to_owned())
                .unwrap_or_else(|| "+".to_owned());
            if stride == "1" {
                return Some(format!(
                    "{base}[(({offset}) + ({start})){direction}:({width})]"
                ));
            }
            return if direction == "-" {
                Some(format!(
                    "{base}[(({offset}) + (({start}) + 1) * ({stride}) - 1)-:(({width}) * ({stride}))]"
                ))
            } else {
                Some(format!(
                    "{base}[(({offset}) + ({start}) * ({stride}))+:(({width}) * ({stride}))]"
                ))
            };
        }
        if let Some(selector) = selections
            .iter()
            .find_map(|selection| selection.const_selectors().next())
        {
            let expressions = selector.exprs().collect::<Vec<_>>();
            let [high, low] = expressions.as_slice() else {
                return None;
            };
            let high = self.selection_index(high, base, lucid_base, dimension);
            let low = self.selection_index(low, base, lucid_base, dimension);
            let width = format!("(({high}) - ({low}) + 1)");
            if stride == "1" {
                return Some(format!("{base}[(({offset}) + ({low})) +: {width}]"));
            }
            return Some(format!(
                "{base}[(({offset}) + ({low}) * ({stride})) +: ({width} * ({stride}))]"
            ));
        }
        None
    }

    fn packed_array_offset(
        &mut self,
        base: &str,
        selections: &[&ast::BitSelection],
        lucid_base: &str,
        width: &Width,
        dimensions: &[String],
    ) -> Option<(String, String)> {
        let indices = selections
            .iter()
            .flat_map(|selection| selection.array_indices())
            .collect::<Vec<_>>();
        let has_bit_selector = selections.iter().any(|selection| {
            selection.const_selectors().next().is_some()
                || selection.fixed_width_selectors().next().is_some()
        });
        if (indices.is_empty() && !has_bit_selector) || indices.len() > dimensions.len() {
            return None;
        }
        let leaf_width = self.packed_leaf_width(width, dimensions.len())?;
        let mut terms = Vec::with_capacity(indices.len());
        for (index, expression) in indices.iter().enumerate() {
            let expression = expression.expr()?;
            let index_value = self.selection_index(&expression, base, lucid_base, index + 1);
            let stride = product_width(&dimensions[index + 1..], leaf_width);
            terms.push(format!("({index_value}) * ({stride})"));
        }
        let offset = if terms.is_empty() {
            "0".to_owned()
        } else {
            terms.join(" + ")
        };
        let selected_width = product_width(&dimensions[indices.len()..], leaf_width);
        Some((offset, selected_width))
    }

    /// Uses the checker's signedness so translated reads agree with Lucid evaluation.
    fn signal_signed(&self, signal: &ast::Signal, names: &[String]) -> bool {
        let range = signal.syntax().text_range();
        if let Some(info) = self.state.types.expressions.iter().find(|info| {
            info.start == u32::from(range.start()) && info.end == u32::from(range.end())
        }) && let Value::Bits(bits) = &info.info.value
        {
            return bits.signed;
        }
        signal.bit_selection().is_none()
            && self
                .state
                .types
                .declarations
                .iter()
                .any(|declaration| declaration.name == names.join(".") && declaration.signed)
    }

    pub(super) fn named_signal(&self, names: &[String], mode: SignalMode) -> String {
        let with_members = |base: String, members: &[String]| {
            if members.is_empty() {
                base
            } else {
                let escaped = members
                    .iter()
                    .map(|member| crate::names::legal_name(member.clone()))
                    .collect::<Vec<_>>()
                    .join(".");
                format!("{base}.{escaped}")
            }
        };
        let [first, rest @ ..] = names else {
            return "L_missing".to_owned();
        };
        if let Some((_, local)) = self
            .state
            .local_names
            .iter()
            .rev()
            .find(|(name, _)| name == first)
        {
            return with_members(local.clone(), rest);
        }
        if mode == SignalMode::Write
            && self.state.types.declarations.iter().any(|declaration| {
                declaration.name == *first && declaration.kind == lucid_analysis::SignalKind::InOut
            })
        {
            return with_members(format!("IO_{first}"), rest);
        }
        if !rest.is_empty() && self.ctx.global_names.contains(first) {
            return format!("lucid_globals::G_{first}_{}", rest.join("_"));
        }
        if rest.is_empty()
            && let Some(namespace) = &self.state.current_global
        {
            return format!("G_{namespace}_{first}");
        }
        match rest {
            [member] if self.state.local_enums.contains(first) => {
                return enum_member_name(first, member);
            }
            [field, members @ ..]
                if self.state.dffs.contains(first) && matches!(field.as_str(), "d" | "q") =>
            {
                return with_members(dff_name(first, field), members);
            }
            members if self.state.dffs.contains(first) && !members.is_empty() => {
                let field = if mode == SignalMode::Write { "d" } else { "q" };
                return with_members(dff_name(first, field), members);
            }
            [port, members @ ..] if self.state.instances.contains(first) => {
                return with_members(instance_port_name(first, port), members);
            }
            [] if self.state.param_names.contains(first)
                || self.state.param_map.contains_key(first) =>
            {
                return self.param_sv(first);
            }
            _ => {}
        }
        signal_name(names)
    }

    fn selection_with_dimension(
        &mut self,
        selection: &ast::BitSelection,
        base: &str,
        lucid_base: &str,
        mut dimension: usize,
    ) -> String {
        let mut result = String::new();
        for child in selection.syntax().children() {
            if let Some(index) = ast::ArrayIndex::cast(child.clone()) {
                if let Some(expression) = index.expr() {
                    let value = self.selection_index(&expression, base, lucid_base, dimension);
                    result.push_str(&format!("[{value}]"));
                }
                dimension += 1;
            } else if let Some(selector) = ast::BitSelectorConst::cast(child.clone()) {
                let expressions = selector.exprs().collect::<Vec<_>>();
                if let [high, low] = expressions.as_slice() {
                    let high = self.selection_index(high, base, lucid_base, dimension);
                    let low = self.selection_index(low, base, lucid_base, dimension);
                    result.push_str(&format!("[{high}:{low}]"));
                }
            } else if let Some(selector) = ast::BitSelectorFixWidth::cast(child) {
                let expressions = selector.exprs().collect::<Vec<_>>();
                if let [start, width] = expressions.as_slice() {
                    let start = self.selection_index(start, base, lucid_base, dimension);
                    let direction = selector
                        .direction()
                        .map(|direction| direction.text().to_string())
                        .unwrap_or_else(|| "+".to_owned());
                    let width = self.expression(width);
                    result.push_str(&format!("[{start}{direction}:{width}]"));
                }
            }
        }
        result
    }

    /// Lucid counts negative signed indices from the end, like Labs' `absString`.
    fn selection_index(
        &mut self,
        expression: &ast::Expr,
        base: &str,
        lucid_base: &str,
        dimension: usize,
    ) -> String {
        let signed = self.expression_signed(expression);
        let size = self.known_dimension_size_for_name(lucid_base, dimension);
        if signed
            && !self.references_locals(expression)
            && let Some(info) = self.expression_info(expression)
            && info.info.constness.is_known()
            && let Some(value) = info.info.value.integer()
        {
            return if value < BigInt::from(0) {
                let offset = -value;
                match size {
                    Some(size) => format!("(({size}) - {offset})"),
                    None => format!("($size({base}, {dimension}) - {offset})"),
                }
            } else {
                value.to_string()
            };
        }
        let value = self.expression(expression);
        if signed {
            size.map_or_else(
                || format!("(({value}) < 0 ? $size({base}, {dimension}) + ({value}) : ({value}))"),
                |size| format!("(({value}) < 0 ? ({size}) + ({value}) : ({value}))"),
            )
        } else {
            value
        }
    }

    fn known_dimension_size_for_name(&self, name: &str, dimension: usize) -> Option<String> {
        let declaration_name = strip_dff_suffix(name);
        self.state
            .symbolic_dimensions
            .get(declaration_name)
            .and_then(|dimensions| dimensions.get(dimension.checked_sub(1)?))
            .cloned()
    }

    fn known_dimension_size(&self, expression: &ast::Expr, dimension: usize) -> Option<String> {
        if let ast::Expr::Signal(signal) = expression
            && signal.bit_selection().is_none()
        {
            let names = signal.names().map(|name| name.text()).collect::<Vec<_>>();
            if let Some(size) = self.known_dimension_size_for_name(&names.join("."), dimension) {
                return Some(size);
            }
        }
        let width = self.expression_info(expression)?.info.value.width();
        width_dimension_size(&width, dimension).map(|size| size.to_string())
    }
    pub(super) fn expression_radix(&self, expression: &ast::Expr) -> Option<LiteralRadix> {
        match expression {
            ast::Expr::Literal(literal) => match literal.token()?.kind() {
                lucid_syntax::SyntaxKind::BIN => Some(LiteralRadix::Bin),
                lucid_syntax::SyntaxKind::DEC | lucid_syntax::SyntaxKind::INT => {
                    Some(LiteralRadix::Dec)
                }
                lucid_syntax::SyntaxKind::HEX => Some(LiteralRadix::Hex),
                _ => None,
            },
            ast::Expr::Group(group) => self.expression_radix(&group.expr()?),
            ast::Expr::Prefix(prefix) => match prefix.op()? {
                ast::PrefixOp::Negate | ast::PrefixOp::Invert => {
                    self.expression_radix(&prefix.expr()?)
                }
                ast::PrefixOp::Not
                | ast::PrefixOp::ReduceOr
                | ast::PrefixOp::ReduceAnd
                | ast::PrefixOp::ReduceXor => Some(LiteralRadix::Bin),
            },
            ast::Expr::Bin(binary) => match binary.op()? {
                ast::BinOp::LessThan
                | ast::BinOp::GreaterThan
                | ast::BinOp::Equal
                | ast::BinOp::NotEqual
                | ast::BinOp::GreaterEqual
                | ast::BinOp::LessEqual
                | ast::BinOp::LogicalAnd
                | ast::BinOp::LogicalOr => Some(LiteralRadix::Bin),
                ast::BinOp::ShiftLeft
                | ast::BinOp::ShiftRight
                | ast::BinOp::ShiftLeftArithmetic
                | ast::BinOp::ShiftRightArithmetic => self.expression_radix(&binary.lhs()?),
                ast::BinOp::Multiply
                | ast::BinOp::Divide
                | ast::BinOp::Add
                | ast::BinOp::Subtract
                | ast::BinOp::BitAnd
                | ast::BinOp::BitXor
                | ast::BinOp::BitOr => {
                    let left = binary.lhs().and_then(|expr| self.expression_radix(&expr));
                    let right = binary.rhs().and_then(|expr| self.expression_radix(&expr));
                    match (left, right) {
                        (Some(l), Some(r)) if l == r => Some(l),
                        (Some(l), None) => Some(l),
                        (None, Some(r)) => Some(r),
                        _ => None,
                    }
                }
            },
            ast::Expr::Ternary(ternary) => {
                let then_radix = ternary
                    .then_expr()
                    .and_then(|expr| self.expression_radix(&expr));
                let else_radix = ternary
                    .else_expr()
                    .and_then(|expr| self.expression_radix(&expr));
                match (then_radix, else_radix) {
                    (Some(l), Some(r)) if l == r => Some(l),
                    (Some(l), None) => Some(l),
                    (None, Some(r)) => Some(r),
                    _ => None,
                }
            }
            ast::Expr::Concat(concat) => {
                let mut agreed: Option<LiteralRadix> = None;
                for element in concat.elements() {
                    let radix = self.expression_radix(&element)?;
                    if !matches!(radix, LiteralRadix::Bin | LiteralRadix::Hex) {
                        return None;
                    }
                    match agreed {
                        None => agreed = Some(radix),
                        Some(existing) if existing != radix => return None,
                        Some(_) => {}
                    }
                }
                agreed
            }
            ast::Expr::Dup(dup) => {
                let rhs = dup.rhs()?;
                let radix = self.expression_radix(&rhs)?;
                match radix {
                    LiteralRadix::Bin => Some(LiteralRadix::Bin),
                    LiteralRadix::Hex => {
                        let nibble_aligned = self
                            .expression_info(&rhs)
                            .and_then(|info| info.info.width().bit_count())
                            .is_some_and(|width| width > 0 && width % 4 == 0);
                        nibble_aligned.then_some(LiteralRadix::Hex)
                    }
                    LiteralRadix::Dec => None,
                }
            }
            ast::Expr::Array(array) => {
                let mut agreed: Option<LiteralRadix> = None;
                for element in array.elements() {
                    let radix = self.expression_radix(&element)?;
                    match agreed {
                        None => agreed = Some(radix),
                        Some(existing) if existing != radix => return None,
                        Some(_) => {}
                    }
                }
                agreed
            }
            ast::Expr::FunctionCall(call) => {
                let id = call.function_id()?;
                match id.text() {
                    "$signed" | "$unsigned" | "$resize" | "$reverse" | "$flatten" | "$build" => {
                        self.expression_radix(&call.args().next()?)
                    }
                    _ => None,
                }
            }
            ast::Expr::Signal(signal) => {
                let names = signal.names().map(|name| name.text()).collect::<Vec<_>>();
                match names.as_slice() {
                    [name] => {
                        if let Some(namespace) = &self.state.current_global {
                            let qualified = format!("{namespace}.{name}");
                            if let Some(&radix) = self
                                .state
                                .const_radices
                                .get(&qualified)
                                .or_else(|| self.ctx.global_const_radices.get(&qualified))
                            {
                                return Some(radix);
                            }
                        }
                        self.state.const_radices.get(name).copied()
                    }
                    [namespace, name] if self.ctx.global_names.contains(namespace) => {
                        let qualified = format!("{namespace}.{name}");
                        self.state
                            .const_radices
                            .get(&qualified)
                            .or_else(|| self.ctx.global_const_radices.get(&qualified))
                            .copied()
                    }
                    _ => None,
                }
            }
            ast::Expr::StructConst(_) => None,
        }
    }

    pub(super) fn constant_literal_for_expr(
        &self,
        value: &Value,
        expression: Option<&ast::Expr>,
    ) -> Option<String> {
        match value {
            Value::Bits(_) => {
                let radix = expression
                    .and_then(|expr| self.expression_radix(expr))
                    .unwrap_or(LiteralRadix::Bin);
                value_literal_with_radix(value, radix)
            }
            Value::Array(values) => {
                let element_exprs = expression.and_then(|expr| {
                    if let ast::Expr::Array(array) = unwrap_groups(expr.clone()) {
                        let elements = array.elements().collect::<Vec<_>>();
                        if elements.len() == values.len() {
                            return Some(elements);
                        }
                    }
                    None
                });
                let fallback_radix = if element_exprs.is_none() {
                    expression.and_then(|expr| self.expression_radix(expr))
                } else {
                    None
                };
                let items = match element_exprs {
                    Some(elements) => values
                        .iter()
                        .rev()
                        .zip(elements.iter())
                        .map(|(val, elem)| self.constant_literal_for_expr(val, Some(elem)))
                        .collect::<Option<Vec<_>>>()?,
                    None => values
                        .iter()
                        .rev()
                        .map(|val| match fallback_radix {
                            Some(radix) => constant_literal_with_radix(val, radix),
                            None => constant_literal(val),
                        })
                        .collect::<Option<Vec<_>>>()?,
                };
                Some(format!("{{{}}}", items.join(", ")))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LiteralRadix {
    Bin,
    Dec,
    Hex,
}

fn unwrap_groups(mut expression: ast::Expr) -> ast::Expr {
    while let ast::Expr::Group(group) = &expression {
        let Some(inner) = group.expr() else {
            break;
        };
        expression = inner;
    }
    expression
}

/// Folds constant bits and arrays; arrays list their highest index first, as Labs does.
pub(super) fn constant_literal(value: &Value) -> Option<String> {
    constant_literal_with_radix(value, LiteralRadix::Bin)
}

pub(super) fn constant_literal_with_radix(value: &Value, radix: LiteralRadix) -> Option<String> {
    match value {
        Value::Bits(_) => value_literal_with_radix(value, radix),
        Value::Array(values) => Some(format!(
            "{{{}}}",
            values
                .iter()
                .rev()
                .map(|item| constant_literal_with_radix(item, radix))
                .collect::<Option<Vec<_>>>()?
                .join(", ")
        )),
        _ => None,
    }
}

pub(super) fn value_literal(value: &Value) -> Option<String> {
    value_literal_with_radix(value, LiteralRadix::Bin)
}

pub(super) fn value_literal_with_radix(value: &Value, radix: LiteralRadix) -> Option<String> {
    let Value::Bits(bits) = value else {
        return None;
    };
    let width = bits.width();
    let sign = if bits.signed { "s" } else { "" };
    match radix {
        LiteralRadix::Bin => Some(format_binary_bits(bits, width, sign)),
        LiteralRadix::Dec => {
            if let Some(unsigned) = bits.to_bigint(false) {
                Some(format!("{width}'{sign}d{unsigned}"))
            } else if !bits.bits.is_empty() && bits.bits.iter().all(|bit| *bit == Bit::Bx) {
                Some(format!("{width}'{sign}dx"))
            } else if !bits.bits.is_empty() && bits.bits.iter().all(|bit| *bit == Bit::Bz) {
                Some(format!("{width}'{sign}dz"))
            } else {
                Some(format_binary_bits(bits, width, sign))
            }
        }
        LiteralRadix::Hex => {
            if let Some(digits) = format_hex_digits(bits) {
                Some(format!("{width}'{sign}h{digits}"))
            } else {
                Some(format_binary_bits(bits, width, sign))
            }
        }
    }
}

fn format_binary_bits(bits: &BitList, width: u32, sign: &str) -> String {
    let digits = bits
        .bits
        .iter()
        .rev()
        .map(|bit| bit.as_char())
        .collect::<String>();
    format!("{width}'{sign}b{digits}")
}

fn format_hex_digits(bits: &BitList) -> Option<String> {
    if bits.bits.is_empty() {
        return None;
    }
    let mut digits = String::with_capacity(bits.bits.len().div_ceil(4));
    for nibble in bits.bits.chunks(4).rev() {
        if nibble.iter().all(|bit| matches!(bit, Bit::B0 | Bit::B1)) {
            let mut value = 0u8;
            for (index, bit) in nibble.iter().enumerate() {
                if *bit == Bit::B1 {
                    value |= 1 << index;
                }
            }
            digits.push(
                char::from_digit(u32::from(value), 16)
                    .expect("nibble is in 0..=15")
                    .to_ascii_uppercase(),
            );
        } else if nibble.iter().all(|bit| *bit == Bit::Bx) {
            digits.push('x');
        } else if nibble.iter().all(|bit| *bit == Bit::Bz) {
            digits.push('z');
        } else {
            return None;
        }
    }
    Some(digits)
}

pub(super) fn translate_literal(text: &str, kind: lucid_syntax::SyntaxKind) -> String {
    use lucid_syntax::SyntaxKind as K;
    let clean = text.replace('_', "");
    let (radix, marker, digits) = match kind {
        K::HEX => (
            16,
            'h',
            clean.split_once('h').or_else(|| clean.split_once('H')),
        ),
        K::BIN => (
            2,
            'b',
            clean.split_once('b').or_else(|| clean.split_once('B')),
        ),
        K::DEC => (
            10,
            'd',
            clean.split_once('d').or_else(|| clean.split_once('D')),
        ),
        _ => return text.to_owned(),
    };
    let Some((width, digits)) = digits else {
        return text.to_owned();
    };
    let (width, digits) = if width.is_empty() {
        let width = match marker {
            'h' => digits.len().saturating_mul(4).max(1),
            'b' => digits.len().max(1),
            _ => BigInt::parse_bytes(digits.as_bytes(), radix)
                .map(|value| {
                    let bits = value.bits().max(1);
                    usize::try_from(bits).unwrap_or(32)
                })
                .unwrap_or(32),
        };
        (width.to_string(), digits)
    } else {
        (width.to_owned(), digits)
    };
    format!("{width}'{marker}{digits}")
}
