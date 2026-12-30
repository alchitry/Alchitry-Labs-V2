use alchitry_diagnostics::Severity;
use lucid_syntax::{SyntaxKind, ast};
use num_bigint::BigInt;
use num_traits::ToPrimitive;
use text_size::TextRange;

use crate::codes::{INVALID_CONSTANT, INVALID_DIMENSIONS, WIDTH_TRUNCATION};
use crate::value::{Bit, BitList, Constness, ExprInfo, Value, Width};

use super::{DiagnosticSink, EvalScope, Evaluator};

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
            ast::Expr::Call(call) => call
                .name()
                .and_then(|name| self.scope.resolve_call(&name.text()))
                .unwrap_or_else(ExprInfo::poison),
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
            Name(String, TextRange),
            Selection(ast::BitSelection),
        }

        let parts: Vec<_> = signal
            .syntax()
            .children()
            .filter_map(|child| {
                if let Some(name) = ast::Name::cast(child.clone()) {
                    Some(Part::Name(name.text(), name.syntax().text_range()))
                } else {
                    ast::BitSelection::cast(child).map(Part::Selection)
                }
            })
            .collect();
        let names: Vec<_> = parts
            .iter()
            .filter_map(|part| match part {
                Part::Name(name, _) => Some(name.clone()),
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
                if code == crate::codes::MISSING_DFF_SUFFIX {
                    for expression in crate::eval::select::signal_selection_exprs(signal) {
                        let _ = self.evaluate(&expression);
                    }
                }
            }
            return ExprInfo::poison();
        };
        for part in parts {
            match part {
                Part::Name(_, _) if resolved_names > 0 => resolved_names -= 1,
                Part::Name(name, name_range) => {
                    current = self.select_member(current, &name, name_range);
                }
                Part::Selection(selection) => {
                    if resolved_names > 0
                        && (current.constness.is_known()
                            || !matches!(
                                current.width(),
                                Width::Array(_, _) | Width::UnknownArray(_) | Width::Unknown
                            ))
                    {
                        self.emit(
                            selection.syntax().text_range(),
                            Severity::Error,
                            INVALID_DIMENSIONS,
                            "Bit selection '[...]' cannot be applied to a non-array namespace or instance. Remove the index.",
                        );
                        return ExprInfo::poison();
                    }
                    current = self.apply_selection(current, &selection);
                }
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
                        let available: Vec<_> = struct_type
                            .members
                            .iter()
                            .map(|m| m.name.as_str())
                            .collect();
                        self.emit(
                            range,
                            Severity::Error,
                            crate::codes::UNKNOWN_STRUCT_MEMBER,
                            format!(
                                "Unknown member '{member}' on struct '{}'. Available members: {}.",
                                struct_type.name,
                                available.join(", ")
                            ),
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
                    let available: Vec<_> = struct_type
                        .members
                        .iter()
                        .map(|m| m.name.as_str())
                        .collect();
                    self.emit(
                        range,
                        Severity::Error,
                        crate::codes::UNKNOWN_STRUCT_MEMBER,
                        format!(
                            "Unknown member '{member}' on struct '{}'. Available members: {}.",
                            struct_type.name,
                            available.join(", ")
                        ),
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
                    format!(
                        "Cannot access member '.{member}' on a non-struct value. Only structs, dffs ('.d'/'.q'), enums, globals, and module instances support '.' access."
                    ),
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
            SyntaxKind::REAL => {
                if !self.scope.is_hls() {
                    self.emit(
                        range,
                        Severity::Error,
                        INVALID_CONSTANT,
                        "Floating-point literals are only supported in HLS modules or inside '$fixed_point()' / '$c_fixed_point()' / '$f_fixed_point()'.",
                    );
                }
                ExprInfo::poison()
            }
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
        let (prefix, signed) = match text[..marker_index].strip_suffix('s') {
            Some(prefix) => (prefix, true),
            None => (&text[..marker_index], false),
        };
        let explicit_width = if prefix.is_empty() {
            None
        } else {
            match prefix
                .replace('_', "")
                .parse::<u32>()
                .ok()
                .filter(|&width| width <= super::MAX_EVAL_BITS)
            {
                Some(width) => Some(width),
                None => {
                    self.emit(
                        range,
                        Severity::Error,
                        INVALID_CONSTANT,
                        format!(
                            "Literal width exceeds the maximum supported width ({} bits).",
                            super::MAX_EVAL_BITS
                        ),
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
                signed,
            ),
            'b' => BitList::from_binary_digits(
                digits,
                explicit_width.unwrap_or_else(|| {
                    u32::try_from(digits.chars().filter(|ch| *ch != '_').count())
                        .unwrap_or(u32::MAX)
                        .max(1)
                }),
                signed,
            ),
            'd' => {
                let clean = digits.replace('_', "");
                let natural_width = if clean.chars().any(|ch| matches!(ch, 'x' | 'X' | 'z' | 'Z')) {
                    u32::try_from(clean.len()).unwrap_or(u32::MAX).max(1)
                } else if let Some(value) = BigInt::parse_bytes(clean.as_bytes(), 10) {
                    if signed {
                        BitList::minimum_signed_bits(&value)
                    } else {
                        BitList::minimum_bits(&value)
                    }
                } else {
                    1
                };
                BitList::from_decimal_digits(
                    digits,
                    explicit_width.unwrap_or(natural_width),
                    signed,
                )
            }
            _ => None,
        };
        let Some(bits) = parsed else {
            self.emit(
                range,
                Severity::Error,
                INVALID_CONSTANT,
                format!(
                    "Invalid numeric literal '{text}'. Check that all digits match the radix ('b' = 0/1/x/z, 'd' = 0-9/x/z, 'h' = 0-9/a-f/x/z)."
                ),
            );
            return ExprInfo::poison();
        };

        let natural_width = match marker {
            'h' => {
                let full_width = u32::try_from(
                    digits
                        .chars()
                        .filter(|ch| *ch != '_')
                        .count()
                        .saturating_mul(4),
                )
                .unwrap_or(u32::MAX);
                BitList::from_hex_digits(digits, full_width, false)
                    .and_then(|bits| bits.bits.iter().rposition(|bit| *bit != Bit::B0))
                    .map(|index| u32::try_from(index + 1).unwrap_or(u32::MAX))
                    .unwrap_or(0)
            }
            'b' => {
                u32::try_from(digits.chars().filter(|ch| *ch != '_').count()).unwrap_or(u32::MAX)
            }
            'd' => BigInt::parse_bytes(digits.replace('_', "").as_bytes(), 10)
                .map(|value| {
                    if signed {
                        BitList::minimum_signed_bits(&value)
                    } else {
                        BitList::minimum_bits(&value)
                    }
                })
                .unwrap_or_else(|| u32::try_from(digits.len()).unwrap_or(u32::MAX)),
            _ => 0,
        };
        if let Some(width) = explicit_width
            && natural_width > width
        {
            self.emit(
                range,
                Severity::Warning,
                WIDTH_TRUNCATION,
                format!(
                    "Literal '{text}' requires {natural_width} bits, which exceeds its declared {width}-bit width and will be truncated. Increase the width prefix or narrow the value."
                ),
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
                "Empty string literal \"\" is not allowed in hardware expressions. Use a non-empty string.",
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
                format!(
                    "Unknown struct type '{}'. Check the spelling or declare the struct in this module or a global block.",
                    path.join(".")
                ),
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
                let available: Vec<_> = struct_type
                    .members
                    .iter()
                    .map(|m| m.name.as_str())
                    .collect();
                self.emit(
                    member.syntax().text_range(),
                    Severity::Error,
                    INVALID_DIMENSIONS,
                    format!(
                        "Unknown member '{name}' on struct '{}'. Available members: {}.",
                        struct_type.name,
                        available.join(", ")
                    ),
                );
                continue;
            };
            let Some(expression) = member.value() else {
                continue;
            };
            let evaluated = self.evaluate(&expression);
            constness = constness.combine(evaluated.constness);
            if evaluated.is_poisoned() {
                member_values.push((name, Value::Undefined(definition.width.clone())));
                continue;
            }
            let actual_width = evaluated.width();
            if !definition.width.can_assign(&actual_width) {
                self.emit(
                    expression.syntax().text_range(),
                    Severity::Error,
                    INVALID_DIMENSIONS,
                    format!(
                        "Struct member '{name}' has an incompatible width ({actual_width} vs expected {}). Match the member's declared dimensions.",
                        definition.width
                    ),
                );
                continue;
            }
            if definition.width.will_truncate(&actual_width) {
                self.emit(
                    expression.syntax().text_range(),
                    Severity::Warning,
                    WIDTH_TRUNCATION,
                    format!(
                        "Struct member '{name}' value ({actual_width}) is wider than the member ({}) and will be truncated. Slice the desired bits or widen the member.",
                        definition.width
                    ),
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
                    format!(
                        "Missing required member '{}' in struct literal for '{}'. Add '.{}(...)' to initialize it.",
                        member.name, struct_type.name, member.name
                    ),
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
                    "Concatenation 'c{...}' requires operands with compatible dimensions (all flat bit vectors or arrays with matching element types) and cannot contain structs.",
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
            Some(ast::PrefixOp::Invert) => match value.value.invert() {
                Some(inverted) => ExprInfo::new(inverted, constness),
                None => {
                    self.emit(
                        prefix.syntax().text_range(),
                        Severity::Error,
                        INVALID_DIMENSIONS,
                        "Bitwise invert '~' cannot be applied to a struct. Invert individual members or flatten with '$flatten()' first.",
                    );
                    ExprInfo::poison()
                }
            },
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
                "Unary negation '-' only works on flat bit vectors, not multi-dimensional arrays or structs.",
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
                        width.max(BitList::minimum_signed_bits(&negated))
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
                    "Reduction operators ('|', '&', '^') cannot be applied to a struct. Flatten with '$flatten()' first.",
                );
                ExprInfo::poison()
            }
        }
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
                "Ternary condition must be a flat bit value, not an array or struct.",
            );
            return ExprInfo::poison();
        }
        let Some(width) = then_value.width().merge(&else_value.width()) else {
            self.emit(
                ternary.syntax().text_range(),
                Severity::Error,
                INVALID_DIMENSIONS,
                format!(
                    "Ternary branches have incompatible dimensions ({} vs {}). Ensure both branches have matching dimensions.",
                    then_value.width(),
                    else_value.width()
                ),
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
        let selected = match condition.value.logical_truth() {
            Bit::B1 => (&then_value.value, &else_value.value),
            Bit::B0 => (&else_value.value, &then_value.value),
            Bit::Bx | Bit::Bz => return ExprInfo::undefined(width, constness),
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
                    format!(
                        "Array literal elements must have matching dimensions (expected {element_width}, found {other})."
                    ),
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
        if !count_info.constness.is_known() {
            self.emit(
                count_expr.syntax().text_range(),
                Severity::Error,
                INVALID_CONSTANT,
                "Duplication count in 'Nx{...}' must be a compile-time constant integer.",
            );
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
                "Duplication count cannot contain 'x' or 'z' bits.",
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
                "Duplication count must be greater than zero.",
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
                let Some(capacity) = bits
                    .bits
                    .len()
                    .checked_mul(count)
                    .filter(|&total| total <= super::MAX_EVAL_BITS as usize)
                else {
                    self.emit(
                        dup.syntax().text_range(),
                        Severity::Error,
                        INVALID_CONSTANT,
                        "Duplication count is too large",
                    );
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
                    "Struct values cannot be duplicated directly with 'Nx{...}'. Use an array literal or flatten with '$flatten()' first.",
                );
                return ExprInfo::poison();
            }
            Value::Undefined(_) => return ExprInfo::undefined(width, value.constness),
        };
        ExprInfo::new(duplicated, value.constness.combine(count_info.constness))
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
    let mut unknown_outer = false;
    let mut element_width: Option<Width> = None;
    for width in widths {
        let element = match width {
            Width::Array(size, element) => {
                total = total.checked_add(*size)?;
                element
            }
            Width::UnknownArray(element) => {
                unknown_outer = true;
                element
            }
            _ => return None,
        };
        element_width = Some(match element_width {
            None => element.as_ref().clone(),
            Some(ref current) => current.merge(element)?,
        });
    }
    let element_width = element_width?;
    if unknown_outer {
        Some(Width::UnknownArray(Box::new(element_width)))
    } else {
        Some(Width::Array(total, Box::new(element_width)))
    }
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

fn combined_constness(infos: &[ExprInfo]) -> Constness {
    infos
        .iter()
        .map(|info| info.constness)
        .fold(Constness::Constant, Constness::combine)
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
