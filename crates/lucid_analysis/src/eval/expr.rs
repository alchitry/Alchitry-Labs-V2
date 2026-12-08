use alchitry_diagnostics::Severity;
use lucid_syntax::{SyntaxKind, ast};
use num_bigint::{BigInt, Sign};
use num_traits::{ToPrimitive, Zero};
use text_size::TextRange;

use crate::value::{Bit, BitList, Constness, ExprInfo, Value, Width};

use super::selection::SelectionError;
use super::{DiagnosticSink, EvalScope, Evaluator, selection};

const INVALID_DIMENSIONS: &str = "L0201";
const INVALID_CONSTANT: &str = "L0202";
const INVALID_BOUNDS: &str = "L0203";
const WIDTH_TRUNCATION: &str = "L0205";

pub fn evaluate<S: EvalScope, D: DiagnosticSink>(
    expression: &ast::Expr,
    scope: &S,
    sink: &mut D,
) -> ExprInfo {
    Evaluator::new(scope, sink).evaluate(expression)
}

pub fn evaluate_expr<S: EvalScope, D: DiagnosticSink>(
    expression: &ast::Expr,
    scope: &S,
    sink: &mut D,
) -> ExprInfo {
    evaluate(expression, scope, sink)
}

impl<S: DiagnosticSink> Evaluator<'_, S> {
    pub(crate) fn evaluate_uncached(&mut self, expression: &ast::Expr) -> ExprInfo {
        match expression {
            ast::Expr::Signal(signal) => self.eval_signal(signal),
            ast::Expr::Literal(literal) => self.eval_literal(literal),
            ast::Expr::StructConst(struct_const) => self.eval_struct_const(struct_const),
            ast::Expr::FunctionCall(call) => self.eval_function(call),
            ast::Expr::Group(group) => group
                .expr()
                .as_ref()
                .map(|expression| self.evaluate(expression))
                .unwrap_or_else(ExprInfo::poison),
            ast::Expr::Concat(concat) => self.eval_concat(concat),
            ast::Expr::Dup(dup) => self.eval_dup(dup),
            ast::Expr::Array(array) => self.eval_array(array),
            ast::Expr::Prefix(prefix) => self.eval_prefix(prefix),
            ast::Expr::Bin(binary) => self.eval_binary(binary),
            ast::Expr::Ternary(ternary) => self.eval_ternary(ternary),
        }
    }

    fn eval_signal(&mut self, signal: &ast::Signal) -> ExprInfo {
        enum Part {
            Name(String),
            Selection(ast::BitSelection),
        }

        let parts: Vec<_> = signal
            .syntax()
            .children()
            .filter_map(|child| {
                if let Some(name) = ast::Name::cast(child.clone()) {
                    Some(Part::Name(name.text()))
                } else {
                    ast::BitSelection::cast(child).map(Part::Selection)
                }
            })
            .collect();
        let names: Vec<_> = parts
            .iter()
            .filter_map(|part| match part {
                Part::Name(name) => Some(name.clone()),
                Part::Selection(_) => None,
            })
            .collect();
        if names.is_empty() {
            return ExprInfo::poison();
        }

        let resolved = (1..=names.len()).rev().find_map(|count| {
            self.scope
                .resolve_signal(&names[..count])
                .map(|value| (count, value))
        });
        let Some((mut resolved_names, mut current)) = resolved else {
            if let Some((code, message)) = self.scope.unresolved_signal(&names) {
                self.emit(signal.syntax().text_range(), Severity::Error, code, message);
            }
            return ExprInfo::poison();
        };
        for part in parts {
            match part {
                Part::Name(_) if resolved_names > 0 => resolved_names -= 1,
                Part::Name(name) => {
                    current = self.select_member(current, &name, signal.syntax().text_range());
                }
                Part::Selection(selection) => current = self.apply_selection(current, &selection),
            }
        }
        current
    }

    fn select_member(&mut self, value: ExprInfo, member: &str, range: TextRange) -> ExprInfo {
        if value.is_poisoned() {
            return ExprInfo::poison();
        }
        let selected = match &value.value {
            Value::Struct(id, members) => {
                if let Some((_, value)) = members.iter().find(|(name, _)| name == member) {
                    value.clone()
                } else if let Some(struct_type) = self.scope.struct_type(*id) {
                    if let Some(member_type) =
                        struct_type.members.iter().find(|item| item.name == member)
                    {
                        Value::Undefined(member_type.width.clone())
                    } else {
                        self.emit(
                            range,
                            Severity::Error,
                            crate::codes::UNKNOWN_STRUCT_MEMBER,
                            format!("Unknown struct member '{member}'"),
                        );
                        return ExprInfo::poison();
                    }
                } else {
                    return ExprInfo::poison();
                }
            }
            Value::Undefined(Width::Struct(id)) => {
                let Some(struct_type) = self.scope.struct_type(*id) else {
                    return ExprInfo::poison();
                };
                let Some(member_type) = struct_type.members.iter().find(|item| item.name == member)
                else {
                    self.emit(
                        range,
                        Severity::Error,
                        crate::codes::UNKNOWN_STRUCT_MEMBER,
                        format!("Unknown struct member '{member}'"),
                    );
                    return ExprInfo::poison();
                };
                Value::Undefined(member_type.width.clone())
            }
            _ => {
                self.emit(
                    range,
                    Severity::Error,
                    INVALID_DIMENSIONS,
                    format!("Cannot select member '{member}' on a non-struct value"),
                );
                return ExprInfo::poison();
            }
        };
        ExprInfo::new(selected, value.constness)
    }

    fn eval_literal(&mut self, literal: &ast::Literal) -> ExprInfo {
        let Some(token) = literal.token() else {
            return ExprInfo::poison();
        };
        let text = token.text();
        let range = token.text_range();
        match token.kind() {
            SyntaxKind::STRING => self.eval_string(text, range),
            SyntaxKind::REAL => ExprInfo::poison(),
            SyntaxKind::INT => {
                let clean = text.replace('_', "");
                let Some(value) = BigInt::parse_bytes(clean.as_bytes(), 10) else {
                    self.emit(
                        range,
                        Severity::Error,
                        INVALID_CONSTANT,
                        "Number must fit in an integer",
                    );
                    return ExprInfo::poison();
                };
                let width = BitList::minimum_bits(&value);
                ExprInfo::new(
                    Value::Bits(BitList::from_bigint(&value, width, false)),
                    Constness::Constant,
                )
            }
            SyntaxKind::HEX | SyntaxKind::BIN | SyntaxKind::DEC => {
                let radix = match token.kind() {
                    SyntaxKind::HEX => 'h',
                    SyntaxKind::BIN => 'b',
                    SyntaxKind::DEC => 'd',
                    _ => unreachable!(),
                };
                self.parse_radix_literal(text, radix, range)
            }
            _ => ExprInfo::poison(),
        }
    }

    fn parse_radix_literal(&mut self, text: &str, marker: char, range: TextRange) -> ExprInfo {
        let Some(marker_index) = text.find(marker) else {
            return ExprInfo::poison();
        };
        let prefix = &text[..marker_index];
        let explicit_width = if prefix.is_empty() {
            None
        } else {
            match prefix.replace('_', "").parse::<u32>() {
                Ok(width) => Some(width),
                Err(_) => {
                    self.emit(
                        range,
                        Severity::Error,
                        INVALID_CONSTANT,
                        "Number width must fit in an integer",
                    );
                    return ExprInfo::poison();
                }
            }
        };
        let digits = &text[marker_index + 1..];
        let parsed = match marker {
            'h' => BitList::from_hex_digits(
                digits,
                explicit_width.unwrap_or_else(|| {
                    u32::try_from(
                        digits
                            .chars()
                            .filter(|ch| *ch != '_')
                            .count()
                            .saturating_mul(4),
                    )
                    .unwrap_or(u32::MAX)
                    .max(1)
                }),
                false,
            ),
            'b' => BitList::from_binary_digits(
                digits,
                explicit_width.unwrap_or_else(|| {
                    u32::try_from(digits.chars().filter(|ch| *ch != '_').count())
                        .unwrap_or(u32::MAX)
                        .max(1)
                }),
                false,
            ),
            'd' => {
                let clean = digits.replace('_', "");
                let natural_width = if clean.chars().any(|ch| matches!(ch, 'x' | 'X' | 'z' | 'Z')) {
                    u32::try_from(clean.len()).unwrap_or(u32::MAX).max(1)
                } else if let Some(value) = BigInt::parse_bytes(clean.as_bytes(), 10) {
                    BitList::minimum_bits(&value)
                } else {
                    1
                };
                BitList::from_decimal_digits(digits, explicit_width.unwrap_or(natural_width), false)
            }
            _ => None,
        };
        let Some(bits) = parsed else {
            self.emit(
                range,
                Severity::Error,
                INVALID_CONSTANT,
                "Invalid numeric literal",
            );
            return ExprInfo::poison();
        };

        let natural_width = match marker {
            'h' => u32::try_from(
                digits
                    .chars()
                    .filter(|ch| *ch != '_')
                    .count()
                    .saturating_mul(4),
            )
            .unwrap_or(u32::MAX),
            'b' => {
                u32::try_from(digits.chars().filter(|ch| *ch != '_').count()).unwrap_or(u32::MAX)
            }
            'd' => BigInt::parse_bytes(digits.replace('_', "").as_bytes(), 10)
                .map(|value| BitList::minimum_bits(&value))
                .unwrap_or_else(|| u32::try_from(digits.len()).unwrap_or(u32::MAX)),
            _ => 0,
        };
        if explicit_width.is_some_and(|width| natural_width > width) {
            self.emit(
                range,
                Severity::Warning,
                WIDTH_TRUNCATION,
                "Literal value is wider than its declared width and will be truncated",
            );
        }
        ExprInfo::new(Value::Bits(bits), Constness::Constant)
    }

    fn eval_string(&mut self, token: &str, range: TextRange) -> ExprInfo {
        let text = token
            .strip_prefix('"')
            .and_then(|text| text.strip_suffix('"'))
            .unwrap_or_default();
        let mut chars = unescape_string(text);
        // The last character is index 0, matching Labs and packed SystemVerilog strings.
        chars.reverse();
        if chars.is_empty() {
            self.emit(
                range,
                Severity::Error,
                INVALID_CONSTANT,
                "An empty string is not allowed",
            );
            return ExprInfo::poison();
        }
        ExprInfo::new(
            Value::Array(
                chars
                    .into_iter()
                    .map(|ch| {
                        Value::Bits(BitList::from_bigint(
                            &BigInt::from(ch as u32 & 0xff),
                            8,
                            false,
                        ))
                    })
                    .collect(),
            ),
            Constness::Constant,
        )
    }

    fn eval_struct_const(&mut self, value: &ast::StructConst) -> ExprInfo {
        let Some(struct_type_ast) = value.struct_type() else {
            return ExprInfo::poison();
        };
        let path: Vec<_> = struct_type_ast.names().map(|name| name.text()).collect();
        let Some(struct_type) = self.scope.resolve_struct(&path) else {
            self.emit(
                struct_type_ast.syntax().text_range(),
                Severity::Error,
                crate::codes::UNKNOWN_STRUCT,
                format!("Unknown struct type '{}'", path.join(".")),
            );
            return ExprInfo::poison();
        };
        let mut member_values = Vec::new();
        let mut constness = Constness::Constant;
        for member in value.members() {
            let Some(name) = member.name().map(|name| name.text()) else {
                continue;
            };
            let Some(definition) = struct_type.members.iter().find(|item| item.name == name) else {
                self.emit(
                    member.syntax().text_range(),
                    Severity::Error,
                    INVALID_DIMENSIONS,
                    format!("Unknown struct member '{name}'"),
                );
                continue;
            };
            let Some(expression) = member.value() else {
                continue;
            };
            let evaluated = self.evaluate(&expression);
            constness = constness.combine(evaluated.constness);
            if evaluated.is_poisoned() {
                continue;
            }
            let actual_width = evaluated.width();
            if !definition.width.can_assign(&actual_width) {
                self.emit(
                    expression.syntax().text_range(),
                    Severity::Error,
                    INVALID_DIMENSIONS,
                    format!("Struct member '{name}' has an incompatible width"),
                );
                continue;
            }
            if definition.width.will_truncate(&actual_width) {
                self.emit(
                    expression.syntax().text_range(),
                    Severity::Warning,
                    WIDTH_TRUNCATION,
                    format!("Struct member '{name}' will be truncated"),
                );
            }
            let resized = evaluated
                .value
                .resize(&definition.width)
                .unwrap_or(evaluated.value);
            member_values.push((name, resized));
        }
        for member in &struct_type.members {
            if !member_values.iter().any(|(name, _)| name == &member.name) {
                self.emit(
                    value.syntax().text_range(),
                    Severity::Error,
                    INVALID_DIMENSIONS,
                    format!("Missing struct member '{}'", member.name),
                );
            }
        }
        ExprInfo::new(Value::Struct(struct_type.id, member_values), constness)
    }

    fn eval_concat(&mut self, concat: &ast::ConcatExpr) -> ExprInfo {
        let elements: Vec<_> = concat.elements().collect();
        if elements.is_empty() {
            return ExprInfo::poison();
        }
        let infos: Vec<_> = elements
            .iter()
            .map(|expression| self.evaluate(expression))
            .collect();
        if infos.iter().any(ExprInfo::is_poisoned) {
            return ExprInfo::poison();
        }
        let widths: Vec<_> = infos.iter().map(ExprInfo::width).collect();
        let result_width = match concat_width(&widths) {
            Some(width) => width,
            None => {
                self.emit(
                    concat.syntax().text_range(),
                    Severity::Error,
                    INVALID_DIMENSIONS,
                    "Concatenated values must have compatible dimensions and cannot be structs",
                );
                return ExprInfo::poison();
            }
        };
        let value = if widths.iter().all(Width::is_simple) {
            let mut bits = Vec::new();
            for info in infos.iter().rev() {
                match &info.value {
                    Value::Bits(value) => bits.extend_from_slice(&value.bits),
                    Value::Undefined(_) => {
                        return ExprInfo::undefined(result_width, combined_constness(&infos));
                    }
                    _ => return ExprInfo::poison(),
                }
            }
            Value::Bits(BitList::new(bits, false))
        } else {
            // The last operand occupies the lowest indices, as with bit concatenation.
            let mut values = Vec::new();
            for info in infos.iter().rev() {
                match &info.value {
                    Value::Array(array) => values.extend(array.iter().cloned()),
                    Value::Undefined(_) => {
                        return ExprInfo::undefined(result_width, combined_constness(&infos));
                    }
                    _ => return ExprInfo::poison(),
                }
            }
            Value::Array(values)
        };
        ExprInfo::new(value, combined_constness(&infos))
    }

    fn eval_prefix(&mut self, prefix: &ast::PrefixExpr) -> ExprInfo {
        let Some(expression) = prefix.expr() else {
            return ExprInfo::poison();
        };
        let value = self.evaluate(&expression);
        if value.is_poisoned() {
            return ExprInfo::poison();
        }
        let operator = prefix.op();
        let constness = value.constness;
        match operator {
            Some(ast::PrefixOp::Invert) => value
                .value
                .invert()
                .map(|inverted| ExprInfo::new(inverted, constness))
                .unwrap_or_else(ExprInfo::poison),
            Some(ast::PrefixOp::Not) => match value.value {
                Value::Undefined(_) => ExprInfo::undefined(Width::Bits(1), constness),
                value => ExprInfo::new(
                    Value::Bits(BitList::new(vec![value.logical_truth().invert()], false)),
                    constness,
                ),
            },
            Some(ast::PrefixOp::Negate) => self.negate(
                value,
                prefix.syntax().text_range(),
                matches!(expression, ast::Expr::Literal(_)),
            ),
            Some(ast::PrefixOp::ReduceOr) => self.reduce(value, prefix.syntax().text_range(), 0),
            Some(ast::PrefixOp::ReduceAnd) => self.reduce(value, prefix.syntax().text_range(), 1),
            Some(ast::PrefixOp::ReduceXor) => self.reduce(value, prefix.syntax().text_range(), 2),
            None => ExprInfo::poison(),
        }
    }

    fn negate(&mut self, value: ExprInfo, range: TextRange, literal_operand: bool) -> ExprInfo {
        let width = value.width();
        if !width.is_simple() {
            self.emit(
                range,
                Severity::Error,
                INVALID_DIMENSIONS,
                "Only single-dimensional values can be negated",
            );
            return ExprInfo::poison();
        }
        let Width::Bits(width) = width else {
            return ExprInfo::undefined(Width::UnknownBits, value.constness);
        };
        match value.value {
            Value::Bits(bits) => match bits.to_bigint(bits.signed) {
                Some(number) => {
                    let negated = -number;
                    let result_width = if literal_operand && value.constness.is_known() {
                        width.max(BitList::minimum_bits(&negated))
                    } else {
                        width
                    };
                    ExprInfo::new(
                        Value::Bits(BitList::from_bigint(&negated, result_width, true)),
                        value.constness,
                    )
                }
                None => ExprInfo::new(
                    Value::Bits(BitList::new(vec![Bit::Bx; width as usize], true)),
                    value.constness,
                ),
            },
            Value::Undefined(_) => ExprInfo::undefined(Width::Bits(width), value.constness),
            _ => ExprInfo::poison(),
        }
    }

    fn reduce(&mut self, value: ExprInfo, range: TextRange, operator: u8) -> ExprInfo {
        let constness = value.constness;
        let reduced = match operator {
            0 => value.value.reduce_or(),
            1 => value.value.reduce_and(),
            _ => value.value.reduce_xor(),
        };
        match reduced {
            Some(value) => ExprInfo::new(value, constness),
            None => {
                self.emit(
                    range,
                    Severity::Error,
                    INVALID_DIMENSIONS,
                    "Reduction operators cannot be applied to structs",
                );
                ExprInfo::poison()
            }
        }
    }

    fn eval_binary(&mut self, expression: &ast::BinExpr) -> ExprInfo {
        let (Some(left_expr), Some(right_expr), Some(operator)) =
            (expression.lhs(), expression.rhs(), expression.op())
        else {
            return ExprInfo::poison();
        };
        let left = self.evaluate(&left_expr);
        let right = self.evaluate(&right_expr);
        if left.is_poisoned() || right.is_poisoned() {
            return ExprInfo::poison();
        }
        let range = expression.syntax().text_range();
        use ast::BinOp as Op;
        match operator {
            Op::Add | Op::Subtract => self.add_subtract(left, right, range, operator == Op::Add),
            Op::Multiply => self.multiply(left, right, range),
            Op::Divide => self.divide(left, right, range, right_expr.syntax().text_range()),
            Op::ShiftLeft | Op::ShiftLeftArithmetic | Op::ShiftRight | Op::ShiftRightArithmetic => {
                self.shift(left, right, range, operator)
            }
            Op::BitAnd | Op::BitOr | Op::BitXor => self.bitwise(left, right, range, operator),
            Op::LessThan
            | Op::GreaterThan
            | Op::GreaterEqual
            | Op::LessEqual
            | Op::Equal
            | Op::NotEqual => self.compare(left, right, range, operator),
            Op::LogicalAnd | Op::LogicalOr => self.logical(left, right, operator),
        }
    }

    fn add_subtract(
        &mut self,
        left: ExprInfo,
        right: ExprInfo,
        range: TextRange,
        add: bool,
    ) -> ExprInfo {
        if !self.require_simple(
            &left,
            &right,
            range,
            "Addition and subtraction require single-dimensional values",
        ) {
            return ExprInfo::poison();
        }
        let width = match (left.width(), right.width()) {
            (Width::Bits(left), Width::Bits(right)) => {
                Width::Bits(left.max(right).saturating_add(1))
            }
            _ => Width::UnknownBits,
        };
        let constness = left.constness.combine(right.constness);
        let signed = match (&left.value, &right.value) {
            (Value::Bits(left), Value::Bits(right)) => left.signed && right.signed,
            _ => false,
        };
        match (&left.value, &right.value, &width) {
            (Value::Bits(lhs), Value::Bits(rhs), Width::Bits(width)) => {
                match (lhs.to_bigint(signed), rhs.to_bigint(signed)) {
                    (Some(lhs), Some(rhs)) => {
                        let result = if add { lhs + rhs } else { lhs - rhs };
                        ExprInfo::new(
                            Value::Bits(BitList::from_bigint(&result, *width, signed)),
                            constness,
                        )
                    }
                    _ => ExprInfo::new(
                        Value::Bits(BitList::new(vec![Bit::Bx; *width as usize], signed)),
                        constness,
                    ),
                }
            }
            _ => ExprInfo::undefined(width, constness),
        }
    }

    fn multiply(&mut self, left: ExprInfo, right: ExprInfo, range: TextRange) -> ExprInfo {
        if !self.require_simple(
            &left,
            &right,
            range,
            "Multiplication requires single-dimensional values",
        ) {
            return ExprInfo::poison();
        }
        let width = match (left.width(), right.width()) {
            (Width::Bits(left), Width::Bits(right)) => left
                .checked_add(right)
                .map(Width::Bits)
                .unwrap_or(Width::UnknownBits),
            _ => Width::UnknownBits,
        };
        let constness = left.constness.combine(right.constness);
        let signed = match (&left.value, &right.value) {
            (Value::Bits(left), Value::Bits(right)) => left.signed && right.signed,
            _ => false,
        };
        match (&left.value, &right.value, &width) {
            (Value::Bits(lhs), Value::Bits(rhs), Width::Bits(width)) => {
                match (lhs.to_bigint(signed), rhs.to_bigint(signed)) {
                    (Some(lhs), Some(rhs)) => ExprInfo::new(
                        Value::Bits(BitList::from_bigint(&(lhs * rhs), *width, signed)),
                        constness,
                    ),
                    _ => ExprInfo::new(
                        Value::Bits(BitList::new(vec![Bit::Bx; *width as usize], signed)),
                        constness,
                    ),
                }
            }
            _ => ExprInfo::undefined(width, constness),
        }
    }

    fn divide(
        &mut self,
        left: ExprInfo,
        right: ExprInfo,
        range: TextRange,
        rhs_range: TextRange,
    ) -> ExprInfo {
        if !self.require_simple(
            &left,
            &right,
            range,
            "Division requires single-dimensional values",
        ) {
            return ExprInfo::poison();
        }
        let width = match left.width() {
            Width::Bits(width) => Width::Bits(width),
            _ => Width::UnknownBits,
        };
        let constness = left.constness.combine(right.constness);
        let signed = match (&left.value, &right.value) {
            (Value::Bits(left), Value::Bits(right)) => left.signed && right.signed,
            _ => false,
        };
        let right_number = right.value.to_bigint(signed);
        let power_of_two = right_number.as_ref().is_some_and(|value| {
            value.sign() != Sign::Minus
                && value > &BigInt::zero()
                && (value & (value - 1)) == BigInt::zero()
        });
        if constness == Constness::Dynamic
            && (right.constness == Constness::Dynamic || !power_of_two)
        {
            self.emit(
                rhs_range,
                Severity::Warning,
                INVALID_CONSTANT,
                "Division by a value other than a constant power of 2 may be inefficient",
            );
        }
        match (&left.value, &right.value, &width, right_number) {
            (Value::Bits(lhs), Value::Bits(_), Width::Bits(width), Some(divisor))
                if !divisor.is_zero() =>
            {
                if let Some(dividend) = lhs.to_bigint(signed) {
                    ExprInfo::new(
                        Value::Bits(BitList::from_bigint(&(dividend / divisor), *width, signed)),
                        constness,
                    )
                } else {
                    ExprInfo::new(
                        Value::Bits(BitList::new(vec![Bit::Bx; *width as usize], signed)),
                        constness,
                    )
                }
            }
            (Value::Undefined(_), _, _, _) | (_, Value::Undefined(_), _, _) => {
                ExprInfo::undefined(width, constness)
            }
            (_, _, Width::Bits(width), _) => ExprInfo::new(
                Value::Bits(BitList::new(vec![Bit::Bx; *width as usize], signed)),
                constness,
            ),
            _ => ExprInfo::undefined(width, constness),
        }
    }

    fn shift(
        &mut self,
        value: ExprInfo,
        amount: ExprInfo,
        range: TextRange,
        operator: ast::BinOp,
    ) -> ExprInfo {
        if !self.require_simple(
            &value,
            &amount,
            range,
            "Shift operators require single-dimensional values",
        ) {
            return ExprInfo::poison();
        }
        let Width::Bits(input_width) = value.width() else {
            return ExprInfo::undefined(
                Width::UnknownBits,
                value.constness.combine(amount.constness),
            );
        };
        let shift_value = amount.value.integer();
        let is_left = matches!(
            operator,
            ast::BinOp::ShiftLeft | ast::BinOp::ShiftLeftArithmetic
        );
        // Labs grows left shifts whenever the amount is a known number; a parameter amount
        // whose value is unknown leaves the generic width unknown.
        let constant_shift = amount.constness != Constness::Dynamic;
        if is_left && constant_shift && shift_value.is_none() {
            return ExprInfo::undefined(
                Width::UnknownBits,
                value.constness.combine(amount.constness),
            );
        }
        let shift_count = if constant_shift && shift_value.is_some() {
            match shift_value.as_ref().and_then(ToPrimitive::to_i32) {
                Some(count) if count >= 0 => count,
                Some(_) => {
                    self.emit(
                        range,
                        Severity::Error,
                        INVALID_CONSTANT,
                        "Shift amount must be greater than or equal to zero",
                    );
                    return ExprInfo::poison();
                }
                None => {
                    self.emit(
                        range,
                        Severity::Error,
                        INVALID_CONSTANT,
                        "Shift amount must fit into an integer",
                    );
                    return ExprInfo::poison();
                }
            }
        } else {
            0
        };
        let output_width = if is_left && constant_shift {
            match input_width.checked_add(shift_count as u32) {
                Some(width) => width,
                None => {
                    self.emit(
                        range,
                        Severity::Error,
                        INVALID_CONSTANT,
                        "Shift result width is too large",
                    );
                    return ExprInfo::poison();
                }
            }
        } else {
            input_width
        };
        let width = Width::Bits(output_width);
        let constness = value.constness.combine(amount.constness);
        let (Value::Bits(bits), Value::Bits(_)) = (&value.value, &amount.value) else {
            if matches!(value.value, Value::Undefined(_))
                || matches!(amount.value, Value::Undefined(_))
            {
                return ExprInfo::undefined(width, constness);
            }
            return ExprInfo::poison();
        };
        let Some(shift_number) = shift_value else {
            return ExprInfo::new(
                Value::Bits(BitList::new(vec![Bit::Bx; output_width as usize], false)),
                constness,
            );
        };
        let Some(shift_count) = shift_number.to_usize() else {
            return ExprInfo::new(
                Value::Bits(BitList::new(vec![Bit::Bx; output_width as usize], false)),
                constness,
            );
        };
        let arithmetic_right = operator == ast::BinOp::ShiftRightArithmetic && bits.signed;
        let fill = if arithmetic_right {
            bits.bits.last().copied().unwrap_or(Bit::B0)
        } else {
            Bit::B0
        };
        let result_bits = (0..output_width as usize)
            .map(|index| {
                if is_left {
                    index
                        .checked_sub(shift_count)
                        .and_then(|source| bits.bits.get(source).copied())
                        .unwrap_or(Bit::B0)
                } else {
                    index
                        .checked_add(shift_count)
                        .and_then(|source| bits.bits.get(source).copied())
                        .unwrap_or(fill)
                }
            })
            .collect();
        let signed = bits.signed
            && matches!(
                operator,
                ast::BinOp::ShiftLeftArithmetic | ast::BinOp::ShiftRightArithmetic
            );
        ExprInfo::new(Value::Bits(BitList::new(result_bits, signed)), constness)
    }

    fn bitwise(
        &mut self,
        left: ExprInfo,
        right: ExprInfo,
        range: TextRange,
        operator: ast::BinOp,
    ) -> ExprInfo {
        if !left.width().is_compatible_with(&right.width()) {
            self.emit(
                range,
                Severity::Error,
                INVALID_DIMENSIONS,
                "Bitwise operands must have matching dimensions",
            );
            return ExprInfo::poison();
        }
        let value = match operator {
            ast::BinOp::BitAnd => left.value.bitwise_and(&right.value),
            ast::BinOp::BitOr => left.value.bitwise_or(&right.value),
            _ => left.value.bitwise_xor(&right.value),
        };
        value
            .map(|value| ExprInfo::new(value, left.constness.combine(right.constness)))
            .unwrap_or_else(ExprInfo::poison)
    }

    fn compare(
        &mut self,
        left: ExprInfo,
        right: ExprInfo,
        range: TextRange,
        operator: ast::BinOp,
    ) -> ExprInfo {
        let equality = matches!(operator, ast::BinOp::Equal | ast::BinOp::NotEqual);
        let left_value = if equality {
            scalar_string_value(&left.value)
        } else {
            left.value.clone()
        };
        let right_value = if equality {
            scalar_string_value(&right.value)
        } else {
            right.value.clone()
        };
        let left_width = left_value.width();
        let right_width = right_value.width();
        let compatible = left_width.is_compatible_with(&right_width);
        if (!equality && (!left_width.is_simple() || !right_width.is_simple()))
            || (equality && !compatible)
        {
            self.emit(
                range,
                Severity::Error,
                INVALID_DIMENSIONS,
                "Comparison operands have incompatible dimensions",
            );
            return ExprInfo::poison();
        }
        let constness = left.constness.combine(right.constness);
        let result = if matches!(left_value, Value::Undefined(_))
            || matches!(right_value, Value::Undefined(_))
        {
            Bit::Bx
        } else if equality {
            let equal = equal_value(&left_value, &right_value);
            if operator == ast::BinOp::NotEqual {
                equal.invert()
            } else {
                equal
            }
        } else {
            let signed = matches!((&left_value, &right_value), (Value::Bits(lhs), Value::Bits(rhs)) if lhs.signed && rhs.signed);
            match (left_value.to_bigint(signed), right_value.to_bigint(signed)) {
                (Some(lhs), Some(rhs)) => {
                    let result = match operator {
                        ast::BinOp::LessThan => lhs < rhs,
                        ast::BinOp::GreaterThan => lhs > rhs,
                        ast::BinOp::LessEqual => lhs <= rhs,
                        ast::BinOp::GreaterEqual => lhs >= rhs,
                        _ => false,
                    };
                    if result { Bit::B1 } else { Bit::B0 }
                }
                _ => Bit::Bx,
            }
        };
        ExprInfo::new(Value::Bits(BitList::new(vec![result], false)), constness)
    }

    fn logical(&mut self, left: ExprInfo, right: ExprInfo, operator: ast::BinOp) -> ExprInfo {
        let constness = left.constness.combine(right.constness);
        let left = left.value.logical_truth();
        let right = right.value.logical_truth();
        let result = if operator == ast::BinOp::LogicalAnd {
            left.and(right)
        } else {
            left.or(right)
        };
        ExprInfo::new(Value::Bits(BitList::new(vec![result], false)), constness)
    }

    fn eval_ternary(&mut self, ternary: &ast::TernaryExpr) -> ExprInfo {
        let (Some(condition_expr), Some(then_expr), Some(else_expr)) = (
            ternary.condition(),
            ternary.then_expr(),
            ternary.else_expr(),
        ) else {
            return ExprInfo::poison();
        };
        let condition = self.evaluate(&condition_expr);
        let then_value = self.evaluate(&then_expr);
        let else_value = self.evaluate(&else_expr);
        if condition.is_poisoned() || then_value.is_poisoned() || else_value.is_poisoned() {
            return ExprInfo::poison();
        }
        if !condition.width().is_simple() {
            self.emit(
                condition_expr.syntax().text_range(),
                Severity::Error,
                INVALID_DIMENSIONS,
                "Ternary condition must be a simple value",
            );
            return ExprInfo::poison();
        }
        let Some(width) = then_value.width().merge(&else_value.width()) else {
            self.emit(
                ternary.syntax().text_range(),
                Severity::Error,
                INVALID_DIMENSIONS,
                "Ternary branches must have compatible dimensions",
            );
            return ExprInfo::poison();
        };
        let constness = condition
            .constness
            .combine(then_value.constness)
            .combine(else_value.constness);
        if matches!(condition.value, Value::Undefined(_)) {
            return ExprInfo::undefined(width, constness);
        }
        let selected = if condition.value.logical_truth() == Bit::B1 {
            (&then_value.value, &else_value.value)
        } else {
            (&else_value.value, &then_value.value)
        };
        let value =
            resize_ternary(selected.0, selected.1, &width).unwrap_or_else(|| selected.0.clone());
        ExprInfo::new(value, constness)
    }

    fn eval_array(&mut self, array: &ast::ArrayExpr) -> ExprInfo {
        let expressions: Vec<_> = array.elements().collect();
        if expressions.is_empty() {
            return ExprInfo::undefined(
                Width::UnknownArray(Box::new(Width::Unknown)),
                Constness::Constant,
            );
        }
        let infos: Vec<_> = expressions
            .iter()
            .map(|expression| self.evaluate(expression))
            .collect();
        if infos.iter().any(ExprInfo::is_poisoned) {
            return ExprInfo::poison();
        }
        let mut element_width = infos[0].width();
        for info in infos.iter().skip(1) {
            let other = info.width();
            if !element_width.is_compatible_with(&other) {
                self.emit(
                    array.syntax().text_range(),
                    Severity::Error,
                    INVALID_DIMENSIONS,
                    "Array elements must have matching dimensions",
                );
                return ExprInfo::poison();
            }
            element_width = element_width.merge(&other).unwrap_or(Width::Unknown);
        }
        // Array builders index from the last element, like `{a, b, c}` in SystemVerilog.
        let values = infos
            .iter()
            .rev()
            .map(|info| {
                info.value
                    .resize(&element_width)
                    .unwrap_or_else(|| info.value.clone())
            })
            .collect();
        let constness = combined_constness(&infos);
        ExprInfo::new(Value::Array(values), constness)
    }

    fn eval_dup(&mut self, dup: &ast::DupExpr) -> ExprInfo {
        let (Some(count_expr), Some(value_expr)) = (dup.lhs(), dup.rhs()) else {
            return ExprInfo::poison();
        };
        let count_info = self.evaluate(&count_expr);
        let value = self.evaluate(&value_expr);
        if value.is_poisoned() || count_info.is_poisoned() {
            return ExprInfo::poison();
        }
        if matches!(count_info.value, Value::Undefined(_)) {
            return ExprInfo::undefined(
                Width::Unknown,
                value.constness.combine(count_info.constness),
            );
        }
        let Some(count_value) = count_info.value.integer() else {
            self.emit(
                count_expr.syntax().text_range(),
                Severity::Error,
                INVALID_CONSTANT,
                "Duplication count must be a number without x or z values",
            );
            return ExprInfo::poison();
        };
        let Some(count) = count_value.to_i64() else {
            self.emit(
                count_expr.syntax().text_range(),
                Severity::Error,
                INVALID_CONSTANT,
                "Duplication count must fit in an integer",
            );
            return ExprInfo::poison();
        };
        if count <= 0 {
            self.emit(
                count_expr.syntax().text_range(),
                Severity::Error,
                INVALID_CONSTANT,
                "Duplication count must be greater than zero",
            );
            return ExprInfo::poison();
        }
        let Ok(count) = usize::try_from(count) else {
            self.emit(
                count_expr.syntax().text_range(),
                Severity::Error,
                INVALID_CONSTANT,
                "Duplication count is too large",
            );
            return ExprInfo::poison();
        };
        let width = duplicate_width(&value.width(), count);
        let duplicated = match &value.value {
            Value::Bits(bits) => {
                let Some(capacity) = bits.bits.len().checked_mul(count) else {
                    return ExprInfo::poison();
                };
                let mut output = Vec::new();
                if output.try_reserve_exact(capacity).is_err() {
                    self.emit(
                        dup.syntax().text_range(),
                        Severity::Error,
                        INVALID_CONSTANT,
                        "Duplication count is too large",
                    );
                    return ExprInfo::poison();
                }
                for _ in 0..count {
                    output.extend(bits.bits.iter().copied());
                }
                Value::Bits(BitList::new(output, bits.signed))
            }
            Value::Array(values) => {
                let Some(capacity) = values.len().checked_mul(count) else {
                    return ExprInfo::poison();
                };
                let mut output = Vec::new();
                if output.try_reserve_exact(capacity).is_err() {
                    self.emit(
                        dup.syntax().text_range(),
                        Severity::Error,
                        INVALID_CONSTANT,
                        "Duplication count is too large",
                    );
                    return ExprInfo::poison();
                }
                for _ in 0..count {
                    output.extend(values.iter().cloned());
                }
                Value::Array(output)
            }
            Value::Struct(_, _) => {
                self.emit(
                    dup.syntax().text_range(),
                    Severity::Error,
                    INVALID_DIMENSIONS,
                    "Struct values cannot be duplicated",
                );
                return ExprInfo::poison();
            }
            Value::Undefined(_) => return ExprInfo::undefined(width, value.constness),
        };
        ExprInfo::new(duplicated, value.constness.combine(count_info.constness))
    }

    fn require_simple(
        &mut self,
        left: &ExprInfo,
        right: &ExprInfo,
        range: TextRange,
        message: &str,
    ) -> bool {
        if left.is_poisoned() || right.is_poisoned() {
            return false;
        }
        if !left.width().is_simple() || !right.width().is_simple() {
            self.emit(range, Severity::Error, INVALID_DIMENSIONS, message);
            return false;
        }
        true
    }

    fn constant_integer(&mut self, info: &ExprInfo) -> Option<i64> {
        if !info.constness.is_known() {
            return None;
        }
        info.value.integer()?.to_i64()
    }

    fn apply_selection(&mut self, mut value: ExprInfo, selection: &ast::BitSelection) -> ExprInfo {
        if value.is_poisoned() {
            return value;
        }
        for index in selection.array_indices() {
            let Some(index_expr) = index.expr() else {
                return ExprInfo::poison();
            };
            let index_info = self.evaluate(&index_expr);
            if index_info.is_poisoned() {
                return ExprInfo::poison();
            }
            if !index_info.width().is_simple() && !index_info.width().is_unknown() {
                self.emit(
                    index_expr.syntax().text_range(),
                    Severity::Error,
                    INVALID_DIMENSIONS,
                    "Array index must be a simple value",
                );
                return ExprInfo::poison();
            }
            let index_value = if index_info.constness.is_known() {
                match self.constant_integer(&index_info) {
                    Some(index) => Some(index),
                    None if matches!(index_info.value, Value::Undefined(_)) => None,
                    None => {
                        self.emit(
                            index_expr.syntax().text_range(),
                            Severity::Error,
                            INVALID_CONSTANT,
                            "Array index must fit into an integer",
                        );
                        return ExprInfo::poison();
                    }
                }
            } else {
                None
            };
            let current_width = value.width();
            let selected = if current_width.is_simple() {
                selection::bit_index(&value.value, &current_width, index_value)
            } else {
                selection::array_index(&value.value, &current_width, index_value)
            };
            match selected {
                Ok((selected, _)) => {
                    value = ExprInfo::new(selected, value.constness.combine(index_info.constness))
                }
                Err(error) => {
                    return self.selection_error(value, error, index.syntax().text_range());
                }
            }
        }
        for selector in selection.const_selectors() {
            let expressions: Vec<_> = selector.exprs().collect();
            match expressions.as_slice() {
                [index_expr] => {
                    let index_info = self.evaluate(index_expr);
                    if !index_info.width().is_simple() && !index_info.width().is_unknown() {
                        self.emit(
                            index_expr.syntax().text_range(),
                            Severity::Error,
                            INVALID_DIMENSIONS,
                            "Bit index must be a simple value",
                        );
                        return ExprInfo::poison();
                    }
                    let index = if index_info.constness.is_known() {
                        self.constant_integer(&index_info)
                    } else {
                        None
                    };
                    if index_info.constness.is_known()
                        && !matches!(index_info.value, Value::Undefined(_))
                        && index.is_none()
                    {
                        self.emit(
                            index_expr.syntax().text_range(),
                            Severity::Error,
                            INVALID_CONSTANT,
                            "Bit index must fit into an integer",
                        );
                        return ExprInfo::poison();
                    }
                    match selection::bit_index(&value.value, &value.width(), index) {
                        Ok((selected, _)) => {
                            value = ExprInfo::new(
                                selected,
                                value.constness.combine(index_info.constness),
                            )
                        }
                        Err(error) => {
                            return self.selection_error(
                                value,
                                error,
                                selector.syntax().text_range(),
                            );
                        }
                    }
                }
                [high_expr, low_expr] => {
                    let high_info = self.evaluate(high_expr);
                    let low_info = self.evaluate(low_expr);
                    if (!high_info.width().is_simple() && !high_info.width().is_unknown())
                        || (!low_info.width().is_simple() && !low_info.width().is_unknown())
                    {
                        self.emit(
                            selector.syntax().text_range(),
                            Severity::Error,
                            INVALID_DIMENSIONS,
                            "Bit selection values must be simple",
                        );
                        return ExprInfo::poison();
                    }
                    let high = self
                        .constant_integer(&high_info)
                        .map(|index| normalize_bit_index(index, &value.width()));
                    let low = self
                        .constant_integer(&low_info)
                        .map(|index| normalize_bit_index(index, &value.width()));
                    if high_info.constness.is_known()
                        && !matches!(high_info.value, Value::Undefined(_))
                        && high.is_none()
                        || low_info.constness.is_known()
                            && !matches!(low_info.value, Value::Undefined(_))
                            && low.is_none()
                    {
                        self.emit(
                            selector.syntax().text_range(),
                            Severity::Error,
                            INVALID_CONSTANT,
                            "Bit selection must fit into an integer",
                        );
                        return ExprInfo::poison();
                    }
                    let result_width = match (high, low) {
                        (Some(high), Some(low)) if high >= low => {
                            u32::try_from(high - low + 1).ok()
                        }
                        (Some(_), Some(_)) => {
                            self.emit(selector.syntax().text_range(), Severity::Error, INVALID_BOUNDS, "Bit selection upper bound must be greater than or equal to its lower bound");
                            return ExprInfo::poison();
                        }
                        _ => None,
                    };
                    let low_index = low;
                    match selection::bit_range(
                        &value.value,
                        &value.width(),
                        low_index,
                        result_width,
                    ) {
                        Ok((selected, _)) => {
                            value = ExprInfo::new(
                                selected,
                                value
                                    .constness
                                    .combine(high_info.constness)
                                    .combine(low_info.constness),
                            )
                        }
                        Err(error) => {
                            return self.selection_error(
                                value,
                                error,
                                selector.syntax().text_range(),
                            );
                        }
                    }
                }
                _ => return ExprInfo::poison(),
            }
        }
        for selector in selection.fixed_width_selectors() {
            let expressions: Vec<_> = selector.exprs().collect();
            let [start_expr, size_expr] = expressions.as_slice() else {
                return ExprInfo::poison();
            };
            let start_info = self.evaluate(start_expr);
            let size_info = self.evaluate(size_expr);
            if !start_info.width().is_simple() && !start_info.width().is_unknown() {
                self.emit(
                    start_expr.syntax().text_range(),
                    Severity::Error,
                    INVALID_DIMENSIONS,
                    "Bit selector start must be a simple value",
                );
                return ExprInfo::poison();
            }
            if matches!(size_info.value, Value::Undefined(_)) {
                return ExprInfo::undefined(
                    Width::UnknownBits,
                    value.constness.combine(size_info.constness),
                );
            }
            let Some(size) = self
                .constant_integer(&size_info)
                .and_then(|size| u32::try_from(size).ok())
            else {
                self.emit(
                    size_expr.syntax().text_range(),
                    Severity::Error,
                    INVALID_CONSTANT,
                    "Fixed-width selector size must be a constant positive integer",
                );
                return ExprInfo::poison();
            };
            if size == 0 {
                self.emit(
                    size_expr.syntax().text_range(),
                    Severity::Error,
                    INVALID_CONSTANT,
                    "Fixed-width selector size must be greater than zero",
                );
                return ExprInfo::poison();
            }
            let start = if start_info.constness.is_known() {
                self.constant_integer(&start_info)
            } else {
                None
            };
            if start_info.constness.is_known()
                && !matches!(start_info.value, Value::Undefined(_))
                && start.is_none()
            {
                self.emit(
                    start_expr.syntax().text_range(),
                    Severity::Error,
                    INVALID_CONSTANT,
                    "Bit selector start must fit into an integer",
                );
                return ExprInfo::poison();
            }
            let start = start.map(|index| normalize_bit_index(index, &value.width()));
            let low = match (selector.direction().map(|token| token.kind()), start) {
                (Some(SyntaxKind::PLUS), Some(start)) => Some(start),
                (Some(SyntaxKind::MINUS), Some(start)) => start
                    .checked_sub(i64::from(size))
                    .and_then(|low| low.checked_add(1)),
                (_, None) => None,
                _ => None,
            };
            match selection::bit_range(&value.value, &value.width(), low, Some(size)) {
                Ok((selected, _)) => {
                    value = ExprInfo::new(
                        selected,
                        value
                            .constness
                            .combine(start_info.constness)
                            .combine(size_info.constness),
                    )
                }
                Err(error) => {
                    return self.selection_error(value, error, selector.syntax().text_range());
                }
            }
        }
        value
    }

    fn selection_error(
        &mut self,
        _value: ExprInfo,
        error: SelectionError,
        range: TextRange,
    ) -> ExprInfo {
        let message = match error {
            SelectionError::NotArray => "Selection applied to a value that is not an array",
            SelectionError::NotSimple => "Bit selection requires a simple value",
            SelectionError::OutOfBounds => "Selection is out of bounds",
            SelectionError::InvalidRange => "Invalid bit selection range",
        };
        self.emit(range, Severity::Error, INVALID_BOUNDS, message);
        ExprInfo::poison()
    }
}

fn concat_width(widths: &[Width]) -> Option<Width> {
    if widths.iter().all(Width::is_simple) {
        let mut total = 0u32;
        for width in widths {
            match width {
                Width::Bits(size) => total = total.checked_add(*size)?,
                Width::UnknownBits => return Some(Width::UnknownBits),
                _ => return None,
            }
        }
        return Some(Width::Bits(total));
    }
    let mut total = 0u32;
    let mut element_width: Option<Width> = None;
    for width in widths {
        let Width::Array(size, element) = width else {
            return None;
        };
        total = total.checked_add(*size)?;
        element_width = Some(match element_width {
            None => element.as_ref().clone(),
            Some(ref current) => current.merge(element)?,
        });
    }
    Some(Width::Array(total, Box::new(element_width?)))
}

fn resize_ternary(selected: &Value, other: &Value, width: &Width) -> Option<Value> {
    match (selected, other, width) {
        (Value::Bits(selected), Value::Bits(other), Width::Bits(width)) => {
            let mut selected = selected.clone();
            selected.signed &= other.signed;
            Some(Value::Bits(selected.resize(*width)))
        }
        (Value::Array(selected), Value::Array(other), Width::Array(size, element_width))
            if selected.len() == *size as usize && selected.len() == other.len() =>
        {
            Some(Value::Array(
                selected
                    .iter()
                    .zip(other)
                    .map(|(selected, other)| resize_ternary(selected, other, element_width))
                    .collect::<Option<Vec<_>>>()?,
            ))
        }
        _ => selected.resize(width),
    }
}

fn duplicate_width(width: &Width, count: usize) -> Width {
    match width {
        Width::Bits(size) => u32::try_from(count)
            .ok()
            .and_then(|count| size.checked_mul(count))
            .map(Width::Bits)
            .unwrap_or(Width::UnknownBits),
        Width::Array(size, element) => u32::try_from(count)
            .ok()
            .and_then(|count| size.checked_mul(count))
            .map(|size| Width::Array(size, element.clone()))
            .unwrap_or(Width::Unknown),
        Width::UnknownBits => Width::UnknownBits,
        Width::UnknownArray(element) => Width::UnknownArray(element.clone()),
        Width::Struct(_) | Width::Unknown => Width::Unknown,
    }
}

fn normalize_bit_index(index: i64, width: &Width) -> i64 {
    match width {
        Width::Bits(width) | Width::Array(width, _) if index < 0 => {
            i64::from(*width).saturating_add(index)
        }
        _ => index,
    }
}

fn combined_constness(infos: &[ExprInfo]) -> Constness {
    infos
        .iter()
        .map(|info| info.constness)
        .fold(Constness::Constant, Constness::combine)
}

fn equal_value(left: &Value, right: &Value) -> Bit {
    match (left, right) {
        (Value::Bits(left), Value::Bits(right)) => {
            if !left.is_number() || !right.is_number() {
                Bit::Bx
            } else if left.to_bigint(left.signed && right.signed)
                == right.to_bigint(left.signed && right.signed)
            {
                Bit::B1
            } else {
                Bit::B0
            }
        }
        (Value::Array(left), Value::Array(right)) if left.len() == right.len() => {
            let mut result = Bit::B1;
            for (left, right) in left.iter().zip(right) {
                match equal_value(left, right) {
                    Bit::B0 => return Bit::B0,
                    Bit::Bx | Bit::Bz => result = Bit::Bx,
                    Bit::B1 => {}
                }
            }
            result
        }
        (Value::Struct(left_id, left), Value::Struct(right_id, right)) if left_id == right_id => {
            if left.len() != right.len() {
                return Bit::B0;
            }
            let mut result = Bit::B1;
            for ((left_name, left), (right_name, right)) in left.iter().zip(right) {
                if left_name != right_name {
                    return Bit::B0;
                }
                match equal_value(left, right) {
                    Bit::B0 => return Bit::B0,
                    Bit::Bx | Bit::Bz => result = Bit::Bx,
                    Bit::B1 => {}
                }
            }
            result
        }
        (Value::Undefined(_), _) | (_, Value::Undefined(_)) => Bit::Bx,
        _ => Bit::B0,
    }
}

fn scalar_string_value(value: &Value) -> Value {
    match value {
        Value::Array(values) if values.len() == 1 => match &values[0] {
            Value::Bits(_) => values[0].clone(),
            _ => value.clone(),
        },
        _ => value.clone(),
    }
}

fn unescape_string(text: &str) -> Vec<char> {
    let mut result = Vec::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            result.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => result.push('\n'),
            Some('r') => result.push('\r'),
            Some('t') => result.push('\t'),
            Some('b') => result.push('\u{0008}'),
            Some('f') => result.push('\u{000c}'),
            Some('\\') => result.push('\\'),
            Some('"') => result.push('"'),
            Some('\'') => result.push('\''),
            Some(other) => result.push(other),
            None => result.push('\\'),
        }
    }
    result
}
