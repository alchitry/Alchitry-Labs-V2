use alchitry_diagnostics::Severity;
use lucid_syntax::{SyntaxKind, ast};
use num_traits::ToPrimitive;
use text_size::TextRange;

use crate::codes::{INVALID_BOUNDS, INVALID_CONSTANT, INVALID_DIMENSIONS};
use crate::value::{ExprInfo, Value, Width};

use super::selection::{self, SelectionError};
use super::{DiagnosticSink, Evaluator};

struct EvaluatedIndex {
    info: ExprInfo,
    value: Option<i64>,
}

pub(crate) fn signal_selection_exprs(signal: &ast::Signal) -> Vec<ast::Expr> {
    let mut exprs = Vec::new();
    for selection in signal
        .syntax()
        .children()
        .filter_map(ast::BitSelection::cast)
    {
        collect_selection_exprs(&selection, &mut exprs);
    }
    exprs
}

fn collect_selection_exprs(selection: &ast::BitSelection, exprs: &mut Vec<ast::Expr>) {
    for index in selection.array_indices() {
        if let Some(expression) = index.expr() {
            exprs.push(expression);
        }
    }
    for selector in selection.const_selectors() {
        exprs.extend(selector.exprs());
    }
    for selector in selection.fixed_width_selectors() {
        exprs.extend(selector.exprs());
    }
}

impl<S: DiagnosticSink> Evaluator<'_, S> {
    pub(crate) fn apply_selection(
        &mut self,
        mut value: ExprInfo,
        selection: &ast::BitSelection,
    ) -> ExprInfo {
        if value.is_poisoned() {
            return value;
        }
        for index in selection.array_indices() {
            let Some(index_expr) = index.expr() else {
                return ExprInfo::poison();
            };
            let Some(evaluated) = self.eval_selection_index(
                &index_expr,
                true,
                "Array index must be a flat bit value, not a multi-dimensional array or struct.",
                "Array index must fit in a 64-bit integer.",
            ) else {
                return ExprInfo::poison();
            };
            let current_width = value.width();
            let selected = if current_width.is_simple() {
                selection::bit_index(&value.value, &current_width, evaluated.value)
            } else {
                selection::array_index(&value.value, &current_width, evaluated.value)
            };
            match selected {
                Ok((selected, _)) => {
                    value =
                        ExprInfo::new(selected, value.constness.combine(evaluated.info.constness))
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
                    let Some(evaluated) = self.eval_selection_index(
                        index_expr,
                        false,
                        "Bit index must be a flat bit value, not a multi-dimensional array or struct.",
                        "Bit index must fit in a 64-bit integer.",
                    ) else {
                        return ExprInfo::poison();
                    };
                    match selection::bit_index(&value.value, &value.width(), evaluated.value) {
                        Ok((selected, _)) => {
                            value = ExprInfo::new(
                                selected,
                                value.constness.combine(evaluated.info.constness),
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
                    let selector_range = selector.syntax().text_range();
                    if !self.validate_index_width(
                        &high_info,
                        selector_range,
                        "Bit selection bounds must be flat bit values, not arrays or structs.",
                    ) || !self.validate_index_width(
                        &low_info,
                        selector_range,
                        "Bit selection bounds must be flat bit values, not arrays or structs.",
                    ) {
                        return ExprInfo::poison();
                    }
                    let Some(high_int) = self.extract_index_integer(
                        &high_info,
                        selector_range,
                        "Bit selection bound must fit in a 64-bit integer.",
                    ) else {
                        return ExprInfo::poison();
                    };
                    let Some(low_int) = self.extract_index_integer(
                        &low_info,
                        selector_range,
                        "Bit selection bound must fit in a 64-bit integer.",
                    ) else {
                        return ExprInfo::poison();
                    };
                    let high = high_int.map(|index| normalize_bit_index(index, &value.width()));
                    let low = low_int.map(|index| normalize_bit_index(index, &value.width()));
                    let width_known = matches!(value.width(), Width::Bits(_) | Width::Array(_, _));
                    let result_width = match (high, low) {
                        (Some(high), Some(low)) if !width_known && high < 0 && low >= 0 => None,
                        (Some(high), Some(low)) if high >= low => high
                            .checked_sub(low)
                            .and_then(|diff| diff.checked_add(1))
                            .and_then(|width| u32::try_from(width).ok()),
                        (Some(high), Some(low)) => {
                            self.emit(
                                selector_range,
                                Severity::Error,
                                INVALID_BOUNDS,
                                format!(
                                    "Bit slice upper bound ({high}) must be greater than or equal to lower bound ({low}). Write '[{low}:{high}]' (high:low) instead."
                                ),
                            );
                            return ExprInfo::poison();
                        }
                        _ => None,
                    };
                    match selection::bit_range(&value.value, &value.width(), low, result_width) {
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
                            return self.selection_error(value, error, selector_range);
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
            if !self.validate_index_width(
                &start_info,
                start_expr.syntax().text_range(),
                "Bit selector start must be a flat bit value, not an array or struct.",
            ) {
                return ExprInfo::poison();
            }
            if matches!(size_info.value, Value::Undefined(_)) {
                return ExprInfo::undefined(
                    Width::UnknownBits,
                    value.constness.combine(size_info.constness),
                );
            }
            let Some(size) = constant_integer(&size_info).and_then(|size| u32::try_from(size).ok())
            else {
                self.emit(
                    size_expr.syntax().text_range(),
                    Severity::Error,
                    INVALID_CONSTANT,
                    "Fixed-width selector size must be a positive compile-time constant integer (e.g. 'sig[start+:8]').",
                );
                return ExprInfo::poison();
            };
            if size == 0 {
                self.emit(
                    size_expr.syntax().text_range(),
                    Severity::Error,
                    INVALID_CONSTANT,
                    "Fixed-width selector size must be greater than zero.",
                );
                return ExprInfo::poison();
            }
            let Some(start) = self.extract_index_integer(
                &start_info,
                start_expr.syntax().text_range(),
                "Bit selector start must fit in a 64-bit integer.",
            ) else {
                return ExprInfo::poison();
            };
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

    fn eval_selection_index(
        &mut self,
        expr: &ast::Expr,
        poison_on_poisoned: bool,
        non_simple_message: &str,
        overflow_message: &str,
    ) -> Option<EvaluatedIndex> {
        let info = self.evaluate(expr);
        if poison_on_poisoned && info.is_poisoned() {
            return None;
        }
        let range = expr.syntax().text_range();
        if !self.validate_index_width(&info, range, non_simple_message) {
            return None;
        }
        let value = self.extract_index_integer(&info, range, overflow_message)?;
        Some(EvaluatedIndex { info, value })
    }

    fn validate_index_width(&mut self, info: &ExprInfo, range: TextRange, message: &str) -> bool {
        if !info.width().is_simple() && !info.width().is_unknown() {
            self.emit(range, Severity::Error, INVALID_DIMENSIONS, message);
            return false;
        }
        true
    }

    fn extract_index_integer(
        &mut self,
        info: &ExprInfo,
        range: TextRange,
        overflow_message: &str,
    ) -> Option<Option<i64>> {
        if !info.constness.is_known() || matches!(info.value, Value::Undefined(_)) {
            return Some(None);
        }
        match constant_integer(info) {
            Some(index) => Some(Some(index)),
            None => {
                self.emit(range, Severity::Error, INVALID_CONSTANT, overflow_message);
                None
            }
        }
    }

    fn selection_error(
        &mut self,
        value: ExprInfo,
        error: SelectionError,
        range: TextRange,
    ) -> ExprInfo {
        let width = value.width();
        let message = match error {
            SelectionError::NotArray => format!(
                "Array index '[...]' cannot be applied to a value of type {width} (not an array or bit vector)."
            ),
            SelectionError::NotSimple => {
                format!("Bit selection requires a bit vector or array, not {width}.")
            }
            SelectionError::OutOfBounds => {
                format!("Index or slice is out of bounds for width {width}.")
            }
            SelectionError::InvalidRange => format!(
                "Invalid bit selection range for width {width}. Ensure bounds are within range and ordered high:low."
            ),
        };
        self.emit(range, Severity::Error, INVALID_BOUNDS, message);
        ExprInfo::poison()
    }
}

fn constant_integer(info: &ExprInfo) -> Option<i64> {
    if !info.constness.is_known() {
        return None;
    }
    info.value.integer()?.to_i64()
}

fn normalize_bit_index(index: i64, width: &Width) -> i64 {
    match width {
        Width::Bits(width) | Width::Array(width, _) if index < 0 => {
            i64::from(*width).saturating_add(index)
        }
        _ => index,
    }
}
