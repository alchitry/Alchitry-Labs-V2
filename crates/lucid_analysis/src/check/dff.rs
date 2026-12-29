use std::collections::HashMap;

use crate::eval::EvalScope;
use alchitry_diagnostics::{Label, Severity};
use lucid_syntax::ast;

use crate::value::Width;

use super::{CheckContext, INVALID_CONSTANT, INVALID_DIMENSIONS, WRITE_READ_ONLY};

const MISSING_CLOCK: &str = crate::codes::MISSING_CLOCK;
const DFF_RESET_CONFLICT: &str = "L0412";
const UNKNOWN_DFF_CONNECTION: &str = "L0413";
const UNKNOWN_DFF_PARAMETER: &str = "L0414";

#[derive(Clone)]
struct DffConnection {
    value: Option<ast::Expr>,
    has_parens: bool,
    range: text_size::TextRange,
}

impl CheckContext<'_> {
    pub(crate) fn check_dff_instance(&mut self, dff: ast::DffDec, inherited: &[ast::Connection]) {
        let Some(name) = dff.name() else {
            return;
        };
        let name = name.text();
        let dff_width = self
            .widths
            .get(&format!("{name}.q"))
            .cloned()
            .unwrap_or(Width::Bits(1));
        let mut signal_connections = HashMap::<String, DffConnection>::new();
        let mut params = HashMap::<String, DffConnection>::new();
        let own: Vec<_> = dff
            .inst_cons()
            .map(|connections| connections.connections().collect())
            .unwrap_or_default();
        for connection in inherited.iter().chain(own.iter()) {
            let (key, value, has_parens, range, parameter) = match connection {
                ast::Connection::Param(connection) => (
                    connection
                        .name()
                        .map(|name| name.text())
                        .unwrap_or_default(),
                    connection.value(),
                    connection.has_parens(),
                    connection.syntax().text_range(),
                    true,
                ),
                ast::Connection::Sig(connection) => (
                    connection
                        .name()
                        .map(|name| name.text())
                        .unwrap_or_default(),
                    connection.value(),
                    connection.has_parens(),
                    connection.syntax().text_range(),
                    false,
                ),
            };
            let map = if parameter {
                &mut params
            } else {
                &mut signal_connections
            };
            let entry = DffConnection {
                value,
                has_parens,
                range,
            };
            if let Some(previous) = map.insert(key.clone(), entry) {
                self.emit(
                    range,
                    Severity::Error,
                    super::DUPLICATE_BODY_NAME,
                    format!(
                        "DFF connection '{key}' is already connected. Remove the duplicate connection."
                    ),
                    vec![Label {
                        file: self.file.id(self.db),
                        range: previous.range,
                        message: "previously assigned here".to_owned(),
                    }],
                );
            }
        }

        for (parameter, connection) in &params {
            if parameter != "INIT" {
                self.emit(
                    connection.range,
                    Severity::Error,
                    UNKNOWN_DFF_PARAMETER,
                    format!(
                        "Unknown DFF parameter '#{parameter}'. The only supported DFF parameter is '#INIT'."
                    ),
                    Vec::new(),
                );
            }
        }
        let clock = signal_connections.get("clk");
        if clock.is_none() {
            self.emit(
                name_range(&dff),
                Severity::Error,
                MISSING_CLOCK,
                format!(
                    "DFF '{name}' requires a '.clk(...)' connection. Add '.clk(clk)' or place the dff inside a '.clk(clk) {{ ... }}' block."
                ),
                Vec::new(),
            );
        }
        if signal_connections.contains_key("rst") && signal_connections.contains_key("arst") {
            self.emit(
                signal_connections["arst"].range,
                Severity::Error,
                DFF_RESET_CONFLICT,
                format!(
                    "DFF '{name}' cannot use both synchronous '.rst(...)' and asynchronous '.arst(...)'. Remove one of them."
                ),
                vec![Label {
                    file: self.file.id(self.db),
                    range: signal_connections["rst"].range,
                    message: "rst connected here".to_owned(),
                }],
            );
        }

        for (signal_name, connection) in &signal_connections {
            if !matches!(signal_name.as_str(), "clk" | "rst" | "arst" | "d" | "q") {
                self.emit(
                    connection.range,
                    Severity::Error,
                    UNKNOWN_DFF_CONNECTION,
                    format!(
                        "Unknown DFF port '.{signal_name}'. Valid DFF ports are '.clk', '.rst', '.arst', '.d', and '.q'."
                    ),
                    Vec::new(),
                );
                continue;
            }
            let actual = self.dff_connection_value(signal_name, connection, signal_name != "q");
            if actual.is_poisoned() {
                continue;
            }
            match signal_name.as_str() {
                "clk" | "rst" | "arst" => {
                    match actual.width() {
                        Width::Bits(1) | Width::UnknownBits => {}
                        Width::Bits(width) if width > 1 => self.emit(
                            connection.range,
                            Severity::Warning,
                            INVALID_DIMENSIONS,
                            format!(
                                "DFF '.{signal_name}' expects a 1-bit signal, but got {width} bits (upper bits will be truncated). Select a single bit such as '[0]'."
                            ),
                            Vec::new(),
                        ),
                        width if width.is_unknown() => {}
                        _ => self.emit(
                            connection.range,
                            Severity::Error,
                            INVALID_DIMENSIONS,
                            format!(
                                "DFF '.{signal_name}' must be a 1-bit value, not a multi-dimensional array or struct."
                            ),
                            Vec::new(),
                        ),
                    }
                    if signal_name == "clk"
                        && let Some(expr) = &connection.value
                    {
                        self.check_fabric_clock(expr, connection.range);
                    }
                }
                "d" => {
                    self.check_width_assignment(
                        &dff_width,
                        &actual,
                        connection.value.as_ref(),
                        connection.range,
                        "DFF d connection",
                    );
                    let previous_source = self.begin_driver_source();
                    self.record_write(&format!("{name}.d"), connection.range);
                    self.end_driver_source(previous_source);
                }
                "q" => {
                    if connection
                        .value
                        .as_ref()
                        .is_some_and(|expr| !matches!(expr, ast::Expr::Signal(_)))
                    {
                        self.emit(
                            connection.range,
                            Severity::Error,
                            UNKNOWN_DFF_CONNECTION,
                            "DFF '.q(...)' must connect directly to a writable signal name, not an expression.",
                            Vec::new(),
                        );
                        continue;
                    }
                    if let Some(ast::Expr::Signal(signal)) = &connection.value {
                        for expression in crate::eval::select::signal_selection_exprs(signal) {
                            self.record_reads(&expression);
                        }
                    }
                    let target = match &connection.value {
                        Some(ast::Expr::Signal(signal)) => {
                            let names: Vec<_> = signal.names().map(|name| name.text()).collect();
                            let full_name = names.join(".");
                            let resolved = (1..=names.len())
                                .rev()
                                .map(|length| names[..length].join("."))
                                .find(|name| self.widths.contains_key(name))
                                .or_else(|| names.first().cloned());
                            resolved.map(|write_name| (full_name, write_name))
                        }
                        None => Some(("q".to_owned(), "q".to_owned())),
                        _ => None,
                    };
                    if let Some((full_name, write_name)) = target {
                        if self.readonly.contains(&full_name) || self.readonly.contains(&write_name)
                        {
                            self.emit(
                                connection.range,
                                Severity::Error,
                                WRITE_READ_ONLY,
                                format!(
                                    "Cannot connect DFF '.q' to read-only signal '{full_name}'. Connect it to an output port, sig, or another dff's '.d' instead."
                                ),
                                Vec::new(),
                            );
                        }
                        let previous_source = self.begin_driver_source();
                        self.record_write(&write_name, connection.range);
                        self.end_driver_source(previous_source);
                    }
                    let dff_source = super::undefined_info(
                        dff_width.clone(),
                        dff.is_signed(),
                        crate::value::Constness::Dynamic,
                    );
                    self.check_width_assignment(
                        &actual.width(),
                        &dff_source,
                        None,
                        connection.range,
                        "DFF q connection",
                    );
                }
                _ => {}
            }
        }

        if let Some(initializer) = params.get("INIT") {
            let actual = self.dff_connection_value("INIT", initializer, true);
            if !actual.is_poisoned() {
                if actual.constness != crate::value::Constness::Constant {
                    self.emit(
                        initializer.range,
                        Severity::Error,
                        INVALID_CONSTANT,
                        "DFF '#INIT' value must be a compile-time constant (literal, const, or parameter).",
                        Vec::new(),
                    );
                    return;
                }
                if !actual.width().is_unknown() && !dff_width.can_assign(&actual.width()) {
                    let format_width =
                        |w: &Width| w.format_with(&|id| self.scope.struct_type(id).map(|s| s.name));
                    self.emit(
                        initializer.range,
                        Severity::Error,
                        INVALID_DIMENSIONS,
                        format!(
                            "DFF '#INIT' width {} is incompatible with DFF data width {}. Match the DFF's dimensions.",
                            format_width(&actual.width()),
                            format_width(&dff_width),
                        ),
                        Vec::new(),
                    );
                } else if initializer.value.as_ref().is_none_or(|expression| {
                    super::warns_on_truncation(expression)
                        && !(matches!(expression, ast::Expr::Signal(_))
                            && super::known_value_fits(&actual, &dff_width))
                }) && dff_width.will_truncate(&actual.width())
                {
                    let format_width =
                        |w: &Width| w.format_with(&|id| self.scope.struct_type(id).map(|s| s.name));
                    self.emit(
                        initializer.range,
                        Severity::Warning,
                        super::WIDTH_TRUNCATION,
                        format!(
                            "DFF '#INIT' value ({}) is wider than the DFF ({}) and will be truncated. Narrow the value or widen the DFF.",
                            format_width(&actual.width()),
                            format_width(&dff_width),
                        ),
                        Vec::new(),
                    );
                }
            }
        }
    }

    fn dff_connection_value(
        &mut self,
        name: &str,
        connection: &DffConnection,
        read: bool,
    ) -> crate::value::ExprInfo {
        if let Some(value) = &connection.value {
            if !read
                && let ast::Expr::Signal(signal) = value
                && let Some(dff_name) = self.missing_dff_suffix(signal)
            {
                self.emit(
                    signal.syntax().text_range(),
                    Severity::Error,
                    crate::codes::MISSING_DFF_SUFFIX,
                    format!(
                        "DFF '{dff_name}' requires a '.d' or '.q' suffix. Use '{dff_name}.d' to write to the DFF."
                    ),
                    Vec::new(),
                );
                for sel_expr in crate::eval::select::signal_selection_exprs(signal) {
                    let _ = self.evaluate(&sel_expr);
                    self.record_reads(&sel_expr);
                }
                return crate::value::ExprInfo::poison();
            }
            if read {
                self.record_reads(value);
            }
            return self.evaluate(value);
        }
        if connection.has_parens {
            let (prefix, kind) = if name == "INIT" {
                ("#", "parameter")
            } else {
                (".", "port")
            };
            self.emit(
                connection.range,
                Severity::Error,
                crate::codes::MISSING_CONNECTION_VALUE,
                format!(
                    "Missing value for {kind} '{prefix}{name}()'. Provide an expression inside '()' or omit '()' to connect to a signal named '{name}'."
                ),
                Vec::new(),
            );
            return crate::value::ExprInfo::poison();
        }
        if let Some(value) = self.scope.resolve_signal(&[name.to_owned()]) {
            if read && self.widths.contains_key(name) {
                self.facts.reads.push(super::SignalAccess {
                    name: name.to_owned(),
                    start: u32::from(connection.range.start()),
                    end: u32::from(connection.range.end()),
                    source: self.current_source,
                });
                self.mark_instance_port_connected(name);
            }
            return value;
        }
        if name != "INIT" && self.scope.is_dff(name) {
            let (suffix, action) = if read {
                ("q", "read the DFF's value")
            } else {
                ("d", "write to the DFF")
            };
            self.emit(
                connection.range,
                Severity::Error,
                crate::codes::MISSING_DFF_SUFFIX,
                format!(
                    "DFF '{name}' requires a '.d' or '.q' suffix. Connect '.{name}({name}.{suffix})' to {action}."
                ),
                Vec::new(),
            );
            return crate::value::ExprInfo::poison();
        }
        self.emit(
            connection.range,
            Severity::Error,
            UNKNOWN_DFF_CONNECTION,
            format!(
                "Shorthand DFF connection '.{name}' could not find a signal named '{name}' in scope. Pass an explicit signal like '.{name}(my_sig)' or declare '{name}'."
            ),
            Vec::new(),
        );
        crate::value::ExprInfo::poison()
    }

    fn is_compile_time_constant(&self, expr: &ast::Expr) -> bool {
        let mut ignored = Vec::new();
        let mut evaluator = crate::eval::Evaluator::new(&self.scope, &mut ignored);
        evaluator.evaluate(expr).constness.is_known()
    }

    fn fabric_clock_reason(&self, expr: &ast::Expr) -> Option<String> {
        if self.is_compile_time_constant(expr) {
            return None;
        }
        match expr {
            ast::Expr::Group(group) => group
                .expr()
                .and_then(|inner| self.fabric_clock_reason(&inner)),
            // Hardware flip-flops natively support local clock polarity inversion
            // (e.g. Xilinx IS_C_INVERTED / iCE40 SB_DFFN) without fabric routing.
            ast::Expr::Prefix(prefix)
                if matches!(
                    prefix.op(),
                    Some(ast::PrefixOp::Invert | ast::PrefixOp::Not)
                ) =>
            {
                prefix
                    .operand()
                    .and_then(|inner| self.fabric_clock_reason(&inner))
            }
            // `clk ^ CONST` / `CONST ^ clk` (e.g. configurable SPI edge polarity)
            // folds at synthesis/elaboration time to either the clock or its local inversion.
            ast::Expr::Bin(bin) if bin.op() == Some(ast::BinOp::BitXor) => {
                match (bin.lhs(), bin.rhs()) {
                    (Some(lhs), Some(rhs)) if self.is_compile_time_constant(&rhs) => {
                        self.fabric_clock_reason(&lhs)
                    }
                    (Some(lhs), Some(rhs)) if self.is_compile_time_constant(&lhs) => {
                        self.fabric_clock_reason(&rhs)
                    }
                    _ => Some("combinational logic".to_owned()),
                }
            }
            // `CONST_COND ? ~clk : clk` folds at elaboration time without a fabric clock mux.
            ast::Expr::Ternary(ternary) => {
                if ternary
                    .condition()
                    .is_some_and(|cond| self.is_compile_time_constant(&cond))
                {
                    ternary
                        .then_expr()
                        .and_then(|then_expr| self.fabric_clock_reason(&then_expr))
                        .or_else(|| {
                            ternary
                                .else_expr()
                                .and_then(|else_expr| self.fabric_clock_reason(&else_expr))
                        })
                } else {
                    Some("combinational logic".to_owned())
                }
            }
            ast::Expr::Signal(signal) => {
                let names: Vec<_> = signal.names().map(|name| name.text()).collect();
                if names.len() >= 2 && names[1] == "q" {
                    let q_name = format!("{}.q", names[0]);
                    let is_dff_q = self
                        .facts
                        .signals
                        .iter()
                        .any(|s| s.kind == super::SignalKind::DffQ && s.name == q_name);
                    is_dff_q.then(|| format!("flip-flop output '{q_name}'"))
                } else {
                    None
                }
            }
            ast::Expr::Bin(_) | ast::Expr::Prefix(_) | ast::Expr::Concat(_) | ast::Expr::Dup(_) => {
                Some("combinational logic".to_owned())
            }
            _ => None,
        }
    }

    fn check_fabric_clock(&mut self, expr: &ast::Expr, range: text_size::TextRange) {
        if let Some(reason) = self.fabric_clock_reason(expr) {
            self.emit(
                range,
                Severity::Warning,
                crate::codes::FABRIC_CLOCK,
                format!(
                    "DFF clk is driven by {reason} (fabric-generated clock); prefer a clock enable on the primary clock or a dedicated PLL/MMCM for reliable timing closure"
                ),
                Vec::new(),
            );
        }
    }
}

fn name_range(dff: &ast::DffDec) -> text_size::TextRange {
    dff.name()
        .map(|name| name.syntax().text_range())
        .unwrap_or_else(|| dff.syntax().text_range())
}
