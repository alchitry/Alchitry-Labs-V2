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
                        if width.struct_type().is_none() && !dims.is_empty() {
                            format!("{base} [({})-1:0]", super::types::product_width(&dims, 1))
                        } else {
                            self.declaration_type(Some(width), signal.is_signed())
                        }
                    } else {
                        self.declaration_type(None, signal.is_signed())
                    }
                };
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
                let target = assign
                    .target()
                    .map(|signal| self.signal(&signal, false))
                    .unwrap_or_default();
                let value = assign
                    .value()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "'x".to_owned());
                output.push_str(&format!("{padding}{target} = {value};\n"));
            }
            ast::AlwaysStat::If(if_stat) => {
                output.push_str(&padding);
                self.if_stat(output, &if_stat, indent);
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
                    let value = self.expression(&initializer);
                    output.push_str(&format!("{padding}{sv_name} = {value};\n"));
                }
                self.state.local_names.push((name, sv_name));
            }
        }
    }

    fn if_stat(&mut self, output: &mut String, if_stat: &ast::IfStat, indent: usize) {
        let padding = "    ".repeat(indent);
        let condition = if_stat
            .condition()
            .map(|value| self.expression(&value))
            .unwrap_or_else(|| "1'bx".to_owned());
        output.push_str(&format!("if ({condition}) begin\n"));
        if let Some(block) = if_stat.then_block() {
            let scope = self.state.local_names.len();
            self.block(output, &block, indent + 1);
            self.state.local_names.truncate(scope);
        }
        if let Some(otherwise) = if_stat.else_stat() {
            if let Some(next) = otherwise.if_stat() {
                output.push_str(&format!("{padding}end else "));
                self.if_stat(output, &next, indent);
            } else if let Some(block) = otherwise.block() {
                output.push_str(&format!("{padding}end else begin\n"));
                let scope = self.state.local_names.len();
                self.block(output, &block, indent + 1);
                self.state.local_names.truncate(scope);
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
        let count = self.expression(&expressions[usize::from(loop_name.is_some())]);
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
