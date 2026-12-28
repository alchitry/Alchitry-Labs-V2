use lucid_syntax::ast;

use crate::names::dff_name;

use super::{Translator, module::ModuleSections};

impl<'ctx, 'a> Translator<'ctx, 'a> {
    pub(super) fn always_block(
        &mut self,
        sections: &mut ModuleSections,
        always: &ast::AlwaysBlock,
    ) {
        for node in always.syntax().descendants() {
            if let Some(signal) = ast::SigDec::cast(node)
                && let Some(name) = signal.name()
            {
                let mut sv_name = format!("L_{}", name.text());
                let mut suffix = 1;
                while self
                    .state
                    .always_locals
                    .values()
                    .any(|existing| existing == &sv_name)
                    || self
                        .state
                        .signal_widths
                        .keys()
                        .any(|decl| crate::names::legal_name(decl.clone()) == sv_name)
                    || self
                        .state
                        .param_names
                        .iter()
                        .any(|param| crate::names::parameter_name(param) == sv_name)
                {
                    sv_name = format!("L_{}_{suffix}", name.text());
                    suffix += 1;
                }
                let ty = {
                    let base = if signal.is_signed() {
                        "logic signed"
                    } else {
                        "logic"
                    };
                    if let Some(width) = signal.width() {
                        let dims: Vec<String> = width
                            .array_sizes()
                            .filter_map(|dimension| dimension.expr())
                            .map(|expression| self.dimension_value(&expression))
                            .collect();
                        if let Some(struct_type) = width.struct_type() {
                            let names = struct_type.names().map(|n| n.text()).collect::<Vec<_>>();
                            if let Some(short_name) = names.last() {
                                let qualified_name = names.join(".");
                                if let Some(structure) = self
                                    .ctx
                                    .struct_layouts
                                    .values()
                                    .find(|s| s.name == qualified_name || s.name == *short_name)
                                {
                                    let mut shape =
                                        lucid_analysis::value::Width::Struct(structure.id);
                                    for dim_str in dims.iter().rev() {
                                        shape = match dim_str.trim().parse::<u32>() {
                                            Ok(size) => lucid_analysis::value::Width::Array(
                                                size,
                                                Box::new(shape),
                                            ),
                                            Err(_) => lucid_analysis::value::Width::UnknownArray(
                                                Box::new(shape),
                                            ),
                                        };
                                    }
                                    self.state.signal_widths.insert(sv_name.clone(), shape);
                                }
                            }
                            if !dims.is_empty() {
                                self.state.symbolic_dimensions.insert(sv_name.clone(), dims);
                            }
                            self.declaration_type(Some(width), signal.is_signed())
                        } else if !dims.is_empty() {
                            let mut shape =
                                match dims.last().and_then(|d| d.trim().parse::<u32>().ok()) {
                                    Some(bits) => lucid_analysis::value::Width::Bits(bits),
                                    None => lucid_analysis::value::Width::UnknownBits,
                                };
                            for dim_str in dims[..dims.len() - 1].iter().rev() {
                                shape = match dim_str.trim().parse::<u32>() {
                                    Ok(size) => {
                                        lucid_analysis::value::Width::Array(size, Box::new(shape))
                                    }
                                    Err(_) => {
                                        lucid_analysis::value::Width::UnknownArray(Box::new(shape))
                                    }
                                };
                            }
                            self.state.signal_widths.insert(sv_name.clone(), shape);
                            self.state
                                .symbolic_dimensions
                                .insert(sv_name.clone(), dims.clone());
                            format!("{base} [({})-1:0]", super::types::product_width(&dims, 1))
                        } else {
                            self.state
                                .signal_widths
                                .insert(sv_name.clone(), lucid_analysis::value::Width::Bits(1));
                            self.declaration_type(Some(width), signal.is_signed())
                        }
                    } else {
                        self.state
                            .signal_widths
                            .insert(sv_name.clone(), lucid_analysis::value::Width::Bits(1));
                        self.declaration_type(None, signal.is_signed())
                    }
                };
                if let Some(shape) = self.state.signal_widths.get(&sv_name).cloned()
                    && let Some(size) = self.struct_array_size(&sv_name, &shape)
                {
                    self.state.struct_array_widths.insert(sv_name.clone(), size);
                    self.state.flattened_signals.insert(sv_name.clone());
                }
                self.state
                    .local_signed
                    .insert(sv_name.clone(), signal.is_signed());
                sections
                    .declarations
                    .push_str(&format!("    {ty} {sv_name};\n"));
                self.state
                    .always_locals
                    .insert(u32::from(signal.syntax().text_range().start()), sv_name);
            }
        }
        let mut driven = Vec::new();
        for assign in always
            .syntax()
            .descendants()
            .filter_map(ast::AssignStat::cast)
        {
            let names = assign
                .target()
                .map(|target| target.names().map(|name| name.text()).collect::<Vec<_>>())
                .unwrap_or_default();
            if let [dff, field, ..] = names.as_slice()
                && field != "q"
                && self.state.dffs.contains(dff)
                && !driven.contains(dff)
            {
                driven.push(dff.clone());
            }
        }
        let scope = self.state.local_names.len();
        let output = &mut sections.always;
        output.push_str("    always_comb begin\n");
        for dff in &driven {
            output.push_str(&format!(
                "        {} = {};\n",
                dff_name(dff, "d"),
                dff_name(dff, "q")
            ));
        }
        let mut body = String::new();
        if let Some(block) = always.block() {
            self.block(&mut body, &block, 2);
        }
        sections.always.push_str(&body);
        sections.always.push_str("    end\n");
        self.state.local_names.truncate(scope);
    }

    fn block(&mut self, output: &mut String, block: &ast::Block, indent: usize) {
        for statement in block.statements() {
            self.always_stat(output, statement, indent);
        }
    }

    fn always_stat(&mut self, output: &mut String, statement: ast::AlwaysStat, indent: usize) {
        let padding = "    ".repeat(indent);
        match statement {
            ast::AlwaysStat::Assign(assign) => {
                let target_ctx = assign
                    .target()
                    .map(|signal| self.target_width_context(&signal))
                    .unwrap_or_default();
                let target = assign
                    .target()
                    .map(|signal| self.signal(&signal, false))
                    .unwrap_or_default();
                let value = assign
                    .value()
                    .map(|value| self.expression_in_context(&value, &target_ctx))
                    .unwrap_or_else(|| "'x".to_owned());
                output.push_str(&format!("{padding}{target} = {value};\n"));
            }
            ast::AlwaysStat::If(if_stat) => {
                self.emit_if_stat(output, &if_stat, indent, false);
            }
            ast::AlwaysStat::Case(case) => {
                let value = case
                    .expr()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "'x".to_owned());
                output.push_str(&format!("{padding}case ({value})\n"));
                for element in case.elements() {
                    let label = if element.is_default() {
                        "default".to_owned()
                    } else {
                        element
                            .expr()
                            .map(|value| self.expression(&value))
                            .unwrap_or_else(|| "'x".to_owned())
                    };
                    output.push_str(&format!("{padding}    {label}: begin\n"));
                    let case_scope = self.state.local_names.len();
                    if let Some(block) = element.block() {
                        for statement in block.statements() {
                            self.always_stat(output, statement, indent + 2);
                        }
                    }
                    self.state.local_names.truncate(case_scope);
                    output.push_str(&format!("{padding}    end\n"));
                }
                output.push_str(&format!("{padding}endcase\n"));
            }
            ast::AlwaysStat::Repeat(repeat) => self.repeat(output, &repeat, indent),
            ast::AlwaysStat::Function(function) => {
                if let Some(call) = function.call() {
                    let value = self.expression(&ast::Expr::FunctionCall(call));
                    output.push_str(&format!("{padding}{value};\n"));
                }
            }
            ast::AlwaysStat::Sig(signal) => {
                let Some(name) = signal.name().map(|name| name.text()) else {
                    return;
                };
                let Some(sv_name) = self
                    .state
                    .always_locals
                    .get(&u32::from(signal.syntax().text_range().start()))
                    .cloned()
                else {
                    return;
                };
                if let Some(initializer) = signal.init() {
                    let target_ctx = self.sig_dec_width_context(&signal);
                    let value = self.expression_in_context(&initializer, &target_ctx);
                    output.push_str(&format!("{padding}{sv_name} = {value};\n"));
                }
                self.state.local_names.push((name, sv_name));
            }
        }
    }

    fn emit_if_stat(
        &mut self,
        output: &mut String,
        if_stat: &ast::IfStat,
        indent: usize,
        is_else_if: bool,
    ) {
        let padding = "    ".repeat(indent);
        if self.state.monomorphized
            && let Some(cond) = if_stat.condition()
            && !self.references_locals(&cond)
            && let Some(info) = self.expression_info(&cond)
            && info.info.constness.is_known()
        {
            match info.info.value.logical_truth() {
                lucid_analysis::value::Bit::B1 => {
                    if is_else_if {
                        output.push_str(&format!("{padding}end else begin\n"));
                        if let Some(block) = if_stat.then_block() {
                            let scope = self.state.local_names.len();
                            self.block(output, &block, indent + 1);
                            self.state.local_names.truncate(scope);
                        }
                        output.push_str(&format!("{padding}end\n"));
                    } else if let Some(block) = if_stat.then_block() {
                        let scope = self.state.local_names.len();
                        self.block(output, &block, indent);
                        self.state.local_names.truncate(scope);
                    }
                    return;
                }
                lucid_analysis::value::Bit::B0 => {
                    if let Some(otherwise) = if_stat.else_stat() {
                        if let Some(next) = otherwise.if_stat() {
                            self.emit_if_stat(output, &next, indent, is_else_if);
                        } else if let Some(block) = otherwise.block() {
                            if is_else_if {
                                output.push_str(&format!("{padding}end else begin\n"));
                                let scope = self.state.local_names.len();
                                self.block(output, &block, indent + 1);
                                self.state.local_names.truncate(scope);
                                output.push_str(&format!("{padding}end\n"));
                            } else {
                                let scope = self.state.local_names.len();
                                self.block(output, &block, indent);
                                self.state.local_names.truncate(scope);
                            }
                        } else if is_else_if {
                            output.push_str(&format!("{padding}end\n"));
                        }
                    } else if is_else_if {
                        output.push_str(&format!("{padding}end\n"));
                    }
                    return;
                }
                _ => {}
            }
        }

        let condition = if_stat
            .condition()
            .map(|value| self.expression(&value))
            .unwrap_or_else(|| "1'bx".to_owned());
        if is_else_if {
            output.push_str(&format!("{padding}end else if ({condition}) begin\n"));
        } else {
            output.push_str(&format!("{padding}if ({condition}) begin\n"));
        }
        if let Some(block) = if_stat.then_block() {
            let scope = self.state.local_names.len();
            self.block(output, &block, indent + 1);
            self.state.local_names.truncate(scope);
        }
        if let Some(otherwise) = if_stat.else_stat() {
            if let Some(next) = otherwise.if_stat() {
                self.emit_if_stat(output, &next, indent, true);
            } else if let Some(block) = otherwise.block() {
                output.push_str(&format!("{padding}end else begin\n"));
                let scope = self.state.local_names.len();
                self.block(output, &block, indent + 1);
                self.state.local_names.truncate(scope);
                output.push_str(&format!("{padding}end\n"));
            } else {
                output.push_str(&format!("{padding}end\n"));
            }
        } else {
            output.push_str(&format!("{padding}end\n"));
        }
    }

    fn repeat(&mut self, output: &mut String, repeat: &ast::RepeatStat, indent: usize) {
        let expressions = repeat.expressions().collect::<Vec<_>>();
        if expressions.is_empty() {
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
        let count_expr = &expressions[usize::from(loop_name.is_some())];
        if self.state.monomorphized
            && !self.references_locals(count_expr)
            && let Some(info) = self.expression_info(count_expr)
            && info.info.constness.is_known()
            && info
                .info
                .value
                .integer()
                .is_some_and(|val| val <= num_bigint::BigInt::from(0))
        {
            return;
        }
        let count = self.expression(count_expr);
        let start = expressions
            .get(2)
            .map(|value| format!("32'({})", self.expression(value)))
            .unwrap_or_else(|| "32'd0".to_owned());
        let step = expressions
            .get(3)
            .map(|value| format!("32'({})", self.expression(value)))
            .unwrap_or_else(|| "32'd1".to_owned());
        let suffix = format!(
            "{}_{}",
            loop_name.as_deref().unwrap_or("loop"),
            u32::from(repeat.syntax().text_range().start())
        );
        let counter = format!("RC_{suffix}");
        let padding = "    ".repeat(indent);
        // Lucid repeat variables are unsigned 32-bit values, as in Labs.
        output.push_str(&format!("{padding}begin : repeatBlock_{suffix}\n"));
        if let Some(name) = &loop_name {
            let variable = format!("R_{name}");
            self.state
                .signal_widths
                .insert(variable.clone(), lucid_analysis::value::Width::Bits(32));
            self.state
                .symbolic_dimensions
                .insert(variable.clone(), vec!["32".to_owned()]);
            self.state.local_signed.insert(variable.clone(), false);
            output.push_str(&format!(
                "{}logic [31:0] {variable}, {counter};\n",
                "    ".repeat(indent + 1)
            ));
            self.state.local_names.push((name.clone(), variable));
        } else {
            output.push_str(&format!(
                "{}logic [31:0] {counter};\n",
                "    ".repeat(indent + 1)
            ));
        }
        output.push_str(&format!(
            "{}for ({counter} = 32'd0; {counter} < {count}; {counter} = {counter} + 32'd1) begin\n",
            "    ".repeat(indent + 1)
        ));
        if let Some(name) = &loop_name {
            let variable = format!("R_{name}");
            output.push_str(&format!(
                "{}{} = {start} + ({counter} * {step});\n",
                "    ".repeat(indent + 2),
                variable
            ));
        }
        let scope = self.state.local_names.len();
        if let Some(block) = repeat.block() {
            self.block(output, &block, indent + 2);
        }
        self.state.local_names.truncate(scope);
        if loop_name.is_some() {
            self.state.local_names.pop();
        }
        output.push_str(&format!("{}end\n{padding}end\n", "    ".repeat(indent + 1)));
    }
}
