use std::collections::HashSet;

use crate::eval::{EvalDiagnostic, evaluate};
use crate::value::{BitList, Constness, ExprInfo, Value, Width};
use alchitry_diagnostics::Severity;
use lucid_syntax::ast;
use num_bigint::BigInt;
use num_traits::ToPrimitive;

use super::{
    AlwaysFlow, CheckContext, INVALID_CONSTANT, INVALID_DIMENSIONS, INVALID_STATEMENT,
    SignalAccess, SignalKind,
};

#[derive(Clone, Default)]
struct FlowState {
    definitely_written: HashSet<String>,
    possibly_written: HashSet<String>,
    reads_before_write: Vec<SignalAccess>,
}

impl CheckContext<'_> {
    pub(crate) fn check_always_block(&mut self, always: ast::AlwaysBlock) {
        self.always_depth += 1;
        let previous_source = self.begin_driver_source();
        let source = self.current_source;
        let initialized: HashSet<_> = self
            .facts
            .writes
            .iter()
            .filter(|write| write.source != source)
            .map(|write| write.name.clone())
            .collect();
        let flow = if let Some(block) = always.block() {
            let flow = self.flow_block(&block, FlowState::default(), &initialized);
            self.check_block(block);
            flow
        } else {
            FlowState::default()
        };
        let latches = flow
            .possibly_written
            .difference(&flow.definitely_written)
            .filter_map(|name| {
                if !self.facts.signals.iter().any(|signal| {
                    signal.name == *name
                        && matches!(signal.kind, SignalKind::Sig | SignalKind::Output)
                }) {
                    return None;
                }
                self.facts
                    .writes
                    .iter()
                    .find(|write| write.source == source && write.name == *name)
                    .cloned()
            })
            .collect();
        let range = always.syntax().text_range();
        self.facts.always.push(AlwaysFlow {
            source,
            start: u32::from(range.start()),
            end: u32::from(range.end()),
            latches,
            read_before_write: flow.reads_before_write,
        });
        self.end_driver_source(previous_source);
        self.always_depth = self.always_depth.saturating_sub(1);
    }

    fn flow_block(
        &self,
        block: &ast::Block,
        mut state: FlowState,
        initialized: &HashSet<String>,
    ) -> FlowState {
        for statement in block.statements() {
            state = self.flow_statement(statement, state, initialized);
        }
        state
    }

    fn flow_statement(
        &self,
        statement: ast::AlwaysStat,
        mut state: FlowState,
        initialized: &HashSet<String>,
    ) -> FlowState {
        match statement {
            ast::AlwaysStat::Assign(assign) => {
                if let Some(value) = assign.value() {
                    state = self.flow_read_expr(&value, state, initialized);
                }
                if let Some(target) = assign.target() {
                    state = self.flow_read_selection_indices(&target, state, initialized);
                    if let Some(name) = target.names().next().map(|name| name.text()) {
                        state.definitely_written.insert(name.clone());
                        state.possibly_written.insert(name);
                    }
                }
                state
            }
            ast::AlwaysStat::If(if_stat) => {
                if let Some(condition) = if_stat.condition() {
                    state = self.flow_read_expr(&condition, state, initialized);
                }
                let base = state.clone();
                let then_state = if_stat
                    .then_block()
                    .map(|block| self.flow_block(&block, base.clone(), initialized))
                    .unwrap_or_else(|| base.clone());
                let else_state = match if_stat.else_stat() {
                    Some(else_stat) => {
                        if let Some(nested_if) = else_stat.if_stat() {
                            self.flow_statement(
                                ast::AlwaysStat::If(nested_if),
                                base.clone(),
                                initialized,
                            )
                        } else if let Some(block) = else_stat.block() {
                            self.flow_block(&block, base.clone(), initialized)
                        } else {
                            base.clone()
                        }
                    }
                    None => base.clone(),
                };
                merge_branches(then_state, else_state)
            }
            ast::AlwaysStat::Case(case_stat) => {
                if let Some(expression) = case_stat.expr() {
                    state = self.flow_read_expr(&expression, state, initialized);
                }
                let base = state.clone();
                let mut branches = Vec::new();
                let mut has_default = false;
                for element in case_stat.elements() {
                    has_default |= element.is_default();
                    let mut branch = base.clone();
                    if let Some(expression) = element.expr() {
                        branch = self.flow_read_expr(&expression, branch, initialized);
                    }
                    if let Some(block) = element.block() {
                        for statement in block.statements() {
                            branch = self.flow_statement(statement, branch, initialized);
                        }
                    }
                    branches.push(branch);
                }
                if !has_default {
                    branches.push(base);
                }
                merge_many(branches).unwrap_or_default()
            }
            ast::AlwaysStat::Repeat(repeat) => {
                let expressions: Vec<_> = repeat.expressions().collect();
                for expression in &expressions {
                    state = self.flow_read_expr(expression, state, initialized);
                }
                let base = state.clone();
                let loop_name = if expressions.len() > 1 {
                    match &expressions[0] {
                        ast::Expr::Signal(signal) => signal.name().map(|name| name.text()),
                        _ => None,
                    }
                } else {
                    None
                };
                if let (Some(name), Some(block)) = (loop_name, repeat.block()) {
                    let body = self.flow_block(&block, base.clone(), initialized);
                    let _ = name;
                    if repeat_count_positive(self, &expressions) {
                        body
                    } else {
                        merge_branches(base, body)
                    }
                } else if let Some(block) = repeat.block() {
                    let body = self.flow_block(&block, base.clone(), initialized);
                    merge_branches(base, body)
                } else {
                    state
                }
            }
            ast::AlwaysStat::Function(function) => {
                if let Some(call) = function.call() {
                    self.flow_read_expr(&ast::Expr::FunctionCall(call), state, initialized)
                } else {
                    state
                }
            }
            ast::AlwaysStat::Sig(signal) => {
                if let Some(expression) = signal.init() {
                    state = self.flow_read_expr(&expression, state, initialized);
                    if let Some(name) = signal.name().map(|name| name.text()) {
                        state.definitely_written.insert(name.clone());
                        state.possibly_written.insert(name);
                    }
                }
                state
            }
        }
    }

    fn flow_read_expr(
        &self,
        expression: &ast::Expr,
        mut state: FlowState,
        initialized: &HashSet<String>,
    ) -> FlowState {
        for signal in expression
            .syntax()
            .descendants()
            .filter_map(ast::Signal::cast)
        {
            let names: Vec<_> = signal.names().map(|name| name.text()).collect();
            let Some(name) = names.first() else {
                continue;
            };
            let full_name = names.join(".");
            let name = if self.widths.contains_key(&full_name) {
                full_name
            } else {
                name.clone()
            };
            if self
                .facts
                .signals
                .iter()
                .any(|symbol| symbol.name == name && symbol.kind == SignalKind::Sig)
                && !initialized.contains(&name)
                && !state.definitely_written.contains(&name)
            {
                let range = signal.syntax().text_range();
                state.reads_before_write.push(SignalAccess {
                    name: name.clone(),
                    start: u32::from(range.start()),
                    end: u32::from(range.end()),
                    source: self.current_source,
                });
            }
        }
        state
    }

    fn flow_read_selection_indices(
        &self,
        signal: &ast::Signal,
        mut state: FlowState,
        initialized: &HashSet<String>,
    ) -> FlowState {
        if let Some(selection) = signal.bit_selection() {
            for index in selection.array_indices() {
                if let Some(expression) = index.expr() {
                    state = self.flow_read_expr(&expression, state, initialized);
                }
            }
            for selector in selection.const_selectors() {
                for expression in selector.exprs() {
                    state = self.flow_read_expr(&expression, state, initialized);
                }
            }
            for selector in selection.fixed_width_selectors() {
                for expression in selector.exprs() {
                    state = self.flow_read_expr(&expression, state, initialized);
                }
            }
        }
        state
    }

    pub(crate) fn check_block(&mut self, block: ast::Block) {
        let scope = self.scope.clone();
        let widths = self.widths.clone();
        let declarations = self.declarations.clone();
        let readonly = self.readonly.clone();
        for statement in block.statements() {
            self.check_always_stat(statement);
        }
        self.scope = scope;
        self.widths = widths;
        self.declarations = declarations;
        self.readonly = readonly;
    }

    fn check_case_block(&mut self, block: ast::CaseBlock) {
        let scope = self.scope.clone();
        let widths = self.widths.clone();
        let declarations = self.declarations.clone();
        let readonly = self.readonly.clone();
        for statement in block.statements() {
            self.check_always_stat(statement);
        }
        self.scope = scope;
        self.widths = widths;
        self.declarations = declarations;
        self.readonly = readonly;
    }

    fn check_always_stat(&mut self, statement: ast::AlwaysStat) {
        match statement {
            ast::AlwaysStat::Assign(assign) => self.check_assignment(assign),
            ast::AlwaysStat::If(if_stat) => self.check_if(if_stat),
            ast::AlwaysStat::Case(case_stat) => self.check_case(case_stat),
            ast::AlwaysStat::Repeat(repeat) => self.check_repeat(repeat),
            ast::AlwaysStat::Function(function) => {
                if let Some(call) = function.call() {
                    let _ = self.evaluate(&ast::Expr::FunctionCall(call));
                }
            }
            ast::AlwaysStat::Sig(signal) => self.check_sig(signal),
        }
    }

    fn check_assignment(&mut self, assignment: ast::AssignStat) {
        let (Some(target), Some(value_expr)) = (assignment.target(), assignment.value()) else {
            return;
        };
        let target_path: Vec<_> = target.names().map(|name| name.text()).collect();
        let Some(base_name) = target_path.first() else {
            return;
        };
        let full_name = target_path.join(".");
        let write_name = (1..=target_path.len())
            .rev()
            .map(|length| target_path[..length].join("."))
            .find(|name| self.widths.contains_key(name))
            .unwrap_or_else(|| base_name.clone());
        let target_range = target.syntax().text_range();
        let target_value = self.evaluate(&ast::Expr::Signal(target.clone()));
        for selection in target
            .syntax()
            .children()
            .filter_map(ast::BitSelection::cast)
        {
            for index in selection.array_indices() {
                if let Some(expression) = index.expr() {
                    self.record_reads(&expression);
                }
            }
            for selector in selection.const_selectors() {
                for expression in selector.exprs() {
                    self.record_reads(&expression);
                }
            }
            for selector in selection.fixed_width_selectors() {
                for expression in selector.exprs() {
                    self.record_reads(&expression);
                }
            }
        }
        if self.readonly.contains(&full_name)
            || self.readonly.contains(&write_name)
            || self.readonly.contains(base_name)
        {
            self.emit(
                target_range,
                Severity::Error,
                super::WRITE_READ_ONLY,
                format!("Cannot write to read-only signal '{full_name}'"),
                Vec::new(),
            );
        }
        let value = self.evaluate(&value_expr);
        self.record_reads(&value_expr);
        let target_width = if target_path.len() > 1
            && self.declarations.contains_key(base_name)
            && target_value.width().is_array()
            && value.width().is_simple()
        {
            target_value
                .width()
                .bit_count()
                .and_then(|width| u32::try_from(width).ok())
                .map(Width::Bits)
                .unwrap_or(Width::UnknownBits)
        } else {
            target_value.width()
        };
        self.check_width_assignment(
            &target_width,
            &value,
            Some(&value_expr),
            value_expr.syntax().text_range(),
            "Assignment",
        );
        self.record_write(&write_name, target_range);
    }

    fn check_if(&mut self, if_stat: ast::IfStat) {
        if let Some(condition) = if_stat.condition() {
            let value = self.evaluate(&condition);
            self.record_reads(&condition);
            if !value.is_poisoned() && !value.width().is_simple() {
                self.emit(
                    condition.syntax().text_range(),
                    Severity::Error,
                    INVALID_DIMENSIONS,
                    "If condition must be a simple value",
                    Vec::new(),
                );
            }
        }
        if let Some(block) = if_stat.then_block() {
            self.check_block(block);
        }
        if let Some(else_stat) = if_stat.else_stat()
            && let Some(block) = else_stat.block()
        {
            self.check_block(block);
        } else if let Some(else_stat) = if_stat.else_stat()
            && let Some(nested_if) = else_stat.if_stat()
        {
            self.check_if(nested_if);
        }
    }

    fn check_case(&mut self, case_stat: ast::CaseStat) {
        let Some(expression) = case_stat.expr() else {
            return;
        };
        let selector = self.evaluate(&expression);
        self.record_reads(&expression);
        if !selector.is_poisoned() && !selector.width().is_simple() {
            self.emit(
                expression.syntax().text_range(),
                Severity::Error,
                INVALID_DIMENSIONS,
                "Case expression must be a simple value",
                Vec::new(),
            );
        }
        let mut values = HashSet::new();
        for element in case_stat.elements() {
            if !element.is_default()
                && let Some(value_expr) = element.expr()
            {
                let value = self.evaluate(&value_expr);
                self.record_reads(&value_expr);
                if !value.is_poisoned() && !value.constness.is_known() {
                    self.emit(
                        value_expr.syntax().text_range(),
                        Severity::Error,
                        INVALID_CONSTANT,
                        "Case values must be constant",
                        Vec::new(),
                    );
                }
                if !value.is_poisoned() && !value.width().is_unknown() && !value.width().is_simple()
                {
                    self.emit(
                        value_expr.syntax().text_range(),
                        Severity::Error,
                        INVALID_DIMENSIONS,
                        "Case value must be a simple value",
                        Vec::new(),
                    );
                }
                if value.constness.is_known() && value.width().is_simple() {
                    if let Some(number) = value.value.integer()
                        && !values.insert(number)
                    {
                        self.emit(
                            value_expr.syntax().text_range(),
                            Severity::Error,
                            crate::codes::DUPLICATE_CASE_VALUE,
                            "Duplicate case value",
                            Vec::new(),
                        );
                    }
                    if let (Width::Bits(selector_width), Width::Bits(value_width)) =
                        (selector.width(), value.width())
                        && value_width > selector_width
                    {
                        self.emit(
                            value_expr.syntax().text_range(),
                            Severity::Error,
                            INVALID_DIMENSIONS,
                            "Case value is wider than the case expression",
                            Vec::new(),
                        );
                    }
                }
            }
            if let Some(case_block) = element.block() {
                if case_block.junk().is_some() {
                    self.emit(
                        case_block.syntax().text_range(),
                        Severity::Error,
                        crate::codes::CASE_JUNK,
                        "Unexpected content in case block",
                        Vec::new(),
                    );
                }
                self.check_case_block(case_block);
            }
        }
    }

    fn check_repeat(&mut self, repeat: ast::RepeatStat) {
        let expressions: Vec<_> = repeat.expressions().collect();
        if !(1..=4).contains(&expressions.len()) {
            self.emit(
                repeat.syntax().text_range(),
                Severity::Error,
                INVALID_STATEMENT,
                "Repeat statement requires 1 to 4 arguments",
                Vec::new(),
            );
            if let Some(block) = repeat.block() {
                self.check_block(block);
            }
            return;
        }
        let count_index = usize::from(expressions.len() > 1);
        let count_expr = &expressions[count_index];
        let count_info = self.evaluate(count_expr);
        self.record_reads(count_expr);
        let count = self.repeat_integer(
            &count_info,
            count_expr.syntax().text_range(),
            "Repeat count",
        );
        if count.is_some_and(|count| count < 0) {
            self.emit(
                count_expr.syntax().text_range(),
                Severity::Error,
                INVALID_CONSTANT,
                "Repeat count must be greater than or equal to zero",
                Vec::new(),
            );
            return;
        }

        let loop_name = if expressions.len() > 1 {
            match &expressions[0] {
                ast::Expr::Signal(signal) => signal.name().map(|name| name.text()),
                _ => None,
            }
        } else {
            None
        };
        if expressions.len() > 1 && loop_name.is_none() {
            self.emit(
                expressions[0].syntax().text_range(),
                Severity::Error,
                crate::codes::INVALID_REPEAT_VARIABLE,
                "Repeat loop variable must be a signal name",
                Vec::new(),
            );
        }
        let start = if expressions.len() >= 3 {
            let start_expr = &expressions[2];
            let info = self.evaluate(start_expr);
            self.record_reads(start_expr);
            self.repeat_integer(&info, start_expr.syntax().text_range(), "Repeat start")
        } else {
            Some(0)
        };
        let step = if expressions.len() == 4 {
            let step_expr = &expressions[3];
            let step_info = self.evaluate(step_expr);
            self.record_reads(step_expr);
            let step =
                self.repeat_integer(&step_info, step_expr.syntax().text_range(), "Repeat step");
            if step == Some(0) {
                self.emit(
                    step_expr.syntax().text_range(),
                    Severity::Error,
                    INVALID_CONSTANT,
                    "Repeat step must not be zero",
                    Vec::new(),
                );
            }
            step
        } else {
            Some(1)
        };
        if count == Some(0) {
            return;
        }
        if let (Some(name), Some(block)) = (loop_name, repeat.block()) {
            let old_scope = self.scope.clone();
            let previous_width = self.widths.get(&name).cloned();
            let width = 32;
            self.widths.insert(name.clone(), Width::Bits(width));
            if self.generic {
                self.scope.add_local(
                    vec![name.clone()],
                    ExprInfo::undefined(Width::Bits(width), Constness::Fixed),
                );
                self.check_block(block);
            } else if let (Some(count), Some(start), Some(step)) = (count, start, step)
                && count <= 1024
            {
                for iteration in 0..count {
                    let Some(value) = step
                        .checked_mul(iteration)
                        .and_then(|offset| start.checked_add(offset))
                    else {
                        self.emit(
                            repeat.syntax().text_range(),
                            Severity::Error,
                            INVALID_CONSTANT,
                            "Repeat loop value is out of range",
                            Vec::new(),
                        );
                        break;
                    };
                    self.scope.add_local(
                        vec![name.clone()],
                        ExprInfo::new(
                            // Labs repeat variables are unsigned values of at least 32 bits.
                            Value::Bits(BitList::from_bigint(&BigInt::from(value), width, false)),
                            Constness::Known,
                        ),
                    );
                    self.check_block(block.clone());
                }
            } else {
                self.scope.add_local(
                    vec![name.clone()],
                    ExprInfo::undefined(Width::Bits(width), Constness::Fixed),
                );
                self.check_block(block);
            }
            self.scope = old_scope;
            if let Some(previous_width) = previous_width {
                self.widths.insert(name, previous_width);
            } else {
                self.widths.remove(&name);
            }
        } else if let Some(block) = repeat.block() {
            self.check_block(block);
        }
    }

    fn repeat_integer(
        &self,
        info: &ExprInfo,
        range: text_size::TextRange,
        label: &str,
    ) -> Option<i64> {
        if info.is_poisoned() || matches!(info.value, Value::Undefined(_)) {
            return None;
        }
        if !info.constness.is_known() {
            self.emit(
                range,
                Severity::Error,
                INVALID_CONSTANT,
                format!("{label} must be constant"),
                Vec::new(),
            );
            return None;
        }
        let value = info.value.integer();
        let result = value.as_ref().and_then(ToPrimitive::to_i64);
        if result.is_none() {
            self.emit(
                range,
                Severity::Error,
                INVALID_CONSTANT,
                format!("{label} must fit in an integer"),
                Vec::new(),
            );
        }
        result
    }
}

fn merge_branches(left: FlowState, right: FlowState) -> FlowState {
    let definitely_written = left
        .definitely_written
        .intersection(&right.definitely_written)
        .cloned()
        .collect();
    let possibly_written = left
        .possibly_written
        .union(&right.possibly_written)
        .cloned()
        .collect();
    let mut reads_before_write = left.reads_before_write;
    reads_before_write.extend(right.reads_before_write);
    deduplicate_accesses(&mut reads_before_write);
    FlowState {
        definitely_written,
        possibly_written,
        reads_before_write,
    }
}

fn merge_many(mut branches: Vec<FlowState>) -> Option<FlowState> {
    let first = branches.pop()?;
    Some(branches.into_iter().fold(first, merge_branches))
}

fn deduplicate_accesses(accesses: &mut Vec<SignalAccess>) {
    accesses.sort_by_key(|access| (access.source, access.start, access.end, access.name.clone()));
    accesses.dedup();
}

fn repeat_count_positive(context: &CheckContext<'_>, expressions: &[ast::Expr]) -> bool {
    if expressions.is_empty() {
        return false;
    }
    let index = usize::from(expressions.len() > 1);
    let mut diagnostics: Vec<EvalDiagnostic> = Vec::new();
    let count = evaluate(&expressions[index], &context.scope, &mut diagnostics);
    count
        .constness
        .is_known()
        .then(|| count.value.integer())
        .flatten()
        .and_then(|value| value.to_i64())
        .is_some_and(|count| count > 0)
}
