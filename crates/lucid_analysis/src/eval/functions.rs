use alchitry_diagnostics::Severity;
use lucid_syntax::{SyntaxKind, ast};
use num_bigint::BigInt;
use num_traits::{One, ToPrimitive, Zero};

use crate::value::{Bit, BitList, Constness, ExprInfo, Value, Width};

use super::{DiagnosticSink, Evaluator};

enum FunctionArg {
    Value(ExprInfo),
    Real(f64),
}

impl FunctionArg {
    fn constness(&self) -> Constness {
        match self {
            Self::Value(value) => value.constness,
            Self::Real(_) => Constness::Constant,
        }
    }
}

impl<S: DiagnosticSink> Evaluator<'_, S> {
    pub(crate) fn eval_function(&mut self, call: &ast::FunctionCall) -> ExprInfo {
        let Some(token) = call.function_id() else {
            return ExprInfo::poison();
        };
        let name = token.text().strip_prefix('$').unwrap_or(token.text());
        if matches!(name, "tick" | "silent_tick" | "assert" | "print") {
            self.emit(
                call.syntax().text_range(),
                Severity::Error,
                "L0003",
                format!(
                    "Test-only built-in '${name}()' is not supported; use a Python testbench instead."
                ),
            );
            return ExprInfo::poison();
        }
        let expressions: Vec<_> = call.args().collect();
        if !valid_arg_count(name, expressions.len()) {
            self.emit(
                call.syntax().text_range(),
                Severity::Error,
                "L0204",
                format!(
                    "'${name}()' expected {}, but got {} argument(s).",
                    expected_arg_count_desc(name),
                    expressions.len()
                ),
            );
            return ExprInfo::poison();
        }
        if !is_builtin(name) {
            if !self.scope.has_function(name) {
                self.emit(
                    call.syntax().text_range(),
                    Severity::Error,
                    "L0112",
                    format!(
                        "Unknown built-in function '${name}'. Check the spelling (e.g. $clog2, $width, $resize, $flatten, $build, $reverse, $signed, $unsigned, $cdiv, $pow, $fixed_point, $is_sim)."
                    ),
                );
            }
            return ExprInfo::poison();
        }
        if matches!(
            name,
            "to_float" | "to_float16" | "to_bfloat" | "to_int" | "to_signed" | "to_fixed" | "sqrt"
        ) && !self.scope.is_hls()
        {
            self.emit(
                call.syntax().text_range(),
                Severity::Error,
                crate::codes::HLS_INVALID_FLOAT_OP,
                format!(
                    "'${name}()' is only supported inside 'hls module' or 'hls pipeline' blocks."
                ),
            );
            return ExprInfo::poison();
        }
        let mut args = Vec::with_capacity(expressions.len());
        for expression in &expressions {
            if matches!(
                name,
                "fixed_point"
                    | "c_fixed_point"
                    | "f_fixed_point"
                    | "to_float"
                    | "to_float16"
                    | "to_bfloat"
                    | "to_int"
                    | "to_signed"
                    | "to_fixed"
                    | "sqrt"
            ) && let Some(real) = real_literal(expression)
            {
                args.push(FunctionArg::Real(real));
            } else {
                args.push(FunctionArg::Value(self.evaluate(expression)));
            }
        }
        if args
            .iter()
            .any(|arg| matches!(arg, FunctionArg::Value(info) if info.is_poisoned()))
        {
            return ExprInfo::poison();
        }
        let input_constness = args
            .iter()
            .map(FunctionArg::constness)
            .fold(Constness::Constant, Constness::combine);
        let constness = match name {
            "clog2" | "pow" | "cdiv" | "fixed_point" | "c_fixed_point" | "f_fixed_point" => {
                input_constness.combine(Constness::Known)
            }
            "width" => Constness::Known,
            "is_sim" => Constness::Fixed,
            "to_float" | "to_float16" | "to_bfloat" | "to_int" | "to_signed" | "to_fixed"
            | "sqrt" => Constness::Dynamic,
            _ => input_constness,
        };
        let range = call.syntax().text_range();
        let require_scalar_arg0 = |this: &mut Self| -> bool {
            if let FunctionArg::Value(info) = &args[0]
                && !info.width().is_unknown()
                && !info.width().is_simple()
            {
                this.emit(
                    expressions[0].syntax().text_range(),
                    Severity::Error,
                    "L0201",
                    format!("'${name}()' requires a flat bit vector or scalar operand, not an array or struct."),
                );
                return false;
            }
            true
        };
        match name {
            "clog2" => self.clog2(&args, &expressions, range, constness),
            "pow" => self.pow(&args, &expressions, range, constness),
            "reverse" => self.reverse(&args, range, constness),
            "flatten" => self.flatten(&args, range, constness),
            "build" => self.build(&args, &expressions, range, constness),
            "signed" => self.signedness(&args, range, constness, true),
            "unsigned" => self.signedness(&args, range, constness, false),
            "cdiv" => self.cdiv(&args, &expressions, range, constness),
            "resize" => self.resize(&args, &expressions, range, constness),
            "width" => self.width(&args, &expressions, range, constness),
            "fixed_point" | "c_fixed_point" | "f_fixed_point" => {
                self.fixed_point(name, &args, &expressions, range, constness)
            }
            "to_float" => {
                if !require_scalar_arg0(self) {
                    return ExprInfo::poison();
                }
                crate::check::undefined_info(Width::Bits(32), true, Constness::Dynamic)
            }
            "to_float16" | "to_bfloat" => {
                if !require_scalar_arg0(self) {
                    return ExprInfo::poison();
                }
                crate::check::undefined_info(Width::Bits(16), true, Constness::Dynamic)
            }
            "to_int" | "to_signed" => {
                if !require_scalar_arg0(self) {
                    return ExprInfo::poison();
                }
                let signed = name == "to_signed";
                let bits = if args.len() == 2 {
                    let Some(bits) =
                        self.positive_arg(&args[1], expressions[1].syntax().text_range())
                    else {
                        return ExprInfo::poison();
                    };
                    bits
                } else {
                    32
                };
                crate::check::undefined_info(Width::Bits(bits), signed, Constness::Dynamic)
            }
            "to_fixed" => {
                if !require_scalar_arg0(self) {
                    return ExprInfo::poison();
                }
                let Some(int_bits) =
                    self.nonneg_arg(&args[1], expressions[1].syntax().text_range())
                else {
                    return ExprInfo::poison();
                };
                let Some(frac_bits) =
                    self.nonneg_arg(&args[2], expressions[2].syntax().text_range())
                else {
                    return ExprInfo::poison();
                };
                let total = int_bits.saturating_add(frac_bits);
                if total == 0 {
                    self.emit(
                        range,
                        Severity::Error,
                        crate::codes::HLS_INVALID_FIXED_TYPE,
                        "$to_fixed() total width (INT + FRAC) must be greater than zero",
                    );
                    return ExprInfo::poison();
                }
                crate::check::undefined_info(Width::Bits(total), true, Constness::Dynamic)
            }
            "sqrt" => {
                if !require_scalar_arg0(self) {
                    return ExprInfo::poison();
                }
                let width = match &args[0] {
                    FunctionArg::Value(info) => info.value.width(),
                    FunctionArg::Real(_) => Width::Bits(32),
                };
                crate::check::undefined_info(width, true, Constness::Dynamic)
            }
            "is_sim" => ExprInfo::new(
                Value::Bits(BitList::from_bigint(
                    &BigInt::from(u8::from(self.scope.is_sim())),
                    1,
                    false,
                )),
                Constness::Fixed,
            ),
            _ => ExprInfo::poison(),
        }
    }

    fn clog2(
        &mut self,
        args: &[FunctionArg],
        expressions: &[ast::Expr],
        _range: rowan::TextRange,
        constness: Constness,
    ) -> ExprInfo {
        let Some(value) = self.constant_arg(&args[0], expressions[0].syntax().text_range()) else {
            return ExprInfo::poison();
        };
        if value.sign() == num_bigint::Sign::Minus {
            self.emit(
                expressions[0].syntax().text_range(),
                Severity::Error,
                "L0202",
                "'$clog2()' argument must be greater than or equal to zero.",
            );
            return ExprInfo::poison();
        }
        let result = if value.is_zero() {
            BigInt::zero()
        } else {
            BigInt::from((&value - BigInt::one()).bits())
        };
        let width = BitList::minimum_bits(&result);
        ExprInfo::new(
            Value::Bits(BitList::from_bigint(&result, width, false)),
            constness,
        )
    }

    fn pow(
        &mut self,
        args: &[FunctionArg],
        expressions: &[ast::Expr],
        range: rowan::TextRange,
        constness: Constness,
    ) -> ExprInfo {
        let Some(base) = self.constant_arg(&args[0], expressions[0].syntax().text_range()) else {
            return ExprInfo::poison();
        };
        let Some(exponent) = self.constant_arg(&args[1], expressions[1].syntax().text_range())
        else {
            return ExprInfo::poison();
        };
        if exponent.sign() == num_bigint::Sign::Minus {
            self.emit(
                expressions[1].syntax().text_range(),
                Severity::Error,
                "L0202",
                "'$pow()' exponent must be greater than or equal to zero.",
            );
            return ExprInfo::poison();
        }
        let Some(exponent) = exponent.to_u32() else {
            self.emit(
                expressions[1].syntax().text_range(),
                Severity::Error,
                "L0202",
                "$pow() exponent must fit in 32 bits",
            );
            return ExprInfo::poison();
        };
        if exponent > super::MAX_EVAL_BITS
            || (base.bits() > 1
                && base.bits().saturating_mul(u64::from(exponent))
                    > u64::from(super::MAX_EVAL_BITS))
        {
            self.emit(
                range,
                Severity::Error,
                "L0202",
                "$pow() result is too large to evaluate",
            );
            return ExprInfo::poison();
        }
        let result = base.pow(exponent);
        let signed = result.sign() == num_bigint::Sign::Minus;
        let width = BitList::minimum_bits(&result);
        ExprInfo::new(
            Value::Bits(BitList::from_bigint(&result, width, signed)),
            constness,
        )
    }

    fn reverse(
        &mut self,
        args: &[FunctionArg],
        range: rowan::TextRange,
        constness: Constness,
    ) -> ExprInfo {
        let FunctionArg::Value(value) = &args[0] else {
            return ExprInfo::poison();
        };
        if !value.width().is_simple() && !value.width().is_array() {
            self.emit(
                range,
                Severity::Error,
                "L0204",
                "'$reverse()' requires a flat bit vector or array, not a struct.",
            );
            return ExprInfo::poison();
        }
        match &value.value {
            Value::Bits(bits) => ExprInfo::new(
                Value::Bits(BitList::new(
                    bits.bits.iter().rev().copied().collect(),
                    bits.signed,
                )),
                constness,
            ),
            Value::Undefined(width) => ExprInfo::undefined(width.clone(), constness),
            Value::Array(values) => ExprInfo::new(
                Value::Array(values.iter().rev().cloned().collect()),
                constness,
            ),
            _ => ExprInfo::poison(),
        }
    }

    fn flatten(
        &mut self,
        args: &[FunctionArg],
        _range: rowan::TextRange,
        constness: Constness,
    ) -> ExprInfo {
        let FunctionArg::Value(value) = &args[0] else {
            return ExprInfo::poison();
        };
        let Some(bit_width) = flattened_bit_count(&value.width(), self.scope)
            .and_then(|width| u32::try_from(width).ok())
        else {
            return ExprInfo::undefined(Width::UnknownBits, constness);
        };
        match flatten_value(&value.value, self.scope) {
            Some(bits) => ExprInfo::new(Value::Bits(BitList::new(bits, false)), constness),
            None => ExprInfo::undefined(Width::Bits(bit_width), constness),
        }
    }

    fn build(
        &mut self,
        args: &[FunctionArg],
        expressions: &[ast::Expr],
        range: rowan::TextRange,
        constness: Constness,
    ) -> ExprInfo {
        let FunctionArg::Value(value) = &args[0] else {
            return ExprInfo::poison();
        };
        let bits = match &value.value {
            Value::Bits(bits) => Some(bits),
            Value::Undefined(Width::Bits(_)) => None,
            Value::Undefined(Width::UnknownBits) => None,
            _ => {
                self.emit(
                    range,
                    Severity::Error,
                    "L0204",
                    "'$build()' requires a flat bit vector as its first argument. Flatten arrays or structs with '$flatten()' first.",
                );
                return ExprInfo::poison();
            }
        };
        let mut dimensions = Vec::new();
        let mut factor = 1u64;
        for (index, arg) in args.iter().enumerate().skip(1) {
            let Some(raw_dimension) =
                self.constant_arg(arg, expressions[index].syntax().text_range())
            else {
                if matches!(arg, FunctionArg::Value(info) if matches!(info.value, Value::Undefined(_)))
                {
                    return ExprInfo::undefined(Width::Unknown, constness);
                }
                return ExprInfo::poison();
            };
            let Some(dimension) = raw_dimension.to_u32() else {
                self.emit(
                    expressions[index].syntax().text_range(),
                    Severity::Error,
                    "L0202",
                    "$build() dimensions must be positive 32-bit constants",
                );
                return ExprInfo::poison();
            };
            if dimension == 0 {
                self.emit(
                    expressions[index].syntax().text_range(),
                    Severity::Error,
                    "L0202",
                    "$build() dimensions must be greater than zero",
                );
                return ExprInfo::poison();
            }
            factor = match factor.checked_mul(u64::from(dimension)) {
                Some(factor) => factor,
                None => {
                    self.emit(
                        range,
                        Severity::Error,
                        "L0202",
                        "$build() dimensions are too large",
                    );
                    return ExprInfo::poison();
                }
            };
            dimensions.push(dimension);
        }
        let input_width = match value.width() {
            Width::Bits(width) => Some(width),
            Width::UnknownBits => None,
            _ => None,
        };
        if input_width.is_some_and(|width| u64::from(width) % factor != 0) {
            self.emit(
                range,
                Severity::Error,
                "L0204",
                format!(
                    "'$build()' dimensions (product {factor}) must evenly divide the input bit width ({}).",
                    input_width.unwrap_or_default()
                ),
            );
            return ExprInfo::poison();
        }
        let Some(bits) = bits else {
            return ExprInfo::undefined(
                input_width
                    .map(|width| build_width(&dimensions, width))
                    .unwrap_or_else(|| build_unknown_width(&dimensions)),
                constness,
            );
        };
        let built = build_bits(&bits.bits, &dimensions)
            .unwrap_or_else(|| Value::Undefined(build_width(&dimensions, bits.width())));
        ExprInfo::new(built, constness)
    }

    fn signedness(
        &mut self,
        args: &[FunctionArg],
        range: rowan::TextRange,
        constness: Constness,
        signed: bool,
    ) -> ExprInfo {
        let FunctionArg::Value(value) = &args[0] else {
            return ExprInfo::poison();
        };
        if !value.width().is_simple() {
            self.emit(
                range,
                Severity::Error,
                "L0204",
                "'$signed()' and '$unsigned()' only accept flat bit vectors, not multi-dimensional arrays or structs.",
            );
            return ExprInfo::poison();
        }
        match &value.value {
            Value::Bits(bits) => ExprInfo::new(
                Value::Bits(BitList::new(bits.bits.clone(), signed)),
                constness,
            ),
            Value::Undefined(width) => ExprInfo::undefined(width.clone(), constness),
            _ => ExprInfo::poison(),
        }
    }

    fn cdiv(
        &mut self,
        args: &[FunctionArg],
        expressions: &[ast::Expr],
        _range: rowan::TextRange,
        constness: Constness,
    ) -> ExprInfo {
        let signed = matches!(
            (&args[0], &args[1]),
            (FunctionArg::Value(numerator), FunctionArg::Value(denominator))
                if matches!(
                    (&numerator.value, &denominator.value),
                    (Value::Bits(numerator), Value::Bits(denominator))
                        if numerator.signed && denominator.signed
                )
        );
        let Some(numerator) = self.constant_arg_with_signed(
            &args[0],
            expressions[0].syntax().text_range(),
            Some(signed),
        ) else {
            return ExprInfo::poison();
        };
        let Some(denominator) = self.constant_arg_with_signed(
            &args[1],
            expressions[1].syntax().text_range(),
            Some(signed),
        ) else {
            return ExprInfo::poison();
        };
        if denominator.is_zero() {
            self.emit(
                expressions[1].syntax().text_range(),
                Severity::Error,
                "L0202",
                "'$cdiv()' divisor cannot be zero.",
            );
            return ExprInfo::poison();
        }
        let quotient = &numerator / &denominator;
        let remainder = &numerator % &denominator;
        let result = if remainder.is_zero() {
            quotient
        } else if numerator.sign() == denominator.sign() {
            quotient + 1
        } else {
            quotient
        };
        let width = BitList::minimum_bits(&result).saturating_add(u32::from(
            signed && result.sign() != num_bigint::Sign::Minus,
        ));
        ExprInfo::new(
            Value::Bits(BitList::from_bigint(&result, width, signed)),
            constness,
        )
    }

    fn resize(
        &mut self,
        args: &[FunctionArg],
        expressions: &[ast::Expr],
        range: rowan::TextRange,
        constness: Constness,
    ) -> ExprInfo {
        let FunctionArg::Value(value) = &args[0] else {
            return ExprInfo::poison();
        };
        let Some(raw_size) = self.constant_arg(&args[1], expressions[1].syntax().text_range())
        else {
            if matches!(&args[1], FunctionArg::Value(info) if matches!(info.value, Value::Undefined(_)))
            {
                return ExprInfo::undefined(Width::Unknown, constness);
            }
            return ExprInfo::poison();
        };
        let Some(size) = raw_size.to_u32() else {
            self.emit(
                expressions[1].syntax().text_range(),
                Severity::Error,
                "L0202",
                "$resize() size must fit in 32 bits",
            );
            return ExprInfo::poison();
        };
        if size == 0 || size > super::MAX_EVAL_BITS {
            self.emit(
                expressions[1].syntax().text_range(),
                Severity::Error,
                "L0202",
                if size == 0 {
                    "$resize() size must be greater than zero"
                } else {
                    "$resize() size is too large to evaluate"
                },
            );
            return ExprInfo::poison();
        }
        if !value.width().is_simple() && !matches!(value.width(), Width::Unknown) {
            self.emit(
                range,
                Severity::Error,
                "L0204",
                "'$resize()' only accepts a flat bit vector, not a multi-dimensional array or struct.",
            );
            return ExprInfo::poison();
        }
        match &value.value {
            Value::Bits(bits) => ExprInfo::new(Value::Bits(bits.resize(size)), constness),
            Value::Undefined(_) => ExprInfo::undefined(Width::Bits(size), constness),
            _ => ExprInfo::poison(),
        }
    }

    fn width(
        &mut self,
        args: &[FunctionArg],
        expressions: &[ast::Expr],
        range: rowan::TextRange,
        constness: Constness,
    ) -> ExprInfo {
        let FunctionArg::Value(value) = &args[0] else {
            return ExprInfo::poison();
        };
        let dimensions = width_dimensions(&value.width());
        if args.len() > 1 {
            let dimension = match &args[1] {
                FunctionArg::Value(info) => info
                    .value
                    .integer()
                    .and_then(|dimension| dimension.to_usize()),
                FunctionArg::Real(_) => None,
            };
            let selectors = dimension
                .filter(|dimension| *dimension <= dimensions.len())
                .map(|dimension| "[0]".repeat(dimension))
                .unwrap_or_else(|| "[0]…".to_owned());
            let expression = expressions[0].syntax().text().to_string();
            self.emit(
                expressions[1].syntax().text_range(),
                Severity::Warning,
                crate::codes::WIDTH_DIMENSION_DEPRECATED,
                format!(
                    "The dimensional argument for $width() is deprecated. This will be an error in a future release.\n\nConsider replacing this with \"$width({expression}{selectors})\""
                ),
            );
        }
        if args.len() == 1 {
            let width = match value.width() {
                Width::Bits(width) => width,
                Width::Array(size, _) => size,
                Width::Struct(_) => {
                    self.emit(
                        expressions[0].syntax().text_range(),
                        Severity::Error,
                        "L0204",
                        "'$width()' does not accept struct values. Access a member or use '$width($flatten(...))' for total bit width.",
                    );
                    return ExprInfo::poison();
                }
                Width::UnknownBits | Width::UnknownArray(_) | Width::Unknown => {
                    return ExprInfo::undefined(Width::UnknownBits, constness);
                }
            };
            return int_result(BigInt::from(width), constness);
        }
        let Some(raw_index) = self.constant_arg(&args[1], expressions[1].syntax().text_range())
        else {
            if matches!(&args[1], FunctionArg::Value(info) if matches!(info.value, Value::Undefined(_)))
            {
                return ExprInfo::undefined(Width::UnknownBits, constness);
            }
            return ExprInfo::poison();
        };
        let Some(index) = raw_index.to_usize() else {
            self.emit(
                expressions[1].syntax().text_range(),
                Severity::Error,
                "L0202",
                "$width() dimension index must be a non-negative integer",
            );
            return ExprInfo::poison();
        };
        let mut current = value.width();
        for _ in 0..index {
            match current {
                Width::Array(_, element) | Width::UnknownArray(element) => current = *element,
                Width::Unknown => return ExprInfo::undefined(Width::UnknownBits, constness),
                _ => {
                    self.emit(
                        range,
                        Severity::Error,
                        "L0203",
                        format!(
                            "'$width()' dimension index {index} is out of range for this value (it has fewer dimensions)."
                        ),
                    );
                    return ExprInfo::poison();
                }
            }
        }
        match current {
            Width::Bits(width) | Width::Array(width, _) => {
                int_result(BigInt::from(width), constness)
            }
            Width::UnknownBits | Width::UnknownArray(_) | Width::Unknown => {
                ExprInfo::undefined(Width::UnknownBits, constness)
            }
            Width::Struct(_) => {
                self.emit(
                    range,
                    Severity::Error,
                    "L0204",
                    "'$width()' does not accept struct values. Access a member or use '$width($flatten(...))' for total bit width.",
                );
                ExprInfo::poison()
            }
        }
    }

    /// Mirrors Labs' `ExprParser` fixed-point functions: the second argument is the total
    /// width, and the result is signed only when the rounded value is negative.
    fn fixed_point(
        &mut self,
        name: &str,
        args: &[FunctionArg],
        expressions: &[ast::Expr],
        range: rowan::TextRange,
        constness: Constness,
    ) -> ExprInfo {
        if let FunctionArg::Value(info) = &args[0]
            && !info.constness.is_known()
        {
            self.emit(
                expressions[0].syntax().text_range(),
                Severity::Error,
                "L0202",
                "Fixed-point value must be constant",
            );
            return ExprInfo::poison();
        }
        let number = match &args[0] {
            FunctionArg::Real(value) => *value,
            FunctionArg::Value(value) => match value.value.integer() {
                Some(value) => value.to_f64().unwrap_or(f64::NAN),
                None => f64::NAN,
            },
        };
        let Some(total_size) = self.constant_arg(&args[1], expressions[1].syntax().text_range())
        else {
            if matches!(&args[1], FunctionArg::Value(info) if matches!(info.value, Value::Undefined(_)))
            {
                return ExprInfo::undefined(Width::UnknownBits, constness);
            }
            return ExprInfo::poison();
        };
        let Some(width) = total_size.to_u32() else {
            self.emit(
                expressions[1].syntax().text_range(),
                Severity::Error,
                "L0202",
                "Fixed-point width must fit in 32 bits",
            );
            return ExprInfo::poison();
        };
        if width == 0 || width > super::MAX_EVAL_BITS {
            self.emit(
                expressions[1].syntax().text_range(),
                Severity::Error,
                "L0202",
                if width == 0 {
                    "Fixed-point width must be greater than zero"
                } else {
                    "Fixed-point width is too large to evaluate"
                },
            );
            return ExprInfo::poison();
        }
        let Some(fraction_size) = self.constant_arg(&args[2], expressions[2].syntax().text_range())
        else {
            if matches!(&args[2], FunctionArg::Value(info) if matches!(info.value, Value::Undefined(_)))
            {
                return ExprInfo::undefined(Width::Bits(width), constness);
            }
            return ExprInfo::poison();
        };
        let Some(fractional_bits) = fraction_size.to_u32().filter(|bits| *bits <= width) else {
            self.emit(
                expressions[2].syntax().text_range(),
                Severity::Error,
                "L0202",
                "Fixed-point fractional width must be between zero and the total width",
            );
            return ExprInfo::poison();
        };
        if matches!(&args[0], FunctionArg::Value(info) if matches!(info.value, Value::Undefined(_)))
        {
            return ExprInfo::undefined(Width::Bits(width), constness);
        }
        if !number.is_finite() {
            self.emit(
                expressions[0].syntax().text_range(),
                Severity::Error,
                "L0202",
                "Fixed-point value must be a finite number",
            );
            return ExprInfo::poison();
        }
        let adjusted = number * 2f64.powi(i32::try_from(fractional_bits).unwrap_or(i32::MAX));
        let (ceiling, floor) = (adjusted.ceil(), adjusted.floor());
        let scaled = match name {
            "c_fixed_point" => ceiling,
            "f_fixed_point" => floor,
            // Nearest, with ties rounding up, exactly as Labs compares the two errors.
            _ if (adjusted - floor).abs() < (adjusted - ceiling).abs() => floor,
            _ => ceiling,
        };
        if !scaled.is_finite() || scaled < i128::MIN as f64 || scaled >= 2f64.powi(127) {
            self.emit(
                range,
                Severity::Error,
                "L0202",
                "Fixed-point value is out of range",
            );
            return ExprInfo::poison();
        }
        let value = BigInt::from(scaled as i128);
        let signed = value.sign() == num_bigint::Sign::Minus;
        if BitList::minimum_bits(&value) > width {
            self.emit(
                range,
                Severity::Warning,
                "L0202",
                format!(
                    "Fixed-point value is too large to fit in {width} bits and will be truncated. Increase the total width or reduce the value."
                ),
            );
        }
        ExprInfo::new(
            Value::Bits(BitList::from_bigint(&value, width, signed)),
            constness,
        )
    }

    fn constant_arg(&mut self, arg: &FunctionArg, range: rowan::TextRange) -> Option<BigInt> {
        self.constant_arg_with_signed(arg, range, None)
    }

    fn constant_arg_with_signed(
        &mut self,
        arg: &FunctionArg,
        range: rowan::TextRange,
        signed: Option<bool>,
    ) -> Option<BigInt> {
        let FunctionArg::Value(info) = arg else {
            self.emit(
                range,
                Severity::Error,
                "L0202",
                "This function argument must be a number",
            );
            return None;
        };
        if !info.constness.is_known() {
            self.emit(
                range,
                Severity::Error,
                "L0202",
                "Argument must be a compile-time constant (literal, const, or parameter).",
            );
            return None;
        }
        if matches!(info.value, Value::Undefined(_)) {
            return None;
        }
        let value = match signed {
            Some(signed) => info.value.as_bigint(signed),
            None => info.value.integer(),
        };
        match value {
            Some(value) => Some(value),
            None => {
                self.emit(
                    range,
                    Severity::Error,
                    "L0202",
                    "Function argument must be a number without x or z bits",
                );
                None
            }
        }
    }

    fn positive_arg(&mut self, arg: &FunctionArg, range: rowan::TextRange) -> Option<u32> {
        let value = self.constant_arg(arg, range)?;
        let bits = value.to_u32().filter(|&v| v > 0);
        if bits.is_none() {
            self.emit(
                range,
                Severity::Error,
                "L0202",
                "Width argument must be a positive constant integer",
            );
        }
        bits
    }

    fn nonneg_arg(&mut self, arg: &FunctionArg, range: rowan::TextRange) -> Option<u32> {
        let value = self.constant_arg(arg, range)?;
        let bits = value.to_u32();
        if bits.is_none() {
            self.emit(
                range,
                Severity::Error,
                "L0202",
                "Width argument must be a non-negative constant integer",
            );
        }
        bits
    }
}

fn is_builtin(name: &str) -> bool {
    matches!(
        name,
        "clog2"
            | "pow"
            | "reverse"
            | "flatten"
            | "build"
            | "signed"
            | "unsigned"
            | "cdiv"
            | "resize"
            | "width"
            | "fixed_point"
            | "c_fixed_point"
            | "f_fixed_point"
            | "to_float"
            | "to_float16"
            | "to_bfloat"
            | "to_int"
            | "to_signed"
            | "to_fixed"
            | "sqrt"
            | "is_sim"
    )
}

fn valid_arg_count(name: &str, count: usize) -> bool {
    match name {
        "clog2" | "reverse" | "flatten" | "signed" | "unsigned" | "to_float" | "to_float16"
        | "to_bfloat" | "sqrt" => count == 1,
        "pow" | "cdiv" | "resize" => count == 2,
        "build" => count >= 2,
        "width" | "to_int" | "to_signed" => count == 1 || count == 2,
        "fixed_point" | "c_fixed_point" | "f_fixed_point" | "to_fixed" => count == 3,
        "is_sim" | "tick" | "silent_tick" => count == 0,
        "assert" => count == 1,
        "print" => true,
        _ => true,
    }
}

fn expected_arg_count_desc(name: &str) -> &'static str {
    match name {
        "clog2" | "reverse" | "flatten" | "signed" | "unsigned" | "to_float" | "to_float16"
        | "to_bfloat" | "sqrt" | "assert" => "1 argument",
        "pow" | "cdiv" | "resize" => "2 arguments",
        "build" => "at least 2 arguments (value, dim1, ...)",
        "width" | "to_int" | "to_signed" => "1 or 2 arguments",
        "fixed_point" | "c_fixed_point" | "f_fixed_point" | "to_fixed" => "3 arguments",
        "is_sim" | "tick" | "silent_tick" => "0 arguments",
        _ => "a valid number of arguments",
    }
}

fn real_literal(expression: &ast::Expr) -> Option<f64> {
    fn eval_real(expr: &ast::Expr) -> Option<(f64, bool)> {
        match expr {
            ast::Expr::Literal(literal) => {
                let token = literal.token()?;
                match token.kind() {
                    SyntaxKind::REAL => Some((token.text().replace('_', "").parse().ok()?, true)),
                    SyntaxKind::INT => Some((token.text().replace('_', "").parse().ok()?, false)),
                    _ => None,
                }
            }
            ast::Expr::Group(group) => eval_real(&group.expr()?),
            ast::Expr::Prefix(prefix) if matches!(prefix.op(), Some(ast::PrefixOp::Negate)) => {
                let (v, saw_real) = eval_real(&prefix.expr()?)?;
                Some((-v, saw_real))
            }
            ast::Expr::Bin(bin) => {
                let mut exprs = bin.exprs();
                let (l, l_real) = eval_real(&exprs.next()?)?;
                let (r, r_real) = eval_real(&exprs.next()?)?;
                let v = match bin.op()? {
                    ast::BinOp::Add => l + r,
                    ast::BinOp::Subtract => l - r,
                    ast::BinOp::Multiply => l * r,
                    ast::BinOp::Divide => l / r,
                    _ => return None,
                };
                Some((v, l_real || r_real))
            }
            _ => None,
        }
    }

    eval_real(expression).and_then(|(v, saw_real)| (saw_real && v.is_finite()).then_some(v))
}

fn int_result(value: BigInt, constness: Constness) -> ExprInfo {
    let width = BitList::minimum_bits(&value);
    ExprInfo::new(
        Value::Bits(BitList::from_bigint(&value, width, false)),
        constness,
    )
}

fn flattened_bit_count(width: &Width, scope: &dyn super::EvalScope) -> Option<u64> {
    fn count(width: &Width, scope: &dyn super::EvalScope, visited: &mut Vec<u32>) -> Option<u64> {
        match width {
            Width::Bits(width) => Some(u64::from(*width)),
            Width::Array(size, element) => {
                count(element, scope, visited)?.checked_mul(u64::from(*size))
            }
            Width::Struct(id) => {
                if visited.contains(id) {
                    return None;
                }
                let struct_type = scope.struct_type(*id)?;
                visited.push(*id);
                let total = struct_type.members.iter().try_fold(0u64, |total, member| {
                    total.checked_add(count(&member.width, scope, visited)?)
                });
                visited.pop();
                total
            }
            Width::UnknownBits | Width::UnknownArray(_) | Width::Unknown => None,
        }
    }

    count(width, scope, &mut Vec::new())
}

fn flatten_value(value: &Value, scope: &dyn super::EvalScope) -> Option<Vec<Bit>> {
    match value {
        Value::Bits(bits) => Some(bits.bits.clone()),
        Value::Array(values) => values.iter().try_fold(Vec::new(), |mut bits, value| {
            bits.extend(flatten_value(value, scope)?);
            Some(bits)
        }),
        Value::Struct(id, values) => {
            let struct_type = scope.struct_type(*id)?;
            struct_type
                .members
                .iter()
                .rev()
                .try_fold(Vec::new(), |mut bits, member| {
                    let value = values
                        .iter()
                        .find(|(name, _)| name == &member.name)?
                        .1
                        .clone();
                    bits.extend(flatten_value(&value, scope)?);
                    Some(bits)
                })
        }
        Value::Undefined(_) => None,
    }
}

fn build_bits(bits: &[Bit], dimensions: &[u32]) -> Option<Value> {
    let size = usize::try_from(*dimensions.first()?).ok()?;
    let step = bits.len().checked_div(size)?;
    let mut values = Vec::with_capacity(size);
    for index in 0..size {
        let start = step.checked_mul(index)?;
        let end = start.checked_add(step)?;
        let child = &bits[start..end];
        if dimensions.len() == 1 {
            values.push(Value::Bits(BitList::new(child.to_vec(), false)));
        } else {
            values.push(build_bits(child, &dimensions[1..])?);
        }
    }
    Some(Value::Array(values))
}

fn build_width(dimensions: &[u32], bit_width: u32) -> Width {
    let factor = dimensions.iter().try_fold(1u64, |factor, dimension| {
        factor.checked_mul(u64::from(*dimension))
    });
    let leaf = factor
        .and_then(|factor| u64::from(bit_width).checked_div(factor))
        .and_then(|width| u32::try_from(width).ok())
        .map(Width::Bits)
        .unwrap_or(Width::UnknownBits);
    dimensions.iter().rev().fold(leaf, |inner, dimension| {
        Width::Array(*dimension, Box::new(inner))
    })
}

fn build_unknown_width(dimensions: &[u32]) -> Width {
    dimensions
        .iter()
        .rev()
        .fold(Width::UnknownBits, |inner, dimension| {
            Width::Array(*dimension, Box::new(inner))
        })
}

fn width_dimensions(width: &Width) -> Vec<u32> {
    match width {
        Width::Bits(size) => vec![*size],
        Width::Array(size, inner) => {
            let mut dimensions = vec![*size];
            dimensions.extend(width_dimensions(inner));
            dimensions
        }
        Width::UnknownBits | Width::UnknownArray(_) | Width::Unknown | Width::Struct(_) => {
            Vec::new()
        }
    }
}
