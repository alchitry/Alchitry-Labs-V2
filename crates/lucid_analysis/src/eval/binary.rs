use alchitry_diagnostics::Severity;
use lucid_syntax::ast;
use num_bigint::{BigInt, Sign};
use num_traits::{ToPrimitive, Zero};
use text_size::TextRange;

use crate::codes::{INVALID_CONSTANT, INVALID_DIMENSIONS};
use crate::value::{Bit, BitList, Constness, ExprInfo, Value, Width};

use super::{DiagnosticSink, Evaluator};

impl<S: DiagnosticSink> Evaluator<'_, S> {
    pub(crate) fn eval_binary(&mut self, expression: &ast::BinExpr) -> ExprInfo {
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
        self.eval_binary_op(
            left,
            right,
            operator,
            expression.syntax().text_range(),
            right_expr.syntax().text_range(),
        )
    }

    pub(crate) fn eval_binary_op(
        &mut self,
        left: ExprInfo,
        right: ExprInfo,
        operator: ast::BinOp,
        range: TextRange,
        rhs_range: TextRange,
    ) -> ExprInfo {
        use ast::BinOp as Op;
        match operator {
            Op::Add | Op::Subtract => self.add_subtract(left, right, range, operator == Op::Add),
            Op::Multiply => self.multiply(left, right, range),
            Op::Divide => self.divide(left, right, range, rhs_range),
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
            "Addition and subtraction require flat bit vectors, not multi-dimensional arrays or structs.",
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
            "Multiplication requires flat bit vectors, not multi-dimensional arrays or structs.",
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
            "Division requires flat bit vectors, not multi-dimensional arrays or structs.",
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
                "Division by a value other than a constant power of 2 synthesizes into expensive hardware logic. Consider right-shifting ('>>') by a power of 2 or using an HLS module.",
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
            "Shift operators require flat bit vectors, not multi-dimensional arrays or structs.",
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
                        "Shift amount must be greater than or equal to zero. Use the opposite shift operator instead of a negative amount.",
                    );
                    return ExprInfo::poison();
                }
                None => {
                    self.emit(
                        range,
                        Severity::Error,
                        INVALID_CONSTANT,
                        "Shift amount must fit in a 32-bit integer.",
                    );
                    return ExprInfo::poison();
                }
            }
        } else {
            0
        };
        let output_width = if is_left && constant_shift {
            match input_width
                .checked_add(shift_count as u32)
                .filter(|&width| width <= super::MAX_EVAL_BITS)
            {
                Some(width) => width,
                None => {
                    self.emit(
                        range,
                        Severity::Error,
                        INVALID_CONSTANT,
                        format!(
                            "Shift result width exceeds the maximum supported width ({} bits).",
                            super::MAX_EVAL_BITS
                        ),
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
        // Match SystemVerilog (IEEE 1800 §11.8.1): all four shift operators
        // (`<<`, `>>`, `<<<`, `>>>`) preserve the signedness of the left-hand operand;
        // logical right shift (`>>`) still zero-fills the MSBs while keeping the type signed.
        let signed = bits.signed;
        let Some(shift_number) = shift_value else {
            return ExprInfo::new(
                Value::Bits(BitList::new(vec![Bit::Bx; output_width as usize], signed)),
                constness,
            );
        };
        let Some(shift_count) = shift_number.to_usize() else {
            return ExprInfo::new(
                Value::Bits(BitList::new(vec![Bit::Bx; output_width as usize], signed)),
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
                format!(
                    "Bitwise operands must have matching dimensions (left is {}, right is {}).",
                    left.width(),
                    right.width()
                ),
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
                format!(
                    "Comparison operands have incompatible dimensions (left is {left_width}, right is {right_width})."
                ),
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
