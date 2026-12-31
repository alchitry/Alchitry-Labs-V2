use std::collections::{HashMap, HashSet};

use crate::eval::{EvalScope, evaluate};
use crate::value::{BitList, Constness, ExprInfo, Value, Width};
use alchitry_diagnostics::Severity;
use lucid_syntax::ast;
use num_bigint::BigInt;
use num_traits::ToPrimitive;

use super::{
    AlwaysFlow, CheckContext, INVALID_CONSTANT, INVALID_DIMENSIONS, INVALID_STATEMENT,
    PartialDrive, SignalAccess, SignalKind,
};

const MAX_TRACKED_BITS: usize = 1 << 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum BitCoverage {
    #[default]
    No,
    Maybe,
    Yes,
}

#[derive(Clone, Default)]
struct FlowState {
    coverage: HashMap<String, Vec<BitCoverage>>,
    local_sigs: HashMap<String, Width>,
    reads_before_write: Vec<SignalAccess>,
    loop_values: HashMap<String, BigInt>,
}

struct SelectedBits {
    name: String,
    width: usize,
    bits: Vec<(usize, usize)>,
    coarse: bool,
    certain: bool,
    covers_full: bool,
}

struct FlowContext<'a> {
    initialized: &'a HashSet<String>,
    tracked_sigs: HashSet<&'a str>,
    tracked_writes: HashSet<&'a str>,
}

struct LoopOverlayScope<'a> {
    base: &'a crate::scope::Scope,
    loop_values: &'a HashMap<String, BigInt>,
}

impl EvalScope for LoopOverlayScope<'_> {
    fn resolve_signal(&self, path: &[String]) -> Option<ExprInfo> {
        if path.len() == 1
            && let Some(value) = self.loop_values.get(&path[0])
        {
            return Some(ExprInfo::new(
                Value::Bits(BitList::from_bigint(value, 32, false)),
                Constness::Known,
            ));
        }
        self.base.resolve_signal(path)
    }

    fn resolve_struct(&self, path: &[String]) -> Option<crate::value::StructType> {
        self.base.resolve_struct(path)
    }

    fn unresolved_signal(&self, path: &[String]) -> Option<(&'static str, String)> {
        if path.len() == 1 && self.loop_values.contains_key(&path[0]) {
            return None;
        }
        self.base.unresolved_signal(path)
    }

    fn struct_type(&self, id: u32) -> Option<crate::value::StructType> {
        self.base.struct_type(id)
    }

    fn is_sim(&self) -> bool {
        self.base.is_sim()
    }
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
            let checked_widths = self.check_block_inner(block.clone(), true);
            let previous_widths = checked_widths.map(|w| std::mem::replace(&mut self.widths, w));
            let flow = {
                let mut tracked_sigs = HashSet::new();
                let mut tracked_writes = HashSet::new();
                for signal in &self.facts.signals {
                    match signal.kind {
                        SignalKind::Sig => {
                            tracked_sigs.insert(signal.name.as_str());
                            tracked_writes.insert(signal.name.as_str());
                        }
                        SignalKind::Output => {
                            tracked_writes.insert(signal.name.as_str());
                        }
                        _ => {}
                    }
                }
                let flow_ctx = FlowContext {
                    initialized: &initialized,
                    tracked_sigs,
                    tracked_writes,
                };
                self.flow_block(&block, FlowState::default(), &flow_ctx)
            };
            if let Some(previous_widths) = previous_widths {
                self.widths = previous_widths;
            }
            flow
        } else {
            FlowState::default()
        };
        let mut latches = Vec::new();
        let mut partial_driving = Vec::new();
        for (name, coverage) in &flow.coverage {
            if coverage.iter().all(|bit| *bit == BitCoverage::No) {
                continue;
            }
            if !self.facts.signals.iter().any(|signal| {
                signal.name == *name
                    && matches!(
                        signal.kind,
                        SignalKind::Sig | SignalKind::Output | SignalKind::InstanceInput
                    )
            }) {
                continue;
            }
            let Some(access) = self
                .facts
                .writes
                .iter()
                .find(|write| write.source == source && write.name == *name)
                .cloned()
            else {
                continue;
            };
            if coverage.contains(&BitCoverage::No) {
                let mask = coverage
                    .iter()
                    .rev()
                    .map(|bit| match bit {
                        BitCoverage::No => '0',
                        BitCoverage::Maybe => 'x',
                        BitCoverage::Yes => '1',
                    })
                    .collect();
                partial_driving.push(PartialDrive { access, mask });
            } else if coverage.contains(&BitCoverage::Maybe) {
                latches.push(access);
            }
        }
        let range = always.syntax().text_range();
        self.facts.always.push(AlwaysFlow {
            source,
            start: u32::from(range.start()),
            end: u32::from(range.end()),
            latches,
            partial_driving,
            read_before_write: flow.reads_before_write,
        });
        self.end_driver_source(previous_source);
        self.always_depth = self.always_depth.saturating_sub(1);
    }

    fn flow_block(
        &self,
        block: &ast::Block,
        state: FlowState,
        flow_ctx: &FlowContext<'_>,
    ) -> FlowState {
        self.flow_scoped_statements(block.statements(), state, flow_ctx)
    }

    fn flow_scoped_statements<I>(
        &self,
        statements: I,
        mut state: FlowState,
        flow_ctx: &FlowContext<'_>,
    ) -> FlowState
    where
        I: IntoIterator<Item = ast::AlwaysStat>,
    {
        let mut shadowed: HashMap<String, (Option<Width>, Option<Vec<BitCoverage>>)> =
            HashMap::new();
        for statement in statements {
            if let ast::AlwaysStat::Sig(ref signal) = statement
                && let Some(name) = signal.name().map(|name| name.text())
            {
                shadowed.entry(name.clone()).or_insert_with(|| {
                    (
                        state.local_sigs.get(&name).cloned(),
                        state.coverage.get(&name).cloned(),
                    )
                });
            }
            state = self.flow_statement(statement, state, flow_ctx);
        }
        for (name, (prev_local, prev_coverage)) in shadowed {
            match prev_local {
                Some(width) => {
                    state.local_sigs.insert(name.clone(), width);
                }
                None => {
                    state.local_sigs.remove(&name);
                }
            }
            match prev_coverage {
                Some(coverage) => {
                    state.coverage.insert(name, coverage);
                }
                None => {
                    state.coverage.remove(&name);
                }
            }
        }
        state
    }

    fn flow_statement(
        &self,
        statement: ast::AlwaysStat,
        mut state: FlowState,
        flow_ctx: &FlowContext<'_>,
    ) -> FlowState {
        match statement {
            ast::AlwaysStat::Assign(assign) => {
                if let Some(value) = assign.value() {
                    state = self.flow_read_expr(&value, state, flow_ctx);
                }
                if let Some(target) = assign.target() {
                    state = self.flow_read_selection_indices(&target, state, flow_ctx);
                    state = self.flow_write_signal(&target, state, flow_ctx);
                }
                state
            }
            ast::AlwaysStat::If(if_stat) => {
                if let Some(condition) = if_stat.condition() {
                    state = self.flow_read_expr(&condition, state, flow_ctx);
                }
                let base = state;
                let then_state = if_stat
                    .then_block()
                    .map(|block| self.flow_block(&block, base.clone(), flow_ctx))
                    .unwrap_or_else(|| base.clone());
                let else_state = match if_stat.else_stat() {
                    Some(else_stat) => {
                        if let Some(nested_if) = else_stat.if_stat() {
                            self.flow_statement(ast::AlwaysStat::If(nested_if), base, flow_ctx)
                        } else if let Some(block) = else_stat.block() {
                            self.flow_block(&block, base, flow_ctx)
                        } else {
                            base
                        }
                    }
                    None => base,
                };
                merge_branches(then_state, else_state)
            }
            ast::AlwaysStat::Case(case_stat) => {
                if let Some(expression) = case_stat.expr() {
                    state = self.flow_read_expr(&expression, state, flow_ctx);
                }
                let base = state;
                let mut merged: Option<FlowState> = None;
                let mut has_default = false;
                for element in case_stat.elements() {
                    has_default |= element.is_default();
                    let mut branch = base.clone();
                    if let Some(expression) = element.expr() {
                        branch = self.flow_read_expr(&expression, branch, flow_ctx);
                    }
                    if let Some(block) = element.block() {
                        branch = self.flow_scoped_statements(block.statements(), branch, flow_ctx);
                    }
                    merged = Some(match merged {
                        Some(acc) => merge_branches(acc, branch),
                        None => branch,
                    });
                }
                if !has_default {
                    merged = Some(match merged {
                        Some(acc) => merge_branches(acc, base),
                        None => base,
                    });
                }
                merged.unwrap_or_default()
            }
            ast::AlwaysStat::Repeat(repeat) => {
                let expressions: Vec<_> = repeat.expressions().collect();
                let has_loop_variable = expressions.len() > 1;
                let expr_start = usize::from(has_loop_variable);
                for expression in &expressions[expr_start..] {
                    state = self.flow_read_expr(expression, state, flow_ctx);
                }
                let base = state;
                let loop_name = if has_loop_variable {
                    match &expressions[0] {
                        ast::Expr::Signal(signal) => signal.name().map(|name| name.text()),
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some(block) = repeat.block() {
                    let (count_expr, start_expr, step_expr) = if has_loop_variable {
                        (expressions.get(1), expressions.get(2), expressions.get(3))
                    } else {
                        (expressions.first(), None, None)
                    };
                    let count = count_expr
                        .and_then(|expression| self.constant_index(expression, &base.loop_values));
                    let start = start_expr.map_or(Some(0), |expression| {
                        self.constant_index(expression, &base.loop_values)
                    });
                    let step = step_expr.map_or(Some(1), |expression| {
                        self.constant_index(expression, &base.loop_values)
                    });
                    if let (Some(name), Some(count), Some(start), Some(step)) =
                        (loop_name, count, start, step)
                        && count > 0
                        && count <= 1024
                    {
                        let saved_loop_values = base.loop_values.clone();
                        let mut result = base;
                        for iteration in 0..count {
                            let Some(value) = step
                                .checked_mul(iteration)
                                .and_then(|offset| start.checked_add(offset))
                            else {
                                break;
                            };
                            let wrapped = BitList::from_bigint(&BigInt::from(value), 32, false)
                                .to_bigint(false)
                                .unwrap_or_default();
                            result.loop_values.insert(name.clone(), wrapped);
                            result = self.flow_block(&block, result, flow_ctx);
                        }
                        result.loop_values = saved_loop_values;
                        result
                    } else if !has_loop_variable && count.is_some_and(|count| count > 0) {
                        self.flow_block(&block, base, flow_ctx)
                    } else if count.is_some_and(|count| count <= 0) {
                        base
                    } else {
                        let body = self.flow_block(&block, base.clone(), flow_ctx);
                        merge_branches(base, body)
                    }
                } else {
                    base
                }
            }
            ast::AlwaysStat::Function(function) => {
                if let Some(call) = function.call() {
                    self.flow_read_expr(&ast::Expr::FunctionCall(call), state, flow_ctx)
                } else {
                    state
                }
            }
            ast::AlwaysStat::Sig(signal) => {
                let has_init = if let Some(expression) = signal.init() {
                    state = self.flow_read_expr(&expression, state, flow_ctx);
                    true
                } else {
                    false
                };
                if let Some(name) = signal.name().map(|name| name.text()) {
                    let sig_start = u32::from(signal.syntax().text_range().start());
                    let width = self
                        .local_sig_widths
                        .get(&sig_start)
                        .or_else(|| self.widths.get(&name))
                        .cloned()
                        .unwrap_or(Width::Bits(1));
                    state.local_sigs.insert(name.clone(), width.clone());
                    let fill = if has_init {
                        BitCoverage::Yes
                    } else {
                        BitCoverage::No
                    };
                    state = self.flow_init_local(&name, &width, fill, state);
                }
                state
            }
        }
    }

    fn flow_read_expr(
        &self,
        expression: &ast::Expr,
        mut state: FlowState,
        flow_ctx: &FlowContext<'_>,
    ) -> FlowState {
        if flow_ctx.tracked_sigs.is_empty() && state.local_sigs.is_empty() {
            return state;
        }
        for signal in expression
            .syntax()
            .descendants()
            .filter_map(ast::Signal::cast)
        {
            let Some((name, registered_path_len)) =
                self.signal_registered_name(&signal, &state.local_sigs)
            else {
                continue;
            };
            let is_local = state.local_sigs.contains_key(&name);
            if !is_local
                && (!flow_ctx.tracked_sigs.contains(name.as_str())
                    || flow_ctx.initialized.contains(&name))
            {
                continue;
            }
            let Some(selected) = self.selected_bits_with_name(
                &signal,
                name,
                registered_path_len,
                &state.local_sigs,
                &state.loop_values,
            ) else {
                continue;
            };
            let coverage = state.coverage.get(&selected.name);
            let all_written = selected.bits.iter().all(|(index, _)| {
                coverage
                    .and_then(|coverage| coverage.get(*index))
                    .is_some_and(|bit| *bit == BitCoverage::Yes)
            });
            if all_written {
                continue;
            }
            let range = signal.syntax().text_range();
            state.reads_before_write.push(SignalAccess {
                name: selected.name,
                start: u32::from(range.start()),
                end: u32::from(range.end()),
                source: self.current_source,
            });
        }
        state
    }

    fn flow_write_signal(
        &self,
        signal: &ast::Signal,
        mut state: FlowState,
        flow_ctx: &FlowContext<'_>,
    ) -> FlowState {
        let Some((name, registered_path_len)) =
            self.signal_registered_name(signal, &state.local_sigs)
        else {
            return state;
        };
        let is_local = state.local_sigs.contains_key(&name);
        if !is_local && !flow_ctx.tracked_writes.contains(name.as_str()) {
            return state;
        }
        let Some(selected) = self.selected_bits_with_name(
            signal,
            name,
            registered_path_len,
            &state.local_sigs,
            &state.loop_values,
        ) else {
            return state;
        };
        let coverage = state
            .coverage
            .entry(selected.name)
            .or_insert_with(|| vec![BitCoverage::No; selected.width]);
        if coverage.len() != selected.width {
            *coverage = vec![BitCoverage::No; selected.width];
        }
        if selected.coarse {
            let status = if selected.covers_full {
                BitCoverage::Yes
            } else {
                BitCoverage::Maybe
            };
            if status == BitCoverage::Yes || coverage[0] != BitCoverage::Yes {
                coverage[0] = status;
            }
            return state;
        }
        for (index, _) in selected.bits {
            if let Some(status) = coverage.get_mut(index) {
                if selected.certain {
                    *status = BitCoverage::Yes;
                } else if *status != BitCoverage::Yes {
                    *status = BitCoverage::Maybe;
                }
            }
        }
        state
    }

    fn flow_init_local(
        &self,
        name: &str,
        width: &Width,
        fill: BitCoverage,
        mut state: FlowState,
    ) -> FlowState {
        let bit_count = width_bit_count(width, &self.scope);
        let size = match bit_count {
            Some(size) if size <= MAX_TRACKED_BITS as u64 => size as usize,
            _ => 1,
        };
        state.coverage.insert(name.to_owned(), vec![fill; size]);
        state
    }

    fn signal_registered_name(
        &self,
        signal: &ast::Signal,
        local_sigs: &HashMap<String, Width>,
    ) -> Option<(String, usize)> {
        let mut names = signal.names();
        let first = names.next()?.text();
        let Some(second) = names.next() else {
            return Some((first, 1));
        };
        let mut all = vec![first, second.text()];
        all.extend(names.map(|name| name.text()));
        let registered_path_len = (1..=all.len())
            .rev()
            .find(|length| {
                let candidate = all[..*length].join(".");
                local_sigs.contains_key(&candidate) || self.widths.contains_key(&candidate)
            })
            .unwrap_or(1);
        Some((all[..registered_path_len].join("."), registered_path_len))
    }

    fn selected_bits_with_name(
        &self,
        signal: &ast::Signal,
        name: String,
        registered_path_len: usize,
        local_sigs: &HashMap<String, Width>,
        loop_values: &HashMap<String, BigInt>,
    ) -> Option<SelectedBits> {
        let mut current_width = local_sigs
            .get(&name)
            .or_else(|| self.widths.get(&name))?
            .clone();
        let bit_count = width_bit_count(&current_width, &self.scope);
        let coarse = bit_count.is_none_or(|size| size > MAX_TRACKED_BITS as u64);
        let width = if coarse { 1 } else { bit_count? as usize };
        let mut bits = if coarse {
            vec![(0, 0)]
        } else {
            (0..width).map(|index| (index, index)).collect()
        };
        let mut certain = !coarse;
        let mut covers_full = true;
        let mut name_index = 0;
        for child in signal.syntax().children() {
            if let Some(path_name) = ast::Name::cast(child.clone()) {
                name_index += 1;
                if name_index > registered_path_len {
                    covers_full = false;
                    self.select_struct_member(
                        &path_name.text(),
                        &mut current_width,
                        &mut bits,
                        coarse,
                        &mut certain,
                    );
                }
            } else if let Some(selection) = ast::BitSelection::cast(child) {
                covers_full = false;
                self.select_bit_ranges(
                    &selection,
                    &mut current_width,
                    &mut bits,
                    coarse,
                    &mut certain,
                    loop_values,
                );
            }
        }
        Some(SelectedBits {
            name,
            width,
            bits,
            coarse,
            certain,
            covers_full,
        })
    }

    fn select_struct_member(
        &self,
        name: &str,
        current_width: &mut Width,
        bits: &mut Vec<(usize, usize)>,
        coarse: bool,
        certain: &mut bool,
    ) {
        let Width::Struct(id) = current_width else {
            *certain = false;
            return;
        };
        let Some(struct_type) = self.scope.struct_type(*id) else {
            *certain = false;
            return;
        };
        let Some(index) = struct_type
            .members
            .iter()
            .position(|member| member.name == name)
        else {
            *certain = false;
            return;
        };
        let member_width = struct_type.members[index].width.clone();
        if !coarse {
            let Some(member_size) = width_bit_count(&member_width, &self.scope) else {
                *certain = false;
                *current_width = member_width;
                return;
            };
            let Some(offset) = struct_type.members[index + 1..]
                .iter()
                .try_fold(0u64, |offset, member| {
                    offset.checked_add(width_bit_count(&member.width, &self.scope)?)
                })
            else {
                *certain = false;
                *current_width = member_width;
                return;
            };
            let Some(end) = offset.checked_add(member_size) else {
                *certain = false;
                *current_width = member_width;
                return;
            };
            bits.retain(|(_, local)| *local as u64 >= offset && (*local as u64) < end);
            for (_, local) in bits {
                *local = (*local as u64 - offset) as usize;
            }
        } else {
            *certain = false;
        }
        *current_width = member_width;
    }

    fn select_bit_ranges(
        &self,
        selection: &ast::BitSelection,
        current_width: &mut Width,
        bits: &mut Vec<(usize, usize)>,
        coarse: bool,
        certain: &mut bool,
        loop_values: &HashMap<String, BigInt>,
    ) {
        for index in selection.array_indices() {
            let Some(expression) = index.expr() else {
                *certain = false;
                continue;
            };
            let current_size = match current_width {
                Width::Bits(size) => Some(*size),
                Width::Array(size, _) => Some(*size),
                _ => None,
            };
            let element_width = match current_width {
                Width::Array(_, element) | Width::UnknownArray(element) => (**element).clone(),
                Width::Bits(_) | Width::UnknownBits => Width::Bits(1),
                Width::Struct(_) | Width::Unknown => Width::Unknown,
            };
            let element_bits = width_bit_count(&element_width, &self.scope).unwrap_or(1) as usize;
            let raw_index = self.constant_index(&expression, loop_values);
            let ranges = match (current_size, raw_index) {
                (Some(size), Some(index)) => normalize_index(index, size as usize)
                    .map(|index| vec![(index * element_bits, (index + 1) * element_bits)])
                    .unwrap_or_default(),
                (Some(size), None) => {
                    *certain = false;
                    (0..size as usize)
                        .map(|index| (index * element_bits, (index + 1) * element_bits))
                        .collect()
                }
                (None, _) => {
                    *certain = false;
                    vec![(0, usize::MAX)]
                }
            };
            select_ranges(bits, &ranges);
            if coarse {
                *certain = false;
            }
            *current_width = element_width;
        }
        for selector in selection.const_selectors() {
            let expressions: Vec<_> = selector.exprs().collect();
            let size = current_width
                .array_size()
                .or(match current_width {
                    Width::Bits(size) => Some(*size),
                    _ => None,
                })
                .map(|size| size as usize);
            let array_element = match current_width {
                Width::Array(_, element) | Width::UnknownArray(element) => {
                    Some((**element).clone())
                }
                _ => None,
            };
            let element_bits = array_element
                .as_ref()
                .map(|element| width_bit_count(element, &self.scope).unwrap_or(1) as usize)
                .unwrap_or(1);
            match expressions.as_slice() {
                [index] => {
                    let value = self.constant_index(index, loop_values);
                    let ranges = match (value, size) {
                        (Some(index), Some(size)) => normalize_index(index, size)
                            .map(|index| vec![(index * element_bits, (index + 1) * element_bits)])
                            .unwrap_or_default(),
                        (None, Some(size)) => {
                            *certain = false;
                            (0..size)
                                .map(|index| (index * element_bits, (index + 1) * element_bits))
                                .collect()
                        }
                        (_, None) => {
                            *certain = false;
                            vec![(0, usize::MAX)]
                        }
                    };
                    select_ranges(bits, &ranges);
                    *current_width = array_element.unwrap_or(Width::Bits(1));
                }
                [high, low] => {
                    let high_value = self.constant_index(high, loop_values);
                    let low_value = self.constant_index(low, loop_values);
                    match (high_value, low_value, size) {
                        (Some(high), Some(low), Some(size)) => {
                            let Some((high, low)) = normalize_index(high, size)
                                .zip(normalize_index(low, size))
                                .filter(|(high, low)| high >= low)
                            else {
                                bits.clear();
                                continue;
                            };
                            select_ranges(bits, &[(low * element_bits, (high + 1) * element_bits)]);
                            let slice_len = (high - low + 1) as u32;
                            *current_width = match array_element {
                                Some(element) => Width::Array(slice_len, Box::new(element)),
                                None => Width::Bits(slice_len),
                            };
                        }
                        (Some(_), Some(_), None) => {
                            *certain = false;
                        }
                        _ => {
                            *certain = false;
                        }
                    }
                }
                _ => *certain = false,
            }
            if coarse {
                *certain = false;
            }
        }
        for selector in selection.fixed_width_selectors() {
            let expressions: Vec<_> = selector.exprs().collect();
            let [start_expr, size_expr] = expressions.as_slice() else {
                *certain = false;
                continue;
            };
            let Some(size) = self
                .constant_index(size_expr, loop_values)
                .and_then(|size| usize::try_from(size).ok())
            else {
                *certain = false;
                continue;
            };
            let dimension = current_width
                .array_size()
                .or(match current_width {
                    Width::Bits(size) => Some(*size),
                    _ => None,
                })
                .map(|size| size as usize);
            let array_element = match current_width {
                Width::Array(_, element) | Width::UnknownArray(element) => {
                    Some((**element).clone())
                }
                _ => None,
            };
            let element_bits = array_element
                .as_ref()
                .map(|element| width_bit_count(element, &self.scope).unwrap_or(1) as usize)
                .unwrap_or(1);
            let start = self.constant_index(start_expr, loop_values);
            let ranges = match (dimension, start) {
                (Some(dimension), Some(start)) => {
                    let Some(start) = normalize_index(start, dimension) else {
                        *certain = false;
                        continue;
                    };
                    let low = if selector
                        .direction()
                        .is_some_and(|token| token.kind() == lucid_syntax::SyntaxKind::MINUS)
                    {
                        start.checked_sub(size.saturating_sub(1))
                    } else {
                        Some(start)
                    };
                    low.filter(|low| low.checked_add(size).is_some_and(|end| end <= dimension))
                        .map(|low| vec![(low * element_bits, (low + size) * element_bits)])
                        .unwrap_or_default()
                }
                (Some(dimension), None) if size <= dimension => {
                    *certain = false;
                    (0..=dimension - size)
                        .map(|low| (low * element_bits, (low + size) * element_bits))
                        .collect()
                }
                _ => {
                    *certain = false;
                    vec![(0, usize::MAX)]
                }
            };
            select_ranges(bits, &ranges);
            *current_width = match array_element {
                Some(element) => Width::Array(size as u32, Box::new(element)),
                None => Width::Bits(size as u32),
            };
            if coarse {
                *certain = false;
            }
        }
    }

    fn constant_index(
        &self,
        expression: &ast::Expr,
        loop_values: &HashMap<String, BigInt>,
    ) -> Option<i64> {
        let mut diagnostics = Vec::new();
        let evaluated = if loop_values.is_empty() {
            evaluate(expression, &self.scope, &mut diagnostics)
        } else {
            let scope = LoopOverlayScope {
                base: &self.scope,
                loop_values,
            };
            evaluate(expression, &scope, &mut diagnostics)
        };
        evaluated.value.integer()?.to_i64()
    }

    fn flow_read_selection_indices(
        &self,
        signal: &ast::Signal,
        mut state: FlowState,
        flow_ctx: &FlowContext<'_>,
    ) -> FlowState {
        if flow_ctx.tracked_sigs.is_empty() && state.local_sigs.is_empty() {
            return state;
        }
        for expression in crate::eval::select::signal_selection_exprs(signal) {
            state = self.flow_read_expr(&expression, state, flow_ctx);
        }
        state
    }

    pub(crate) fn check_block(&mut self, block: ast::Block) {
        let _ = self.check_block_inner(block, false);
    }

    fn check_block_inner(
        &mut self,
        block: ast::Block,
        capture_widths: bool,
    ) -> Option<HashMap<String, Width>> {
        let has_local_sig = block
            .statements()
            .any(|statement| matches!(statement, ast::AlwaysStat::Sig(_)));
        if !has_local_sig {
            for statement in block.statements() {
                self.check_always_stat(statement);
            }
            return None;
        }
        let scope = self.scope.clone();
        let widths = self.widths.clone();
        let declarations = self.declarations.clone();
        let readonly = self.readonly.clone();
        let local_sigs = self.local_sigs.clone();
        for statement in block.statements() {
            self.check_always_stat(statement);
        }
        let checked_widths = capture_widths.then(|| self.widths.clone());
        self.scope = scope;
        self.widths = widths;
        self.declarations = declarations;
        self.readonly = readonly;
        self.local_sigs = local_sigs;
        checked_widths
    }

    fn check_case_block(&mut self, block: ast::CaseBlock) {
        let has_local_sig = block
            .statements()
            .any(|statement| matches!(statement, ast::AlwaysStat::Sig(_)));
        if !has_local_sig {
            for statement in block.statements() {
                self.check_always_stat(statement);
            }
            return;
        }
        let scope = self.scope.clone();
        let widths = self.widths.clone();
        let declarations = self.declarations.clone();
        let readonly = self.readonly.clone();
        let local_sigs = self.local_sigs.clone();
        for statement in block.statements() {
            self.check_always_stat(statement);
        }
        self.scope = scope;
        self.widths = widths;
        self.declarations = declarations;
        self.readonly = readonly;
        self.local_sigs = local_sigs;
    }

    fn check_always_stat(&mut self, statement: ast::AlwaysStat) {
        match statement {
            ast::AlwaysStat::Assign(assign) => self.check_assignment(assign),
            ast::AlwaysStat::If(if_stat) => self.check_if(if_stat),
            ast::AlwaysStat::Case(case_stat) => self.check_case(case_stat),
            ast::AlwaysStat::Repeat(repeat) => self.check_repeat(repeat),
            ast::AlwaysStat::Function(function) => {
                if let Some(call) = function.call() {
                    let expr = ast::Expr::FunctionCall(call);
                    let _ = self.evaluate(&expr);
                    self.record_reads(&expr);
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
        let missing_dff = self.missing_dff_suffix(&target);
        let target_value = if let Some(dff_name) = &missing_dff {
            self.emit(
                target_range,
                Severity::Error,
                crate::codes::MISSING_DFF_SUFFIX,
                format!(
                    "DFF '{dff_name}' requires a '.d' or '.q' suffix. Use '{dff_name}.d' to write to the DFF."
                ),
                Vec::new(),
            );
            for expression in crate::eval::select::signal_selection_exprs(&target) {
                let _ = self.evaluate(&expression);
            }
            ExprInfo::poison()
        } else {
            self.evaluate(&ast::Expr::Signal(target.clone()))
        };
        for expression in crate::eval::select::signal_selection_exprs(&target) {
            self.record_reads(&expression);
        }
        if missing_dff.is_none()
            && (self.readonly.contains(&full_name)
                || self.readonly.contains(&write_name)
                || self.readonly.contains(base_name)
                || (!target_value.is_poisoned() && target_value.constness.is_known()))
        {
            self.emit(
                target_range,
                Severity::Error,
                super::WRITE_READ_ONLY,
                format!(
                    "Cannot assign to read-only signal '{full_name}'. Only output ports, inout ports, local 'sig's, 'dff.d', and instance inputs can be written."
                ),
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
        if missing_dff.is_none() {
            self.record_write(&write_name, target_range);
        }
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
                    "If condition must be a single-dimensional bit value, not a multi-dimensional array or struct. Index or compare it to produce a bit value.",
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
                "Case selector must be a single-dimensional bit value, not a multi-dimensional array or struct.",
                Vec::new(),
            );
        }
        let mut values = HashSet::new();
        let mut seen_default = false;
        for element in case_stat.elements() {
            if element.is_default() {
                if seen_default {
                    self.emit(
                        element.syntax().text_range(),
                        Severity::Error,
                        crate::codes::DUPLICATE_CASE_VALUE,
                        "Duplicate 'default:' branch in case statement. Remove the extra 'default:' branch.",
                        Vec::new(),
                    );
                }
                seen_default = true;
            } else if let Some(value_expr) = element.expr() {
                let value = self.evaluate(&value_expr);
                self.record_reads(&value_expr);
                if !value.is_poisoned() && !value.constness.is_known() {
                    self.emit(
                        value_expr.syntax().text_range(),
                        Severity::Error,
                        INVALID_CONSTANT,
                        "Case branch label must be a compile-time constant (literal, const, enum variant, or parameter).",
                        Vec::new(),
                    );
                }
                if !value.is_poisoned() && !value.width().is_unknown() && !value.width().is_simple()
                {
                    self.emit(
                        value_expr.syntax().text_range(),
                        Severity::Error,
                        INVALID_DIMENSIONS,
                        "Case branch label must be a single-dimensional bit value, not an array or struct.",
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
                            "Duplicate case branch value. Each branch in a case statement must match a unique constant.",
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
                            format!(
                                "Case branch value ({value_width} bits) is wider than the case selector ({selector_width} bits) and can never match. Narrow the case value or widen the selector."
                            ),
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
                        "Unexpected content inside case branch. Place only valid always-block statements after ':'.",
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
                "Repeat statement requires 1 to 4 arguments: 'repeat (count)' or 'repeat (var, count [, start [, step]])'.",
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
                "Repeat loop variable must be a simple identifier name (e.g. 'repeat (i, 8)').",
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
                    "Repeat step cannot be 0 (would loop infinitely). Use a non-zero constant integer.",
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
            let key = vec![name.clone()];
            let previous_local = self.scope.remove_local(&key);
            let previous_width = self.widths.get(&name).cloned();
            let was_readonly = self.readonly.contains(&name);
            let width = 32;
            self.widths.insert(name.clone(), Width::Bits(width));
            self.readonly.insert(name.clone());
            if self.generic {
                self.scope.add_local(
                    key.clone(),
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
                            "Repeat loop index overflowed 64-bit integer range. Reduce the count, start, or step.",
                            Vec::new(),
                        );
                        break;
                    };
                    self.scope.add_local(
                        key.clone(),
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
                    key.clone(),
                    ExprInfo::undefined(Width::Bits(width), Constness::Fixed),
                );
                self.check_block(block);
            }
            if let Some(previous_local) = previous_local {
                self.scope.add_local(key, previous_local);
            } else {
                self.scope.remove_local(&key);
            }
            if !was_readonly {
                self.readonly.remove(&name);
            }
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
                format!(
                    "{label} must be a compile-time constant integer (literal, const, or parameter)."
                ),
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
                format!("{label} must fit in a 64-bit integer."),
                Vec::new(),
            );
        }
        result
    }
}

fn merge_branches(left: FlowState, right: FlowState) -> FlowState {
    let coverage = if left.coverage.is_empty() && right.coverage.is_empty() {
        HashMap::new()
    } else {
        let names: HashSet<_> = left
            .coverage
            .keys()
            .chain(right.coverage.keys())
            .cloned()
            .collect();
        names
            .into_iter()
            .map(|name| {
                let left_bits = left
                    .coverage
                    .get(&name)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let right_bits = right
                    .coverage
                    .get(&name)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let len = left_bits.len().max(right_bits.len());
                let merged = (0..len)
                    .map(|index| {
                        let left = left_bits.get(index).copied().unwrap_or_default();
                        let right = right_bits.get(index).copied().unwrap_or_default();
                        if left == right {
                            left
                        } else {
                            BitCoverage::Maybe
                        }
                    })
                    .collect();
                (name, merged)
            })
            .collect()
    };
    let mut reads_before_write = left.reads_before_write;
    if !right.reads_before_write.is_empty() {
        reads_before_write.extend(right.reads_before_write);
        deduplicate_accesses(&mut reads_before_write);
    }
    let loop_values = if left.loop_values.is_empty() || right.loop_values.is_empty() {
        HashMap::new()
    } else {
        left.loop_values
            .into_iter()
            .filter(|(name, value)| right.loop_values.get(name) == Some(value))
            .collect()
    };
    FlowState {
        coverage,
        local_sigs: left.local_sigs,
        reads_before_write,
        loop_values,
    }
}

fn deduplicate_accesses(accesses: &mut Vec<SignalAccess>) {
    accesses.sort_by_key(|access| (access.source, access.start, access.end, access.name.clone()));
    accesses.dedup();
}

fn select_ranges(bits: &mut Vec<(usize, usize)>, ranges: &[(usize, usize)]) {
    let mut selected = Vec::new();
    for (root, local) in bits.iter().copied() {
        for (start, end) in ranges {
            if local >= *start && local < *end {
                selected.push((root, local - start));
            }
        }
    }
    *bits = selected;
}

fn normalize_index(index: i64, size: usize) -> Option<usize> {
    let index = if index < 0 {
        i64::try_from(size).ok()?.checked_add(index)?
    } else {
        index
    };
    usize::try_from(index).ok().filter(|index| *index < size)
}

fn width_bit_count(width: &Width, scope: &dyn EvalScope) -> Option<u64> {
    fn count(width: &Width, scope: &dyn EvalScope, visited: &mut Vec<u32>) -> Option<u64> {
        match width {
            Width::Bits(width) => Some(u64::from(*width)),
            Width::Array(size, element) => {
                count(element, scope, visited)?.checked_mul(u64::from(*size))
            }
            Width::Struct(id) => {
                if visited.contains(id) {
                    return None;
                }
                let structure = scope.struct_type(*id)?;
                visited.push(*id);
                let size = structure.members.iter().try_fold(0u64, |total, member| {
                    total.checked_add(count(&member.width, scope, visited)?)
                });
                visited.pop();
                size
            }
            Width::UnknownBits | Width::UnknownArray(_) | Width::Unknown => None,
        }
    }

    count(width, scope, &mut Vec::new())
}
