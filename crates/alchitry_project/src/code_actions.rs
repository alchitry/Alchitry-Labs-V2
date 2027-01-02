use std::collections::{HashMap, HashSet};

use alchitry_diagnostics::{Diagnostic, FileId};
use lucid_analysis::{
    Direction, ModuleRef, ParamEnv, codes, default_env, global_scope, module_interface,
    module_types, project_index, value::Width,
};
use lucid_syntax::{SyntaxKind, SyntaxNode, ast};
use text_size::{TextRange, TextSize};

use crate::{Language, Workspace};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeActionKind {
    QuickFix,
    Refactor,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceCodeAction {
    pub title: String,
    pub kind: CodeActionKind,
    pub edits: Vec<(FileId, TextRange, String)>,
    pub is_preferred: bool,
    pub diagnostic_code: Option<String>,
}

impl Workspace {
    pub fn code_actions(&mut self, file: FileId, range: TextRange) -> Vec<WorkspaceCodeAction> {
        let Some(file_data) = self.file(file).cloned() else {
            return Vec::new();
        };
        let diagnostics: Vec<Diagnostic> = self
            .diagnostics()
            .into_iter()
            .filter(|diagnostic| diagnostic.file == file)
            .collect();
        let text = &file_data.text;
        let query_range = normalize_query_range(text, range);

        if file_data.language == Language::Acf {
            return self.acf_code_actions(file, text, query_range, &diagnostics);
        }
        if matches!(
            file_data.language,
            Language::SystemVerilog | Language::SystemVerilogHeader
        ) {
            return self.sv_code_actions(file, text, query_range, &diagnostics);
        }
        if file_data.language != Language::Lucid {
            return Vec::new();
        }
        let parsed = lucid_syntax::parse(text);
        let root = parsed.tree();

        let mut actions = Vec::new();
        self.collect_lucid_file_actions(file, text, &root, query_range, &diagnostics, &mut actions);
        for item in root.items() {
            let ast::Item::Module(module) = item else {
                continue;
            };
            if !ranges_intersect(module.syntax().text_range(), query_range) {
                continue;
            }
            self.collect_module_code_actions(
                file,
                text,
                &module,
                query_range,
                &diagnostics,
                &mut actions,
            );
        }

        // Deduplicate by title and edits while preserving stable order.
        let mut seen = HashSet::new();
        actions.retain(|action| seen.insert((action.title.clone(), action.edits.clone())));
        actions.sort_by_key(|action| {
            (
                match action.kind {
                    CodeActionKind::QuickFix => 0u8,
                    CodeActionKind::Refactor => 1u8,
                },
                u8::from(!action.is_preferred),
            )
        });
        actions
    }

    fn collect_module_code_actions(
        &self,
        file: FileId,
        text: &str,
        module: &ast::Module,
        range: TextRange,
        diagnostics: &[Diagnostic],
        actions: &mut Vec<WorkspaceCodeAction>,
    ) {
        let scope_signals = collect_module_signals(module);
        let wired_instance_ports = collect_wired_instance_ports(module);
        let signal_widths = self.collect_module_signal_widths(module);

        // 1. Missing port / clock connections on DFFs and module instances.
        if let Some(body) = module.body() {
            for node in body.syntax().descendants() {
                if !ranges_intersect(node.text_range(), range) {
                    continue;
                }
                if let Some(dff) = ast::DffDec::cast(node.clone()) {
                    collect_dff_connection_actions(
                        file,
                        text,
                        &dff,
                        &scope_signals,
                        diagnostics,
                        actions,
                    );
                    self.collect_dff_diagnostic_actions(file, text, &dff, diagnostics, actions);
                } else if let Some(instance) = ast::ModuleInst::cast(node.clone()) {
                    self.collect_instance_connection_actions(
                        file,
                        text,
                        &instance,
                        &scope_signals,
                        &wired_instance_ports,
                        diagnostics,
                        actions,
                    );
                    self.collect_instance_diagnostic_actions(
                        file,
                        text,
                        &instance,
                        diagnostics,
                        actions,
                    );
                }
            }
        }

        // 2. Missing FSM/enum case branches and missing default branch on innermost matching case.
        if let Some(case_stat) = find_innermost_case(module, range) {
            self.collect_case_actions(file, text, module, &case_stat, diagnostics, actions);
        }

        // 3. Drive undriven output / inout / sig / dff.d / latch in always block.
        collect_drive_signal_actions(
            file,
            text,
            module,
            range,
            &signal_widths,
            diagnostics,
            actions,
        );

        // 4. Remove unused signal / constant / duplicate assignment.
        collect_removal_actions(file, text, module, range, diagnostics, actions);
    }

    fn collect_module_signal_widths(&self, module: &ast::Module) -> HashMap<String, Width> {
        let Some(module_name) = module.name().map(|name| name.text()) else {
            return HashMap::new();
        };
        let index = project_index(&self.db, self.project);
        let Some(ModuleRef::Lucid(module_id)) = index.module(&module_name) else {
            return HashMap::new();
        };
        let types = module_types(&self.db, self.project, module_id);
        types
            .declarations
            .iter()
            .map(|decl| (decl.name.clone(), decl.width.clone()))
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_instance_connection_actions(
        &self,
        file: FileId,
        text: &str,
        instance: &ast::ModuleInst,
        scope_signals: &ModuleSignals,
        wired_instance_ports: &HashSet<String>,
        diagnostics: &[Diagnostic],
        actions: &mut Vec<WorkspaceCodeAction>,
    ) {
        let Some(module_name) = instance.module_name().map(|name| name.text()) else {
            return;
        };
        let Some(instance_name) = instance.name().map(|name| name.text()) else {
            return;
        };
        let index = project_index(&self.db, self.project);
        let Some(module_ref) = index.module(&module_name) else {
            return;
        };
        let interface = match module_ref {
            ModuleRef::Lucid(module_id) => {
                let env = default_env(&self.db, self.project, module_id);
                module_interface(&self.db, self.project, module_ref, *env).clone()
            }
            ModuleRef::External(_) => {
                let env = ParamEnv::new(&self.db, Vec::new());
                module_interface(&self.db, self.project, module_ref, env).clone()
            }
        };

        let mut connected_ports = inherited_port_connections(instance.syntax());
        if let Some(inst_cons) = instance.inst_cons() {
            for connection in inst_cons.connections() {
                if let ast::Connection::Sig(sig_con) = connection
                    && let Some(name) = sig_con.name()
                {
                    connected_ports.insert(name.text());
                }
            }
        }

        let mut missing_ports = Vec::new();
        for port in &interface.ports {
            if !matches!(port.direction, Direction::Input | Direction::InOut) {
                continue;
            }
            if module_name == "clk_wiz_0" && port.name == "resetn" {
                continue;
            }
            if connected_ports.contains(&port.name)
                || wired_instance_ports.contains(&format!("{instance_name}.{}", port.name))
            {
                continue;
            }
            let expr = suggest_port_expr(&port.name, port.direction, &port.width, scope_signals);
            missing_ports.push((port.name.clone(), port.direction, expr));
        }

        if missing_ports.is_empty() {
            return;
        }

        let instance_range = instance.syntax().text_range();
        let has_missing_port_diag = diagnostics.iter().any(|diag| {
            diag.code == codes::MISSING_PORT && ranges_intersect(instance_range, diag.range)
        });
        let diag_code = has_missing_port_diag.then(|| codes::MISSING_PORT.to_owned());

        if missing_ports.len() == 1 {
            let (port_name, _, expr) = &missing_ports[0];
            let conn = format!(".{port_name}({expr})");
            if let Some((edit_range, replacement)) =
                insert_connections_edit(text, instance.syntax(), instance.inst_cons(), &[conn])
            {
                actions.push(WorkspaceCodeAction {
                    title: format!("Connect missing .{port_name}({expr})"),
                    kind: CodeActionKind::QuickFix,
                    edits: vec![(file, edit_range, replacement)],
                    is_preferred: true,
                    diagnostic_code: diag_code,
                });
            }
            return;
        }

        let all_conns: Vec<String> = missing_ports
            .iter()
            .map(|(port_name, _, expr)| format!(".{port_name}({expr})"))
            .collect();
        let all_inputs = missing_ports
            .iter()
            .all(|(_, direction, _)| *direction == Direction::Input);
        let all_title = if all_inputs {
            "Connect all missing input ports".to_owned()
        } else {
            "Connect all missing required ports".to_owned()
        };
        if let Some((edit_range, replacement)) =
            insert_connections_edit(text, instance.syntax(), instance.inst_cons(), &all_conns)
        {
            actions.push(WorkspaceCodeAction {
                title: all_title,
                kind: CodeActionKind::QuickFix,
                edits: vec![(file, edit_range, replacement)],
                is_preferred: true,
                diagnostic_code: diag_code.clone(),
            });
        }

        for (port_name, _, expr) in &missing_ports {
            let conn = format!(".{port_name}({expr})");
            if let Some((edit_range, replacement)) =
                insert_connections_edit(text, instance.syntax(), instance.inst_cons(), &[conn])
            {
                actions.push(WorkspaceCodeAction {
                    title: format!("Connect missing .{port_name}({expr})"),
                    kind: CodeActionKind::QuickFix,
                    edits: vec![(file, edit_range, replacement)],
                    is_preferred: false,
                    diagnostic_code: diag_code.clone(),
                });
            }
        }
    }

    fn collect_case_actions(
        &self,
        file: FileId,
        text: &str,
        module: &ast::Module,
        case_stat: &ast::CaseStat,
        diagnostics: &[Diagnostic],
        actions: &mut Vec<WorkspaceCodeAction>,
    ) {
        let has_default = case_stat.elements().any(|element| element.is_default());
        let case_range = case_stat.syntax().text_range();
        let enclosing_always_range = case_stat
            .syntax()
            .ancestors()
            .find_map(ast::AlwaysBlock::cast)
            .map(|always| always.syntax().text_range())
            .unwrap_or(case_range);
        let latch_diag = diagnostics.iter().any(|diag| {
            diag.code == codes::LATCH_IN_ALWAYS
                && ranges_intersect(enclosing_always_range, diag.range)
        });

        // Resolve associated enum for the case expression (if any).
        if let Some((enum_prefix, all_variants)) = self.resolve_case_enum(module, case_stat) {
            let mut handled = HashSet::new();
            for element in case_stat.elements() {
                if let Some(ast::Expr::Signal(signal)) = element.expr() {
                    let parts: Vec<String> = signal.names().map(|name| name.text()).collect();
                    if parts.len() >= 2
                        && parts[..parts.len() - 1].join(".") == enum_prefix
                        && let Some(variant) = parts.last()
                    {
                        handled.insert(variant.clone());
                    }
                }
            }
            let missing: Vec<String> = all_variants
                .into_iter()
                .filter(|variant| !handled.contains(variant))
                .collect();
            if !missing.is_empty()
                && let Some((edit_range, replacement)) =
                    insert_case_branches_edit(text, case_stat, &enum_prefix, &missing)
            {
                let is_quick_fix = !has_default || latch_diag;
                actions.push(WorkspaceCodeAction {
                    title: "Add missing FSM/enum case branches".to_owned(),
                    kind: if is_quick_fix {
                        CodeActionKind::QuickFix
                    } else {
                        CodeActionKind::Refactor
                    },
                    edits: vec![(file, edit_range, replacement)],
                    is_preferred: latch_diag || !has_default,
                    diagnostic_code: latch_diag.then(|| codes::LATCH_IN_ALWAYS.to_owned()),
                });
            }
        }

        if !has_default
            && let Some((edit_range, replacement)) = insert_default_case_edit(text, case_stat)
        {
            actions.push(WorkspaceCodeAction {
                title: "Add default branch".to_owned(),
                kind: if latch_diag {
                    CodeActionKind::QuickFix
                } else {
                    CodeActionKind::Refactor
                },
                edits: vec![(file, edit_range, replacement)],
                is_preferred: false,
                diagnostic_code: latch_diag.then(|| codes::LATCH_IN_ALWAYS.to_owned()),
            });
        }
    }

    fn resolve_case_enum(
        &self,
        module: &ast::Module,
        case_stat: &ast::CaseStat,
    ) -> Option<(String, Vec<String>)> {
        let local_enums = collect_local_enums(module);

        // 1. Check existing case branch labels (e.g., `State.IDLE:` or `Types.State.IDLE:`).
        for element in case_stat.elements() {
            if let Some(ast::Expr::Signal(signal)) = element.expr() {
                let parts: Vec<String> = signal.names().map(|name| name.text()).collect();
                if parts.len() >= 2 {
                    let prefix_parts = &parts[..parts.len() - 1];
                    if let Some(resolved) = self.lookup_enum(prefix_parts, &local_enums) {
                        return Some(resolved);
                    }
                }
            }
        }

        // Determine scrutinee signal name (e.g., `state` from `state.q` or `cur_state`).
        let (base_name, is_dff_q) = match case_stat.expr()? {
            ast::Expr::Signal(signal) => {
                let parts: Vec<String> = signal.names().map(|name| name.text()).collect();
                match parts.as_slice() {
                    [name] => (name.clone(), false),
                    [name, field] if field == "q" => (name.clone(), true),
                    _ => return None,
                }
            }
            _ => return None,
        };

        // 2. Check declaration width (`$width(State)` / `State.WIDTH`) or initializer (`#INIT(State.IDLE)`).
        if let Some(body) = module.body() {
            for node in body.syntax().descendants() {
                if is_dff_q {
                    if let Some(dff) = ast::DffDec::cast(node)
                        && dff.name().is_some_and(|name| name.text() == base_name)
                    {
                        if let Some(width) = dff.width()
                            && let Some(resolved) =
                                self.enum_from_signal_width(&width, &local_enums)
                        {
                            return Some(resolved);
                        }
                        if let Some(inst_cons) = dff.inst_cons() {
                            for connection in inst_cons.connections() {
                                if let ast::Connection::Param(param) = connection
                                    && param.name().is_some_and(|name| name.text() == "INIT")
                                    && let Some(ast::Expr::Signal(signal)) = param.value()
                                {
                                    let parts: Vec<String> =
                                        signal.names().map(|name| name.text()).collect();
                                    if parts.len() >= 2
                                        && let Some(resolved) = self
                                            .lookup_enum(&parts[..parts.len() - 1], &local_enums)
                                    {
                                        return Some(resolved);
                                    }
                                }
                            }
                        }
                    }
                } else if let Some(sig) = ast::SigDec::cast(node)
                    && sig.name().is_some_and(|name| name.text() == base_name)
                {
                    if let Some(width) = sig.width()
                        && let Some(resolved) = self.enum_from_signal_width(&width, &local_enums)
                    {
                        return Some(resolved);
                    }
                    if let Some(ast::Expr::Signal(signal)) = sig.init() {
                        let parts: Vec<String> = signal.names().map(|name| name.text()).collect();
                        if parts.len() >= 2
                            && let Some(resolved) =
                                self.lookup_enum(&parts[..parts.len() - 1], &local_enums)
                        {
                            return Some(resolved);
                        }
                    }
                }
            }
        }

        // Check port declarations if scrutinee is a module port.
        if !is_dff_q && let Some(port_list) = module.port_list() {
            for port in port_list.ports() {
                if port.name().is_some_and(|name| name.text() == base_name)
                    && let Some(width) = port.width()
                    && let Some(resolved) = self.enum_from_signal_width(&width, &local_enums)
                {
                    return Some(resolved);
                }
            }
        }

        // 3. Check assignments to `<base>.d = Enum.VARIANT` or `<base> = Enum.VARIANT` in always blocks.
        if let Some(body) = module.body() {
            for node in body.syntax().descendants() {
                let Some(assign) = ast::AssignStat::cast(node) else {
                    continue;
                };
                let (Some(target), Some(ast::Expr::Signal(value_sig))) =
                    (assign.target(), assign.value())
                else {
                    continue;
                };
                let target_parts: Vec<String> = target.names().map(|name| name.text()).collect();
                let target_matches = if is_dff_q {
                    target_parts.len() == 2
                        && target_parts[0] == base_name
                        && target_parts[1] == "d"
                } else {
                    target_parts.len() == 1 && target_parts[0] == base_name
                };
                if !target_matches {
                    continue;
                }
                let value_parts: Vec<String> = value_sig.names().map(|name| name.text()).collect();
                if value_parts.len() >= 2
                    && let Some(resolved) =
                        self.lookup_enum(&value_parts[..value_parts.len() - 1], &local_enums)
                {
                    return Some(resolved);
                }
            }
        }

        None
    }

    fn enum_from_signal_width(
        &self,
        width: &ast::SignalWidth,
        local_enums: &HashMap<String, Vec<String>>,
    ) -> Option<(String, Vec<String>)> {
        for size in width.array_sizes() {
            let Some(expr) = size.expr() else {
                continue;
            };
            match expr {
                ast::Expr::FunctionCall(call)
                    if call
                        .function_id()
                        .is_some_and(|token| token.text() == "$width") =>
                {
                    if let Some(ast::Expr::Signal(arg)) = call.args().next() {
                        let parts: Vec<String> = arg.names().map(|name| name.text()).collect();
                        if let Some(resolved) = self.lookup_enum(&parts, local_enums) {
                            return Some(resolved);
                        }
                    }
                }
                ast::Expr::Signal(signal) => {
                    let parts: Vec<String> = signal.names().map(|name| name.text()).collect();
                    if parts.len() >= 2
                        && parts.last().is_some_and(|last| last == "WIDTH")
                        && let Some(resolved) =
                            self.lookup_enum(&parts[..parts.len() - 1], local_enums)
                    {
                        return Some(resolved);
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn lookup_enum(
        &self,
        parts: &[String],
        local_enums: &HashMap<String, Vec<String>>,
    ) -> Option<(String, Vec<String>)> {
        match parts {
            [name] => local_enums
                .get(name)
                .map(|variants| (name.clone(), variants.clone())),
            [global_name, enum_name] => {
                let index = project_index(&self.db, self.project);
                let global_id = index
                    .globals
                    .iter()
                    .find(|(name, _)| name == global_name)
                    .map(|(_, id)| *id)?;
                let scope = global_scope(&self.db, self.project, global_id);
                let enum_info = scope.enums.iter().find(|info| info.name == *enum_name)?;
                Some((
                    format!("{global_name}.{enum_name}"),
                    enum_info
                        .variants
                        .iter()
                        .map(|(variant, _)| variant.clone())
                        .collect(),
                ))
            }
            _ => None,
        }
    }
}

#[derive(Default)]
struct ModuleSignals {
    inputs: Vec<String>,
    inouts: Vec<String>,
    sigs: Vec<String>,
}

impl ModuleSignals {
    fn all_readable(&self) -> impl Iterator<Item = &str> {
        self.inputs
            .iter()
            .chain(self.sigs.iter())
            .chain(self.inouts.iter())
            .map(String::as_str)
    }

    fn find_clock(&self) -> String {
        if let Some(exact) = self.all_readable().find(|name| *name == "clk") {
            return exact.to_owned();
        }
        if let Some(exact) = self.all_readable().find(|name| *name == "clock") {
            return exact.to_owned();
        }
        if let Some(matched) = self.all_readable().find(|name| {
            let lower = name.to_ascii_lowercase();
            lower.ends_with("_clk") || lower.starts_with("clk_") || lower.contains("clock")
        }) {
            return matched.to_owned();
        }
        "clk".to_owned()
    }

    fn find_reset(&self) -> Option<String> {
        for candidate in ["rst", "reset", "rst_n", "arst"] {
            if let Some(exact) = self.all_readable().find(|name| *name == candidate) {
                return Some(exact.to_owned());
            }
        }
        self.all_readable()
            .find(|name| {
                let lower = name.to_ascii_lowercase();
                lower.ends_with("_rst") || lower.starts_with("rst_") || lower.contains("reset")
            })
            .map(str::to_owned)
    }
}

fn collect_module_signals(module: &ast::Module) -> ModuleSignals {
    let mut signals = ModuleSignals::default();
    if let Some(port_list) = module.port_list() {
        for port in port_list.ports() {
            let Some(name) = port.name().map(|name| name.text()) else {
                continue;
            };
            match port
                .direction()
                .and_then(|dir| dir.token())
                .map(|token| token.kind())
            {
                Some(SyntaxKind::INPUT_KW) => signals.inputs.push(name),
                Some(SyntaxKind::INOUT_KW) => signals.inouts.push(name),
                _ => {}
            }
        }
    }
    if let Some(body) = module.body() {
        for stat in body.stats() {
            if let ast::Stat::Sig(sig) = stat
                && let Some(name) = sig.name().map(|name| name.text())
            {
                signals.sigs.push(name);
            }
        }
    }
    signals
}

fn collect_wired_instance_ports(module: &ast::Module) -> HashSet<String> {
    module
        .body()
        .into_iter()
        .flat_map(|body| body.syntax().descendants())
        .filter_map(|node| {
            let signal = if let Some(assign) = ast::AssignStat::cast(node.clone()) {
                assign.target()
            } else if let Some(ast::Connection::Sig(sig_con)) = ast::Connection::cast(node) {
                match sig_con.value() {
                    Some(ast::Expr::Signal(signal)) => Some(signal),
                    _ => None,
                }
            } else {
                None
            }?;
            let names: Vec<_> = signal.names().map(|name| name.text()).collect();
            (names.len() >= 2).then(|| format!("{}.{}", names[0], names[1]))
        })
        .collect()
}

fn collect_local_enums(module: &ast::Module) -> HashMap<String, Vec<String>> {
    let mut enums = HashMap::new();
    if let Some(body) = module.body() {
        for stat in body.stats() {
            if let ast::Stat::Enum(enum_dec) = stat
                && let Some(name) = enum_dec.name().map(|name| name.text())
            {
                let variants: Vec<String> = enum_dec
                    .variants()
                    .map(|variant| variant.text())
                    .filter(|variant| !variant.is_empty() && variant != "WIDTH")
                    .collect();
                if !variants.is_empty() {
                    enums.insert(name, variants);
                }
            }
        }
    }
    enums
}

fn inherited_port_connections(node: &SyntaxNode) -> HashSet<String> {
    let mut connected = HashSet::new();
    for ancestor in node.ancestors().skip(1) {
        if let Some(assign_block) = ast::AssignBlock::cast(ancestor)
            && let Some(con_list) = assign_block.con_list()
        {
            for connection in con_list.connections() {
                if let ast::Connection::Sig(sig_con) = connection
                    && let Some(name) = sig_con.name()
                {
                    connected.insert(name.text());
                }
            }
        }
    }
    connected
}

fn suggest_port_expr(
    port_name: &str,
    direction: Direction,
    width: &Width,
    scope_signals: &ModuleSignals,
) -> String {
    if direction == Direction::InOut {
        if let Some(exact) = scope_signals.inouts.iter().find(|name| *name == port_name) {
            return exact.clone();
        }
        if let Some(first) = scope_signals.inouts.first() {
            return first.clone();
        }
        return port_name.to_owned();
    }

    // Exact match against inputs or module signals.
    if let Some(exact) = scope_signals.all_readable().find(|name| *name == port_name) {
        return exact.to_owned();
    }

    let lower = port_name.to_ascii_lowercase();
    if lower == "clk" || lower == "clock" || lower.ends_with("_clk") {
        return scope_signals.find_clock();
    }
    if (lower == "rst" || lower == "reset" || lower == "rst_n" || lower == "arst")
        && let Some(rst) = scope_signals.find_reset()
    {
        return rst;
    }

    default_value_for_width(width)
}

fn default_value_for_width(width: &Width) -> String {
    match width {
        Width::Array(size, element) => {
            format!("{size}x{{{{{}}}}}", default_value_for_nested_width(element))
        }
        Width::Bits(_) | Width::UnknownBits | Width::Unknown | Width::Struct(_) => "0".to_owned(),
        Width::UnknownArray(element) => {
            format!("1x{{{{{}}}}}", default_value_for_nested_width(element))
        }
    }
}

fn default_value_for_nested_width(width: &Width) -> String {
    match width {
        Width::Bits(bits) if *bits > 1 => format!("{bits}b0"),
        Width::Bits(_) | Width::UnknownBits | Width::Unknown | Width::Struct(_) => "0".to_owned(),
        Width::Array(size, element) => {
            format!("{size}x{{{{{}}}}}", default_value_for_nested_width(element))
        }
        Width::UnknownArray(element) => {
            format!("1x{{{{{}}}}}", default_value_for_nested_width(element))
        }
    }
}

fn collect_dff_connection_actions(
    file: FileId,
    text: &str,
    dff: &ast::DffDec,
    scope_signals: &ModuleSignals,
    diagnostics: &[Diagnostic],
    actions: &mut Vec<WorkspaceCodeAction>,
) {
    let mut connected = inherited_port_connections(dff.syntax());
    if let Some(inst_cons) = dff.inst_cons() {
        for connection in inst_cons.connections() {
            if let ast::Connection::Sig(sig_con) = connection
                && let Some(name) = sig_con.name()
            {
                connected.insert(name.text());
            }
        }
    }

    let dff_range = dff.syntax().text_range();
    let has_missing_clk_diag = diagnostics
        .iter()
        .any(|diag| diag.code == codes::MISSING_CLOCK && ranges_intersect(dff_range, diag.range));

    let missing_clk = !connected.contains("clk");
    let has_rst = connected.contains("rst") || connected.contains("arst");

    if missing_clk {
        let clk_expr = scope_signals.find_clock();
        let clk_conn = format!(".clk({clk_expr})");
        let diag_code = has_missing_clk_diag.then(|| codes::MISSING_CLOCK.to_owned());
        if let Some((edit_range, replacement)) = insert_connections_edit(
            text,
            dff.syntax(),
            dff.inst_cons(),
            std::slice::from_ref(&clk_conn),
        ) {
            actions.push(WorkspaceCodeAction {
                title: format!("Connect missing .clk({clk_expr})"),
                kind: CodeActionKind::QuickFix,
                edits: vec![(file, edit_range, replacement)],
                is_preferred: true,
                diagnostic_code: diag_code.clone(),
            });
        }

        if !has_rst && let Some(rst_expr) = scope_signals.find_reset() {
            let rst_conn = format!(".rst({rst_expr})");
            if let Some((edit_range, replacement)) =
                insert_connections_edit(text, dff.syntax(), dff.inst_cons(), &[clk_conn, rst_conn])
            {
                actions.push(WorkspaceCodeAction {
                    title: format!("Connect .clk({clk_expr}) and .rst({rst_expr})"),
                    kind: CodeActionKind::QuickFix,
                    edits: vec![(file, edit_range, replacement)],
                    is_preferred: false,
                    diagnostic_code: diag_code,
                });
            }
        }
    } else if !has_rst && let Some(rst_expr) = scope_signals.find_reset() {
        let rst_conn = format!(".rst({rst_expr})");
        if let Some((edit_range, replacement)) =
            insert_connections_edit(text, dff.syntax(), dff.inst_cons(), &[rst_conn])
        {
            actions.push(WorkspaceCodeAction {
                title: format!("Connect .rst({rst_expr})"),
                kind: CodeActionKind::Refactor,
                edits: vec![(file, edit_range, replacement)],
                is_preferred: false,
                diagnostic_code: None,
            });
        }
    }
}

pub(crate) fn insert_connections_edit(
    text: &str,
    decl_node: &SyntaxNode,
    inst_cons: Option<ast::InstCons>,
    connections: &[String],
) -> Option<(TextRange, String)> {
    if connections.is_empty() {
        return None;
    }

    if let Some(inst_cons) = inst_cons {
        let mut l_paren_end = None;
        let mut r_paren_start = None;
        for element in inst_cons.syntax().children_with_tokens() {
            if let Some(token) = element.into_token() {
                match token.kind() {
                    SyntaxKind::L_PAREN if l_paren_end.is_none() => {
                        l_paren_end = Some(usize::from(token.text_range().end()));
                    }
                    SyntaxKind::R_PAREN => {
                        r_paren_start = Some(usize::from(token.text_range().start()));
                    }
                    _ => {}
                }
            }
        }
        let l_end = l_paren_end?;
        let r_start = r_paren_start?;
        let inside = text.get(l_end..r_start)?;
        let is_multiline = inside.contains('\n');
        let existing: Vec<ast::Connection> = inst_cons.connections().collect();

        if existing.is_empty() {
            let edit_range = TextRange::new(
                TextSize::from(u32::try_from(l_end).ok()?),
                TextSize::from(u32::try_from(r_start).ok()?),
            );
            if is_multiline {
                let decl_indent = line_indent(text, usize::from(decl_node.text_range().start()));
                let unit = indent_unit(text);
                let item_indent = format!("{decl_indent}{unit}");
                let body = connections.join(&format!(",\n{item_indent}"));
                return Some((edit_range, format!("\n{item_indent}{body}\n{decl_indent}")));
            }
            return Some((edit_range, connections.join(", ")));
        }

        let last_conn = existing.last()?;
        let last_start = usize::from(last_conn.syntax().text_range().start());
        let last_end = usize::from(last_conn.syntax().text_range().end());
        let trailing_comma_end = inst_cons
            .syntax()
            .children_with_tokens()
            .filter_map(|element| element.into_token())
            .find(|token| {
                token.kind() == SyntaxKind::COMMA
                    && usize::from(token.text_range().start()) >= last_end
                    && usize::from(token.text_range().end()) <= r_start
            })
            .map(|token| usize::from(token.text_range().end()));

        let insert_at = trailing_comma_end.unwrap_or(last_end);
        let edit_range = TextRange::empty(TextSize::from(u32::try_from(insert_at).ok()?));
        if is_multiline {
            let conn_indent = line_indent(text, last_start);
            let joined = connections.join(&format!(",\n{conn_indent}"));
            let prefix = if trailing_comma_end.is_some() {
                "\n"
            } else {
                ",\n"
            };
            return Some((edit_range, format!("{prefix}{conn_indent}{joined}")));
        }
        let prefix = if trailing_comma_end.is_some() {
            " "
        } else {
            ", "
        };
        return Some((edit_range, format!("{prefix}{}", connections.join(", "))));
    }

    // No `(...)` connection list yet: insert right after the last header child
    // (SignalWidth / ArraySize / Name), before any trailing comment, `;`, or newline.
    let anchor_end = decl_node
        .children()
        .filter(|child| {
            matches!(
                child.kind(),
                SyntaxKind::NAME | SyntaxKind::SIGNAL_WIDTH | SyntaxKind::ARRAY_SIZE
            )
        })
        .last()?
        .text_range()
        .end();
    Some((
        TextRange::empty(anchor_end),
        format!(" ({})", connections.join(", ")),
    ))
}

fn find_innermost_case(module: &ast::Module, range: TextRange) -> Option<ast::CaseStat> {
    let body = module.body()?;
    body.syntax()
        .descendants()
        .filter_map(ast::CaseStat::cast)
        .filter(|case_stat| ranges_intersect(case_stat.syntax().text_range(), range))
        .min_by_key(|case_stat| case_stat.syntax().text_range().len())
}

fn insert_case_branches_edit(
    text: &str,
    case_stat: &ast::CaseStat,
    enum_prefix: &str,
    missing_variants: &[String],
) -> Option<(TextRange, String)> {
    let (l_end, r_start) = brace_offsets(case_stat.syntax())?;
    let case_indent = line_indent(text, usize::from(case_stat.syntax().text_range().start()));
    let unit = indent_unit(text);
    let branch_indent = case_branch_indent(text, case_stat, case_indent, unit);
    let body_indent = format!("{branch_indent}{unit}");

    let mut snippet = String::new();
    for variant in missing_variants {
        snippet.push_str(&format!(
            "{branch_indent}{enum_prefix}.{variant}:\n{body_indent}// TODO\n"
        ));
    }

    // Insert before an existing `default:` branch when present.
    if let Some(default_elem) = case_stat.elements().find(|elem| elem.is_default()) {
        let default_start = usize::from(default_elem.syntax().text_range().start());
        let line_start = line_start_offset(text, default_start);
        if text
            .get(line_start..default_start)
            .is_some_and(|prefix| prefix.bytes().all(|b| matches!(b, b' ' | b'\t')))
        {
            return Some((
                TextRange::empty(TextSize::from(u32::try_from(line_start).ok()?)),
                snippet,
            ));
        }
        return Some((
            TextRange::empty(TextSize::from(u32::try_from(default_start).ok()?)),
            format!("{snippet}{branch_indent}"),
        ));
    }

    insert_before_case_close(text, case_stat, l_end, r_start, case_indent, &snippet)
}

fn insert_default_case_edit(text: &str, case_stat: &ast::CaseStat) -> Option<(TextRange, String)> {
    let (l_end, r_start) = brace_offsets(case_stat.syntax())?;
    let case_indent = line_indent(text, usize::from(case_stat.syntax().text_range().start()));
    let unit = indent_unit(text);
    let branch_indent = case_branch_indent(text, case_stat, case_indent, unit);
    let body_indent = format!("{branch_indent}{unit}");
    let snippet = format!("{branch_indent}default:\n{body_indent}// TODO\n");
    insert_before_case_close(text, case_stat, l_end, r_start, case_indent, &snippet)
}

fn insert_before_case_close(
    text: &str,
    case_stat: &ast::CaseStat,
    l_end: usize,
    r_start: usize,
    case_indent: &str,
    snippet: &str,
) -> Option<(TextRange, String)> {
    let inside = text.get(l_end..r_start)?;
    if !inside.contains('\n') && case_stat.elements().next().is_none() {
        return Some((
            TextRange::new(
                TextSize::from(u32::try_from(l_end).ok()?),
                TextSize::from(u32::try_from(r_start).ok()?),
            ),
            format!("\n{snippet}{case_indent}"),
        ));
    }

    let r_line_start = line_start_offset(text, r_start);
    if text
        .get(r_line_start..r_start)
        .is_some_and(|prefix| prefix.bytes().all(|b| matches!(b, b' ' | b'\t')))
    {
        return Some((
            TextRange::empty(TextSize::from(u32::try_from(r_line_start).ok()?)),
            snippet.to_owned(),
        ));
    }

    Some((
        TextRange::empty(TextSize::from(u32::try_from(r_start).ok()?)),
        format!("\n{snippet}{case_indent}"),
    ))
}

fn case_branch_indent(
    text: &str,
    case_stat: &ast::CaseStat,
    case_indent: &str,
    unit: &str,
) -> String {
    if let Some(first) = case_stat.elements().next() {
        let start = usize::from(first.syntax().text_range().start());
        let line_start = line_start_offset(text, start);
        if text
            .get(line_start..start)
            .is_some_and(|prefix| prefix.bytes().all(|b| matches!(b, b' ' | b'\t')))
        {
            return text[line_start..start].to_owned();
        }
    }
    format!("{case_indent}{unit}")
}

fn collect_drive_signal_actions(
    file: FileId,
    text: &str,
    module: &ast::Module,
    range: TextRange,
    signal_widths: &HashMap<String, Width>,
    diagnostics: &[Diagnostic],
    actions: &mut Vec<WorkspaceCodeAction>,
) {
    let module_range = module.syntax().text_range();
    for diag in diagnostics {
        if !ranges_intersect(module_range, diag.range) {
            continue;
        }
        let target_and_always: Option<(String, Option<ast::AlwaysBlock>)> = match diag.code {
            codes::OUTPUT_NEVER_DRIVEN | codes::INOUT_NEVER_DRIVEN => {
                let port = find_port_for_diag(module, diag.range);
                let match_range = port
                    .as_ref()
                    .map(|port| port.syntax().text_range())
                    .unwrap_or(diag.range);
                if !ranges_intersect(match_range, range) && !ranges_intersect(diag.range, range) {
                    continue;
                }
                port.and_then(|port| port.name())
                    .map(|name| name.text())
                    .or_else(|| extract_single_quoted(&diag.message))
                    .map(|name| (name, None))
            }
            codes::SIGNAL_NO_DRIVER => {
                let sig = find_sig_for_diag(module, diag.range);
                let match_range = sig
                    .as_ref()
                    .map(|sig| sig.syntax().text_range())
                    .unwrap_or(diag.range);
                if !ranges_intersect(match_range, range) && !ranges_intersect(diag.range, range) {
                    continue;
                }
                sig.and_then(|sig| sig.name())
                    .map(|name| name.text())
                    .or_else(|| extract_single_quoted(&diag.message))
                    .map(|name| (name, None))
            }
            codes::DFF_D_NEVER_DRIVEN => {
                let dff = find_dff_for_diag(module, diag.range);
                let match_range = dff
                    .as_ref()
                    .map(|dff| dff.syntax().text_range())
                    .unwrap_or(diag.range);
                if !ranges_intersect(match_range, range) && !ranges_intersect(diag.range, range) {
                    continue;
                }
                dff.and_then(|dff| dff.name())
                    .map(|name| format!("{}.d", name.text()))
                    .or_else(|| extract_single_quoted(&diag.message))
                    .map(|name| (name, None))
            }
            codes::LATCH_IN_ALWAYS | codes::PARTIAL_DRIVER => {
                if !ranges_intersect(diag.range, range) {
                    continue;
                }
                extract_single_quoted(&diag.message)
                    .map(|name| (name, find_enclosing_always(module, diag.range)))
            }
            _ => None,
        };

        let Some((target, specific_always)) = target_and_always else {
            continue;
        };

        let default_expr = signal_widths
            .get(&target)
            .map(default_value_for_width)
            .unwrap_or_else(|| "0".to_owned());

        let Some((edit_range, replacement)) =
            insert_default_assignment_edit(text, module, specific_always, &target, &default_expr)
        else {
            continue;
        };

        let title = if default_expr == "0" {
            format!("Assign default value (0) to '{target}'")
        } else {
            format!("Assign default value ({default_expr}) to '{target}'")
        };
        actions.push(WorkspaceCodeAction {
            title,
            kind: CodeActionKind::QuickFix,
            edits: vec![(file, edit_range, replacement)],
            is_preferred: true,
            diagnostic_code: Some(diag.code.to_owned()),
        });
    }
}

fn insert_default_assignment_edit(
    text: &str,
    module: &ast::Module,
    specific_always: Option<ast::AlwaysBlock>,
    target: &str,
    default_expr: &str,
) -> Option<(TextRange, String)> {
    let unit = indent_unit(text);
    let always = specific_always.or_else(|| find_first_braced_always(module));

    if let Some(always) = always
        && let Some(block) = always.block()
        && let Some((l_end, r_start)) = brace_offsets(block.syntax())
    {
        let always_indent = line_indent(text, usize::from(always.syntax().text_range().start()));
        let inside = text.get(l_end..r_start)?;
        let is_multiline = inside.contains('\n');
        let stmt = format!("{target} = {default_expr}");

        if !is_multiline {
            if block.statements().next().is_none() {
                let body_indent = format!("{always_indent}{unit}");
                return Some((
                    TextRange::new(
                        TextSize::from(u32::try_from(l_end).ok()?),
                        TextSize::from(u32::try_from(r_start).ok()?),
                    ),
                    format!("\n{body_indent}{stmt}\n{always_indent}"),
                ));
            }
            // A semicolon is strictly required when another statement follows on the same line.
            return Some((
                TextRange::empty(TextSize::from(u32::try_from(l_end).ok()?)),
                format!(" {stmt};"),
            ));
        }

        let body_indent = block
            .statements()
            .next()
            .and_then(|first| {
                let start = usize::from(first.syntax().text_range().start());
                let line_start = line_start_offset(text, start);
                text.get(line_start..start)
                    .filter(|prefix| prefix.bytes().all(|b| matches!(b, b' ' | b'\t')))
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| format!("{always_indent}{unit}"));

        let first_line_end = inside.find('\n').unwrap_or(inside.len());
        let first_line_rest = inside[..first_line_end].trim();
        let trailing = if !first_line_rest.is_empty() && !first_line_rest.starts_with("//") {
            format!("\n{body_indent}")
        } else {
            String::new()
        };

        return Some((
            TextRange::empty(TextSize::from(u32::try_from(l_end).ok()?)),
            format!("\n{body_indent}{stmt}{trailing}"),
        ));
    }

    // No braced always block exists in the module: append a new `always` block before module's `}`.
    let body = module.body()?;
    let (_, r_start) = brace_offsets(body.syntax())?;
    let mod_indent = line_indent(text, usize::from(module.syntax().text_range().start()));
    let member_indent = format!("{mod_indent}{unit}");
    let body_indent = format!("{member_indent}{unit}");
    let block_text = format!(
        "{member_indent}always {{\n{body_indent}{target} = {default_expr}\n{member_indent}}}\n"
    );

    let r_line_start = line_start_offset(text, r_start);
    if text
        .get(r_line_start..r_start)
        .is_some_and(|prefix| prefix.bytes().all(|b| matches!(b, b' ' | b'\t')))
    {
        return Some((
            TextRange::empty(TextSize::from(u32::try_from(r_line_start).ok()?)),
            block_text,
        ));
    }

    Some((
        TextRange::empty(TextSize::from(u32::try_from(r_start).ok()?)),
        format!("\n{block_text}{mod_indent}"),
    ))
}

fn collect_removal_actions(
    file: FileId,
    text: &str,
    module: &ast::Module,
    range: TextRange,
    diagnostics: &[Diagnostic],
    actions: &mut Vec<WorkspaceCodeAction>,
) {
    let module_range = module.syntax().text_range();
    let mut unread_sigs = HashSet::new();

    for diag in diagnostics {
        if !ranges_intersect(module_range, diag.range) {
            continue;
        }
        match diag.code {
            codes::SIGNAL_NEVER_READ => {
                let Some(sig) = find_sig_for_diag(module, diag.range) else {
                    continue;
                };
                let Some(sig_name) = sig.name().map(|name| name.text()) else {
                    continue;
                };
                unread_sigs.insert(sig_name.clone());
                let sig_range = sig.syntax().text_range();
                if !ranges_intersect(sig_range, range) && !ranges_intersect(diag.range, range) {
                    continue;
                }
                let mut edits = vec![(file, removal_range(text, sig_range), String::new())];
                // Also remove dead assignments to this unread signal so removal never introduces
                // an `UNKNOWN_SIGNAL` error.
                if let Some(body) = module.body() {
                    for assign in body
                        .syntax()
                        .descendants()
                        .filter_map(ast::AssignStat::cast)
                    {
                        if assign_target_base(&assign).as_deref() == Some(sig_name.as_str()) {
                            edits.push((
                                file,
                                removal_range(text, assign.syntax().text_range()),
                                String::new(),
                            ));
                        }
                    }
                }
                edits = merge_non_overlapping_removals(edits);
                actions.push(WorkspaceCodeAction {
                    title: format!("Remove unused signal '{sig_name}'"),
                    kind: CodeActionKind::QuickFix,
                    edits,
                    is_preferred: true,
                    diagnostic_code: Some(codes::SIGNAL_NEVER_READ.to_owned()),
                });
            }
            codes::DFF_Q_NEVER_READ => {
                let Some(dff) = find_dff_for_diag(module, diag.range) else {
                    continue;
                };
                let Some(dff_name) = dff.name().map(|name| name.text()) else {
                    continue;
                };
                let dff_range = dff.syntax().text_range();
                if !ranges_intersect(dff_range, range) && !ranges_intersect(diag.range, range) {
                    continue;
                }
                let mut edits = vec![(file, removal_range(text, dff_range), String::new())];
                if let Some(body) = module.body() {
                    for assign in body
                        .syntax()
                        .descendants()
                        .filter_map(ast::AssignStat::cast)
                    {
                        if assign_target_base(&assign).as_deref() == Some(dff_name.as_str()) {
                            edits.push((
                                file,
                                removal_range(text, assign.syntax().text_range()),
                                String::new(),
                            ));
                        }
                    }
                }
                edits = merge_non_overlapping_removals(edits);
                actions.push(WorkspaceCodeAction {
                    title: format!("Remove unused DFF '{dff_name}'"),
                    kind: CodeActionKind::QuickFix,
                    edits,
                    is_preferred: true,
                    diagnostic_code: Some(codes::DFF_Q_NEVER_READ.to_owned()),
                });
            }
            codes::CONST_NEVER_USED => {
                let Some(constant) = find_const_for_diag(module, diag.range) else {
                    continue;
                };
                let Some(const_name) = constant.name().map(|name| name.text()) else {
                    continue;
                };
                let const_range = constant.syntax().text_range();
                if !ranges_intersect(const_range, range) && !ranges_intersect(diag.range, range) {
                    continue;
                }
                actions.push(WorkspaceCodeAction {
                    title: format!("Remove unused constant '{const_name}'"),
                    kind: CodeActionKind::QuickFix,
                    edits: vec![(file, removal_range(text, const_range), String::new())],
                    is_preferred: true,
                    diagnostic_code: Some(codes::CONST_NEVER_USED.to_owned()),
                });
            }
            codes::MULTIPLE_DRIVERS => {
                if !ranges_intersect(diag.range, range) {
                    continue;
                }
                let Some(assign) = find_assign_for_diag(module, diag.range) else {
                    continue;
                };
                let name = assign_target_display(&assign)
                    .or_else(|| extract_single_quoted(&diag.message))
                    .unwrap_or_else(|| "signal".to_owned());
                actions.push(WorkspaceCodeAction {
                    title: format!("Remove duplicate assignment to '{name}'"),
                    kind: CodeActionKind::QuickFix,
                    edits: vec![(
                        file,
                        removal_range(text, assign.syntax().text_range()),
                        String::new(),
                    )],
                    is_preferred: false,
                    diagnostic_code: Some(codes::MULTIPLE_DRIVERS.to_owned()),
                });
            }
            _ => {}
        }
    }

    // If the cursor is on an assignment to an unread signal, offer to remove the unnecessary assignment.
    if !unread_sigs.is_empty()
        && let Some(body) = module.body()
    {
        for assign in body
            .syntax()
            .descendants()
            .filter_map(ast::AssignStat::cast)
        {
            if !ranges_intersect(assign.syntax().text_range(), range) {
                continue;
            }
            if let Some(base) = assign_target_base(&assign)
                && unread_sigs.contains(&base)
            {
                actions.push(WorkspaceCodeAction {
                    title: format!("Remove unnecessary assignment to '{base}'"),
                    kind: CodeActionKind::QuickFix,
                    edits: vec![(
                        file,
                        removal_range(text, assign.syntax().text_range()),
                        String::new(),
                    )],
                    is_preferred: false,
                    diagnostic_code: Some(codes::SIGNAL_NEVER_READ.to_owned()),
                });
            }
        }
    }
}

fn find_port_for_diag(module: &ast::Module, diag_range: TextRange) -> Option<ast::PortDec> {
    module.port_list()?.ports().find(|port| {
        port.name()
            .is_some_and(|name| ranges_intersect(name.syntax().text_range(), diag_range))
            || ranges_intersect(port.syntax().text_range(), diag_range)
    })
}

fn find_sig_for_diag(module: &ast::Module, diag_range: TextRange) -> Option<ast::SigDec> {
    module
        .body()?
        .syntax()
        .descendants()
        .filter_map(ast::SigDec::cast)
        .find(|sig| {
            sig.name()
                .is_some_and(|name| ranges_intersect(name.syntax().text_range(), diag_range))
        })
}

fn find_const_for_diag(module: &ast::Module, diag_range: TextRange) -> Option<ast::ConstDec> {
    module
        .body()?
        .syntax()
        .descendants()
        .filter_map(ast::ConstDec::cast)
        .find(|constant| {
            constant
                .name()
                .is_some_and(|name| ranges_intersect(name.syntax().text_range(), diag_range))
        })
}

fn find_dff_for_diag(module: &ast::Module, diag_range: TextRange) -> Option<ast::DffDec> {
    module
        .body()?
        .syntax()
        .descendants()
        .filter_map(ast::DffDec::cast)
        .find(|dff| {
            dff.name()
                .is_some_and(|name| ranges_intersect(name.syntax().text_range(), diag_range))
        })
}

fn find_assign_for_diag(module: &ast::Module, diag_range: TextRange) -> Option<ast::AssignStat> {
    module
        .body()?
        .syntax()
        .descendants()
        .filter_map(ast::AssignStat::cast)
        .find(|assign| {
            assign
                .target()
                .is_some_and(|target| ranges_intersect(target.syntax().text_range(), diag_range))
        })
}

fn find_enclosing_always(module: &ast::Module, diag_range: TextRange) -> Option<ast::AlwaysBlock> {
    module.body()?.stats().find_map(|stat| match stat {
        ast::Stat::Always(always) if ranges_intersect(always.syntax().text_range(), diag_range) => {
            Some(always)
        }
        _ => None,
    })
}

fn find_first_braced_always(module: &ast::Module) -> Option<ast::AlwaysBlock> {
    module.body()?.stats().find_map(|stat| match stat {
        ast::Stat::Always(always)
            if always
                .block()
                .and_then(|block| brace_offsets(block.syntax()))
                .is_some() =>
        {
            Some(always)
        }
        _ => None,
    })
}

fn assign_target_base(assign: &ast::AssignStat) -> Option<String> {
    assign.target()?.name().map(|name| name.text())
}

fn assign_target_display(assign: &ast::AssignStat) -> Option<String> {
    let names: Vec<String> = assign.target()?.names().map(|name| name.text()).collect();
    (!names.is_empty()).then(|| names.join("."))
}

pub(crate) fn extract_single_quoted(message: &str) -> Option<String> {
    let start = message.find('\'')? + 1;
    let end = message[start..].find('\'')? + start;
    Some(message[start..end].to_owned())
}

fn brace_offsets(node: &SyntaxNode) -> Option<(usize, usize)> {
    let mut l_end = None;
    let mut r_start = None;
    for element in node.children_with_tokens() {
        if let Some(token) = element.into_token() {
            match token.kind() {
                SyntaxKind::L_BRACE if l_end.is_none() => {
                    l_end = Some(usize::from(token.text_range().end()));
                }
                SyntaxKind::R_BRACE => {
                    r_start = Some(usize::from(token.text_range().start()));
                }
                _ => {}
            }
        }
    }
    Some((l_end?, r_start?))
}

pub(crate) fn removal_range(text: &str, node_range: TextRange) -> TextRange {
    let bytes = text.as_bytes();
    let mut start = usize::from(node_range.start()).min(bytes.len());
    let mut end = usize::from(node_range.end()).min(bytes.len());
    let node_ends_with_newline = end > start && bytes[end - 1] == b'\n';

    let line_start = line_start_offset(text, start);
    let only_ws_before = bytes[line_start..start]
        .iter()
        .all(|b| matches!(b, b' ' | b'\t'));

    if node_ends_with_newline {
        if only_ws_before {
            start = line_start;
        } else {
            // Leave the newline intact if another statement precedes on the same line.
            end = end.saturating_sub(1);
            if end > start && bytes[end - 1] == b'\r' {
                end -= 1;
            }
        }
        return TextRange::new(TextSize::from(start as u32), TextSize::from(end as u32));
    }

    // Statement ended with `;` or right before `}` without swallowing `\n`.
    let mut after = end;
    while after < bytes.len() && matches!(bytes[after], b' ' | b'\t') {
        after += 1;
    }
    if only_ws_before && after < bytes.len() && bytes[after] == b'\r' {
        after += 1;
    }
    if only_ws_before && after < bytes.len() && bytes[after] == b'\n' {
        start = line_start;
        end = after + 1;
    } else if only_ws_before && after == bytes.len() {
        start = line_start;
        end = after;
    } else {
        // Inline removal (e.g., `always { a = 0; b = 1 }`): also eat one trailing space if present.
        if end < bytes.len() && bytes[end] == b' ' {
            end += 1;
        }
    }
    TextRange::new(TextSize::from(start as u32), TextSize::from(end as u32))
}

fn merge_non_overlapping_removals(
    mut edits: Vec<(FileId, TextRange, String)>,
) -> Vec<(FileId, TextRange, String)> {
    edits.sort_by_key(|(file, range, _)| (file.0, range.start(), range.end()));
    let mut merged: Vec<(FileId, TextRange, String)> = Vec::with_capacity(edits.len());
    for edit in edits {
        if let Some(last) = merged.last_mut()
            && last.0 == edit.0
            && edit.1.start() <= last.1.end()
        {
            last.1 = TextRange::new(last.1.start(), last.1.end().max(edit.1.end()));
        } else {
            merged.push(edit);
        }
    }
    merged
}

fn normalize_query_range(text: &str, range: TextRange) -> TextRange {
    if !range.is_empty() {
        return range;
    }
    let offset = usize::from(range.start()).min(text.len());
    let line_start = line_start_offset(text, offset);
    if text[line_start..offset]
        .bytes()
        .all(|b| matches!(b, b' ' | b'\t'))
    {
        let extra = text[offset..]
            .bytes()
            .take_while(|b| matches!(b, b' ' | b'\t'))
            .count();
        let snapped = (offset + extra).min(text.len());
        if snapped < text.len() && !matches!(text.as_bytes()[snapped], b'\n' | b'\r') {
            return TextRange::empty(TextSize::from(snapped as u32));
        }
    }
    range
}

pub(crate) fn ranges_intersect(a: TextRange, b: TextRange) -> bool {
    if b.is_empty() {
        a.contains_inclusive(b.start())
    } else if a.is_empty() {
        b.contains_inclusive(a.start())
    } else {
        a.start() <= b.end() && b.start() <= a.end()
    }
}

pub(crate) fn line_start_offset(text: &str, offset: usize) -> usize {
    let clamped = offset.min(text.len());
    text[..clamped].rfind('\n').map_or(0, |newline| newline + 1)
}

pub(crate) fn line_indent(text: &str, offset: usize) -> &str {
    let start = line_start_offset(text, offset);
    let end = text[start..]
        .bytes()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .count()
        + start;
    &text[start..end]
}

pub(crate) fn best_name_suggestions(
    needle: &str,
    candidates: &[String],
    max_results: usize,
) -> Vec<String> {
    if needle.is_empty() || candidates.is_empty() || max_results == 0 {
        return Vec::new();
    }
    let needle_lower = needle.to_ascii_lowercase();
    let max_dist = match needle.len() {
        0..=2 => 1,
        3..=5 => 2,
        _ => 3,
    };
    let mut scored: Vec<(usize, String)> = Vec::new();
    let mut seen = HashSet::new();
    for candidate in candidates {
        if candidate == needle || !seen.insert(candidate.as_str()) {
            continue;
        }
        let cand_lower = candidate.to_ascii_lowercase();
        if cand_lower == needle_lower {
            scored.push((0, candidate.clone()));
            continue;
        }
        let dist = levenshtein(&needle_lower, &cand_lower);
        if dist <= max_dist {
            scored.push((dist, candidate.clone()));
        }
    }
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(max_results)
        .map(|(_, name)| name)
        .collect()
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

fn indent_unit(text: &str) -> &'static str {
    for line in text.lines() {
        if line.starts_with('\t') {
            return "\t";
        }
        if line.starts_with("    ") {
            return "    ";
        }
        if line.starts_with("  ") {
            return "  ";
        }
    }
    "    "
}

#[cfg(test)]
mod tests {
    use alchitry_diagnostics::FileId;
    use text_size::{TextRange, TextSize};

    use crate::{CodeActionKind, FileRole, Workspace, WorkspaceCodeAction};

    fn apply_edits(source: &str, file: FileId, action: &WorkspaceCodeAction) -> String {
        let mut edits: Vec<_> = action
            .edits
            .iter()
            .filter(|(edit_file, _, _)| *edit_file == file)
            .cloned()
            .collect();
        edits.sort_by(|a, b| {
            b.1.start()
                .cmp(&a.1.start())
                .then(b.1.end().cmp(&a.1.end()))
        });
        let mut out = source.to_owned();
        for (_, range, replacement) in edits {
            let start = usize::from(range.start());
            let end = usize::from(range.end());
            out.replace_range(start..end, &replacement);
        }
        out
    }

    fn offset_of(source: &str, needle: &str) -> TextRange {
        let pos = source
            .find(needle)
            .unwrap_or_else(|| panic!("missing needle {needle:?} in:\n{source}"));
        TextRange::empty(TextSize::from(pos as u32))
    }

    #[test]
    fn quick_fix_connects_missing_clk_on_dff_and_resolves_diagnostic() {
        let source = "module top (input clk, output out) {\n    dff counter\n    always {\n        counter.d = !counter.q\n        out = counter.q\n    }\n}\n";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .any(|d| d.file == file && d.code == "L0411")
        );

        let actions = workspace.code_actions(file, offset_of(source, "counter"));
        let fix = actions
            .iter()
            .find(|a| a.title == "Connect missing .clk(clk)")
            .expect("expected missing .clk quick fix");
        assert_eq!(fix.kind, CodeActionKind::QuickFix);
        assert!(fix.is_preferred);
        assert_eq!(fix.diagnostic_code.as_deref(), Some("L0411"));

        let updated = apply_edits(source, file, fix);
        assert!(updated.contains("dff counter (.clk(clk))"), "{updated}");
        assert!(
            lucid_syntax::parse(&updated).errors().is_empty(),
            "{updated}"
        );

        workspace
            .upsert_file("top.luc", &updated, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .all(|d| !(d.file == file && d.code == "L0411")),
            "expected L0411 resolved, diagnostics: {:?}",
            workspace.diagnostics()
        );
    }

    #[test]
    fn quick_fix_connects_missing_clk_into_existing_dff_connections() {
        let source = "module top (input clk, input rst, output out[8]) {\n    dff counter[8] (#INIT(8d0))\n    always {\n        counter.d = counter.q + 1\n        out = counter.q\n    }\n}\n";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();

        let actions = workspace.code_actions(file, offset_of(source, "counter[8]"));
        let both = actions
            .iter()
            .find(|a| a.title == "Connect .clk(clk) and .rst(rst)")
            .expect("expected combined .clk and .rst fix");

        let updated = apply_edits(source, file, both);
        assert!(
            updated.contains("dff counter[8] (#INIT(8d0), .clk(clk), .rst(rst))"),
            "{updated}"
        );
        assert!(
            lucid_syntax::parse(&updated).errors().is_empty(),
            "{updated}"
        );

        workspace
            .upsert_file("top.luc", &updated, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .filter(|d| d.file == file)
                .count()
                == 0,
            "expected zero diagnostics, got: {:?}",
            workspace.diagnostics()
        );
    }

    #[test]
    fn quick_fix_connects_all_missing_module_instance_input_ports() {
        let source = "\
module child (input clk, input rst, input data[8], output q[8]) {
    always {
        q = rst ? 0 : (clk ? data : 0)
    }
}
module top (input clk, input rst, output led[8]) {
    child u_child ()
    always {
        led = u_child.q
    }
}
";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .any(|d| d.file == file && d.code == "L0406")
        );

        let actions = workspace.code_actions(file, offset_of(source, "u_child"));
        let fix_all = actions
            .iter()
            .find(|a| a.title == "Connect all missing input ports")
            .expect("expected connect all missing input ports fix");
        assert_eq!(fix_all.kind, CodeActionKind::QuickFix);
        assert!(fix_all.is_preferred);
        assert_eq!(fix_all.diagnostic_code.as_deref(), Some("L0406"));

        // Individual port actions should also be offered.
        assert!(
            actions
                .iter()
                .any(|a| a.title == "Connect missing .clk(clk)")
        );
        assert!(
            actions
                .iter()
                .any(|a| a.title == "Connect missing .rst(rst)")
        );
        assert!(
            actions
                .iter()
                .any(|a| a.title == "Connect missing .data(0)")
        );

        let updated = apply_edits(source, file, fix_all);
        assert!(
            updated.contains("child u_child (.clk(clk), .rst(rst), .data(0))"),
            "{updated}"
        );
        assert!(
            lucid_syntax::parse(&updated).errors().is_empty(),
            "{updated}"
        );

        workspace
            .upsert_file("top.luc", &updated, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .all(|d| !(d.file == file && d.code == "L0406")),
            "expected L0406 resolved, got: {:?}",
            workspace.diagnostics()
        );
    }

    #[test]
    fn code_action_generates_missing_fsm_enum_case_branches_and_default() {
        let source = "\
module top (input clk, output out[2]) {
    enum State { IDLE, RUN, DONE }
    dff state[$width(State)] (.clk(clk), #INIT(State.IDLE))
    always {
        case (state.q) {
            State.IDLE:
                state.d = State.RUN
        }
        out = state.q
    }
}
";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();

        let actions = workspace.code_actions(file, offset_of(source, "case (state.q)"));
        let add_branches = actions
            .iter()
            .find(|a| a.title == "Add missing FSM/enum case branches")
            .expect("expected missing FSM/enum case branches action");
        let add_default = actions
            .iter()
            .find(|a| a.title == "Add default branch")
            .expect("expected add default branch action");

        let with_branches = apply_edits(source, file, add_branches);
        assert!(
            with_branches.contains("            State.RUN:\n                // TODO\n"),
            "{with_branches}"
        );
        assert!(
            with_branches.contains("            State.DONE:\n                // TODO\n"),
            "{with_branches}"
        );
        assert!(
            !with_branches.contains("State.IDLE:\n                // TODO"),
            "{with_branches}"
        );
        assert!(
            lucid_syntax::parse(&with_branches).errors().is_empty(),
            "{with_branches}"
        );

        let with_default = apply_edits(source, file, add_default);
        assert!(
            with_default.contains("            default:\n                // TODO\n"),
            "{with_default}"
        );
        assert!(
            lucid_syntax::parse(&with_default).errors().is_empty(),
            "{with_default}"
        );

        // Applying branches before an existing default should place them above default:.
        workspace
            .upsert_file("top.luc", &with_default, FileRole::Source)
            .unwrap();
        let actions_with_default =
            workspace.code_actions(file, offset_of(&with_default, "case (state.q)"));
        assert!(
            actions_with_default
                .iter()
                .all(|a| a.title != "Add default branch")
        );
        let add_branches_before_default = actions_with_default
            .iter()
            .find(|a| a.title == "Add missing FSM/enum case branches")
            .expect("expected missing branches even when default exists");
        let combined = apply_edits(&with_default, file, add_branches_before_default);
        let run_pos = combined.find("State.RUN:").unwrap();
        let done_pos = combined.find("State.DONE:").unwrap();
        let default_pos = combined.find("default:").unwrap();
        assert!(run_pos < done_pos && done_pos < default_pos, "{combined}");
        assert!(
            lucid_syntax::parse(&combined).errors().is_empty(),
            "{combined}"
        );
    }

    #[test]
    fn quick_fix_drives_undriven_output_and_signal_and_dff_d() {
        let source = "\
module top (input clk, output led[8]) {
    sig temp[4]
    dff count[8] (.clk(clk))
    always {
        if (temp[0]) {
            count.d = count.q + 1
        }
    }
}
";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();

        // Undriven output `led` -> inserts `led = 0` into `always` without an optional semicolon.
        let led_actions = workspace.code_actions(file, offset_of(source, "led[8]"));
        let led_fix = led_actions
            .iter()
            .find(|a| a.title == "Assign default value (0) to 'led'")
            .expect("expected undriven output quick fix");
        assert_eq!(led_fix.diagnostic_code.as_deref(), Some("L0502"));
        let updated = apply_edits(source, file, led_fix);
        assert!(
            updated.contains("    always {\n        led = 0\n"),
            "{updated}"
        );
        assert!(!updated.contains("led = 0;"), "{updated}");
        assert!(
            lucid_syntax::parse(&updated).errors().is_empty(),
            "{updated}"
        );
        workspace
            .upsert_file("top.luc", &updated, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .all(|d| !(d.file == file && d.code == "L0502")),
            "expected L0502 resolved: {:?}",
            workspace.diagnostics()
        );

        // Undriven signal `temp` -> inserts `temp = 0;` at top of `always`.
        let temp_actions = workspace.code_actions(file, offset_of(&updated, "temp[4]"));
        let temp_fix = temp_actions
            .iter()
            .find(|a| a.title == "Assign default value (0) to 'temp'")
            .expect("expected undriven signal quick fix");
        assert_eq!(temp_fix.diagnostic_code.as_deref(), Some("L0506"));
        let updated2 = apply_edits(&updated, file, temp_fix);
        assert!(
            lucid_syntax::parse(&updated2).errors().is_empty(),
            "{updated2}"
        );
        workspace
            .upsert_file("top.luc", &updated2, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .all(|d| !(d.file == file && d.code == "L0506")),
            "expected L0506 resolved: {:?}",
            workspace.diagnostics()
        );
    }

    #[test]
    fn quick_fix_drives_undriven_dff_d_when_no_always_block_exists() {
        let source = "module top (input clk, output out[8]) {\n    dff count[8] (.clk(clk))\n}\n";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();

        let actions = workspace.code_actions(file, offset_of(source, "count[8]"));
        let fix = actions
            .iter()
            .find(|a| a.title == "Assign default value (0) to 'count.d'")
            .expect("expected dff.d quick fix");
        assert_eq!(fix.diagnostic_code.as_deref(), Some("L0509"));

        let updated = apply_edits(source, file, fix);
        assert!(
            updated.contains("    always {\n        count.d = 0\n    }\n"),
            "{updated}"
        );
        assert!(!updated.contains("count.d = 0;"), "{updated}");
        assert!(
            lucid_syntax::parse(&updated).errors().is_empty(),
            "{updated}"
        );
        workspace
            .upsert_file("top.luc", &updated, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .all(|d| !(d.file == file && d.code == "L0509")),
            "expected L0509 resolved: {:?}",
            workspace.diagnostics()
        );
    }

    #[test]
    fn quick_fix_removes_unused_signal_and_const_cleanly() {
        let source = "\
module top (output out) {
    const UNUSED_C = 42
    sig dead_sig[4]
    always {
        dead_sig = 4b0
        out = 0
    }
}
";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();

        let sig_actions = workspace.code_actions(file, offset_of(source, "dead_sig[4]"));
        let remove_sig = sig_actions
            .iter()
            .find(|a| a.title == "Remove unused signal 'dead_sig'")
            .expect("expected remove unused signal fix");
        assert_eq!(remove_sig.diagnostic_code.as_deref(), Some("L0507"));

        let without_sig = apply_edits(source, file, remove_sig);
        assert!(!without_sig.contains("dead_sig"), "{without_sig}");
        assert!(
            lucid_syntax::parse(&without_sig).errors().is_empty(),
            "{without_sig}"
        );
        workspace
            .upsert_file("top.luc", &without_sig, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .all(|d| !(d.file == file && d.code == "L0507")),
            "expected L0507 resolved: {:?}",
            workspace.diagnostics()
        );

        let const_actions = workspace.code_actions(file, offset_of(&without_sig, "UNUSED_C"));
        let remove_const = const_actions
            .iter()
            .find(|a| a.title == "Remove unused constant 'UNUSED_C'")
            .expect("expected remove unused constant fix");
        assert_eq!(remove_const.diagnostic_code.as_deref(), Some("L0508"));

        let clean = apply_edits(&without_sig, file, remove_const);
        assert!(!clean.contains("UNUSED_C"), "{clean}");
        assert!(lucid_syntax::parse(&clean).errors().is_empty(), "{clean}");
        workspace
            .upsert_file("top.luc", &clean, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .filter(|d| d.file == file)
                .count()
                == 0,
            "expected zero diagnostics after both fixes, got: {:?}",
            workspace.diagnostics()
        );
    }

    #[test]
    fn code_action_handles_global_enum_fsm_branches() {
        let globals = "global Types {\n    enum Mode { IDLE, ACTIVE, ERROR }\n}\n";
        let top = "\
module top (input clk, output led[2]) {
    dff mode[$width(Types.Mode)] (.clk(clk), #INIT(Types.Mode.IDLE))
    always {
        case (mode.q) {
            Types.Mode.IDLE:
                mode.d = Types.Mode.ACTIVE
        }
        led = mode.q
    }
}
";
        let mut workspace = Workspace::new();
        workspace
            .upsert_file("globals.luc", globals, FileRole::Source)
            .unwrap();
        let file = workspace
            .upsert_file("top.luc", top, FileRole::Source)
            .unwrap();

        let actions = workspace.code_actions(file, offset_of(top, "case (mode.q)"));
        let fix = actions
            .iter()
            .find(|a| a.title == "Add missing FSM/enum case branches")
            .expect("expected global enum case branches action");
        let updated = apply_edits(top, file, fix);
        assert!(updated.contains("Types.Mode.ACTIVE:"), "{updated}");
        assert!(updated.contains("Types.Mode.ERROR:"), "{updated}");
        assert!(
            lucid_syntax::parse(&updated).errors().is_empty(),
            "{updated}"
        );
    }

    #[test]
    fn inherited_clk_in_assign_block_does_not_trigger_missing_clk_fix() {
        let source = "\
module top (input clk, output out) {
    .clk(clk) {
        dff reg_a
    }
    always {
        reg_a.d = !reg_a.q
        out = reg_a.q
    }
}
";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();
        let actions = workspace.code_actions(file, offset_of(source, "reg_a"));
        assert!(
            actions.iter().all(|a| !a.title.contains(".clk")),
            "should not suggest .clk when inherited from assign block: {actions:?}"
        );
    }

    #[test]
    fn quick_fix_preserves_multiline_port_connection_indentation() {
        let source = "\
module child (input clk, input rst, input a, output y) {
    always {
        y = clk & rst & a
    }
}
module top (input clk, input rst, output led) {
    child u_child (
        .clk(clk)
    )
    always {
        led = u_child.y
    }
}
";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();
        let actions = workspace.code_actions(file, offset_of(source, "u_child"));
        let fix_all = actions
            .iter()
            .find(|a| a.title == "Connect all missing input ports")
            .expect("expected connect all missing input ports fix");
        let updated = apply_edits(source, file, fix_all);
        assert!(
            updated.contains("        .clk(clk),\n        .rst(rst),\n        .a(0)\n    )"),
            "{updated}"
        );
        assert!(
            lucid_syntax::parse(&updated).errors().is_empty(),
            "{updated}"
        );
    }

    #[test]
    fn quick_fix_resolves_latch_in_always_and_duplicate_driver() {
        let latch_src = "\
module top (input en, output out) {
    always {
        if (en) {
            out = 1
        }
    }
}
";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", latch_src, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .any(|d| d.file == file && d.code == "L0513")
        );
        let actions = workspace.code_actions(file, offset_of(latch_src, "out = 1"));
        let fix = actions
            .iter()
            .find(|a| a.title == "Assign default value (0) to 'out'")
            .expect("expected latch default assignment quick fix");
        assert_eq!(fix.diagnostic_code.as_deref(), Some("L0513"));
        let updated = apply_edits(latch_src, file, fix);
        assert!(
            lucid_syntax::parse(&updated).errors().is_empty(),
            "{updated}"
        );
        workspace
            .upsert_file("top.luc", &updated, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .all(|d| !(d.file == file && d.code == "L0513")),
            "expected latch error resolved: {:?}",
            workspace.diagnostics()
        );

        let dup_src = "\
module top (output out) {
    always {
        out = 0
    }
    always {
        out = 1
    }
}
";
        workspace
            .upsert_file("top.luc", dup_src, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .any(|d| d.file == file && d.code == "L0512")
        );
        let dup_actions = workspace.code_actions(file, offset_of(dup_src, "out = 1"));
        let dup_fix = dup_actions
            .iter()
            .find(|a| a.title == "Remove duplicate assignment to 'out'")
            .expect("expected duplicate assignment quick fix");
        let fixed_dup = apply_edits(dup_src, file, dup_fix);
        assert!(
            lucid_syntax::parse(&fixed_dup).errors().is_empty(),
            "{fixed_dup}"
        );
        workspace
            .upsert_file("top.luc", &fixed_dup, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .all(|d| !(d.file == file && d.code == "L0512")),
            "expected multiple drivers resolved: {:?}",
            workspace.diagnostics()
        );
    }

    #[test]
    fn quick_fix_only_inserts_semicolon_for_inline_single_line_always_block() {
        let source = "module top (output a, output b) {\n    always { a = 1 }\n}\n";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();
        let actions = workspace.code_actions(file, offset_of(source, "output b"));
        let fix = actions
            .iter()
            .find(|a| a.title == "Assign default value (0) to 'b'")
            .expect("expected undriven output quick fix");
        let updated = apply_edits(source, file, fix);
        assert!(updated.contains("always { b = 0; a = 1 }"), "{updated}");
        assert!(
            lucid_syntax::parse(&updated).errors().is_empty(),
            "{updated}"
        );
    }

    #[test]
    fn quick_fix_adds_and_updates_allow_unconnected_annotation_for_unused_outputs() {
        let source = "\
module child (input clk, output used_out, output unused_a, output unused_b) {
    always {
        used_out = clk
        unused_a = 0
        unused_b = 1
    }
}
module top (input clk, output led) {
    child u_child (.clk(clk))
    always {
        led = u_child.used_out
    }
}
";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();
        let diags = workspace.diagnostics();
        let l0511: Vec<_> = diags
            .iter()
            .filter(|d| d.file == file && d.code == "L0511")
            .collect();
        assert_eq!(l0511.len(), 2, "{diags:#?}");
        assert!(
            l0511[0].message.contains("#[allow(unconnected("),
            "{}",
            l0511[0].message
        );

        let actions = workspace.code_actions(file, offset_of(source, "u_child"));
        let fix = actions
            .iter()
            .find(|a| a.title == "Add #[allow(unconnected(unused_a, unused_b))]")
            .expect("expected pre-populated #[allow(unconnected(...))] quick fix");
        assert_eq!(fix.kind, CodeActionKind::QuickFix);
        assert!(fix.is_preferred);
        assert_eq!(fix.diagnostic_code.as_deref(), Some("L0511"));

        let updated = apply_edits(source, file, fix);
        assert!(
            updated.contains(
                "    #[allow(unconnected(unused_a, unused_b))]\n    child u_child (.clk(clk))"
            ),
            "{updated}"
        );
        assert!(
            lucid_syntax::parse(&updated).errors().is_empty(),
            "{updated}"
        );
        workspace
            .upsert_file("top.luc", &updated, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .all(|d| !(d.file == file && d.code == "L0511")),
            "expected L0511 resolved, got: {:?}",
            workspace.diagnostics()
        );

        // When an existing `#[allow(unconnected(unused_a))]` is present, applying the quick fix
        // appends the remaining unused output instead of adding a duplicate attribute.
        let partial_source = source.replace(
            "    child u_child (.clk(clk))",
            "    #[allow(unconnected(unused_a))]\n    child u_child (.clk(clk))",
        );
        workspace
            .upsert_file("top.luc", &partial_source, FileRole::Source)
            .unwrap();
        let partial_actions = workspace.code_actions(file, offset_of(&partial_source, "u_child"));
        let append_fix = partial_actions
            .iter()
            .find(|a| a.title == "Add 'unused_b' to #[allow(unconnected(...))]")
            .expect("expected append quick fix for existing #[allow(unconnected(...))]");
        let appended = apply_edits(&partial_source, file, append_fix);
        assert!(
            appended.contains("#[allow(unconnected(unused_a, unused_b))]"),
            "{appended}"
        );
        workspace
            .upsert_file("top.luc", &appended, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .all(|d| !(d.file == file && d.code == "L0511")),
            "expected L0511 resolved after append, got: {:?}",
            workspace.diagnostics()
        );
    }

    #[test]
    fn quick_fix_adds_missing_required_parameters_on_module_instance() {
        let source = "\
module child #(WIDTH : WIDTH > 0, OFFSET) (input clk, output q[WIDTH]) {
    always {
        q = clk ? OFFSET : 0
    }
}
module top (input clk, output led) {
    child u_child (.clk(clk))
    always {
        led = u_child.q[0]
    }
}
";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .any(|d| d.file == file && d.code == "L0402")
        );
        let actions = workspace.code_actions(file, offset_of(source, "u_child"));
        let fix = actions
            .iter()
            .find(|a| a.title == "Add all missing required parameters")
            .expect("expected missing parameters quick fix");
        assert!(fix.is_preferred);
        let updated = apply_edits(source, file, fix);
        assert!(
            updated.contains("child u_child (.clk(clk), #WIDTH(1), #OFFSET(0))"),
            "{updated}"
        );
        workspace
            .upsert_file("top.luc", &updated, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .all(|d| !(d.file == file && d.code == "L0402")),
            "expected L0402 resolved, got: {:?}",
            workspace.diagnostics()
        );
    }

    #[test]
    fn quick_fix_resolves_dff_reset_conflict_and_unused_dff() {
        let source = "\
module top (input clk, input rst, output out) {
    dff reg_a (.clk(clk), .rst(rst), .arst(rst))
    dff dead_reg (.clk(clk))
    always {
        reg_a.d = !reg_a.q
        dead_reg.d = 1
        out = reg_a.q
    }
}
";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();
        let actions = workspace.code_actions(file, offset_of(source, ".arst(rst)"));
        let fix = actions
            .iter()
            .find(|a| a.title == "Remove '.arst(...)' (keep synchronous reset)")
            .expect("expected reset conflict quick fix");
        assert_eq!(fix.diagnostic_code.as_deref(), Some("L0412"));
        let updated = apply_edits(source, file, fix);
        assert!(!updated.contains(".arst"), "{updated}");
        assert!(
            lucid_syntax::parse(&updated).errors().is_empty(),
            "{updated}"
        );

        workspace
            .upsert_file("top.luc", &updated, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .all(|d| !(d.file == file && d.code == "L0412"))
        );

        // Unused DFF quick fix removes both declaration and dead `.d` assignment.
        let dff_actions = workspace.code_actions(file, offset_of(&updated, "dead_reg"));
        let remove_dff = dff_actions
            .iter()
            .find(|a| a.title == "Remove unused DFF 'dead_reg'")
            .expect("expected remove unused DFF quick fix");
        assert_eq!(remove_dff.diagnostic_code.as_deref(), Some("L0510"));
        let cleaned = apply_edits(&updated, file, remove_dff);
        assert!(!cleaned.contains("dead_reg"), "{cleaned}");
        workspace
            .upsert_file("top.luc", &cleaned, FileRole::Source)
            .unwrap();
        assert!(
            workspace.diagnostics().iter().all(|d| d.file != file),
            "expected zero diagnostics after both fixes, got: {:?}",
            workspace.diagnostics()
        );
    }

    #[test]
    fn quick_fix_fixes_naming_case_deprecated_width_and_swapped_slice() {
        let source = "\
module top (input clk, input data[4][8], output out[4]) {
    const myConst = $width(data, 1)
    always {
        out = data[0][0:3] + (clk ? myConst[3:0] : 0)
    }
}
";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();

        // 1. Naming case fix renames both declaration and usage.
        let case_actions = workspace.code_actions(file, offset_of(source, "myConst"));
        let rename_fix = case_actions
            .iter()
            .find(|a| a.title == "Rename 'myConst' to 'MY_CONST'")
            .expect("expected naming case quick fix");
        let after_rename = apply_edits(source, file, rename_fix);
        assert!(after_rename.contains("const MY_CONST ="), "{after_rename}");
        assert!(after_rename.contains("MY_CONST[3:0]"), "{after_rename}");
        workspace
            .upsert_file("top.luc", &after_rename, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .all(|d| !(d.file == file && d.code == "L0301"))
        );

        // 2. Deprecated `$width(data, 1)` -> `$width(data[0])`.
        let width_actions = workspace.code_actions(file, offset_of(&after_rename, ", 1)"));
        let width_fix = width_actions
            .iter()
            .find(|a| a.title == "Replace with '$width(data[0])'")
            .expect("expected deprecated $width quick fix");
        assert_eq!(width_fix.diagnostic_code.as_deref(), Some("L0206"));
        let after_width = apply_edits(&after_rename, file, width_fix);
        assert!(after_width.contains("$width(data[0])"), "{after_width}");
        workspace
            .upsert_file("top.luc", &after_width, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .all(|d| !(d.file == file && d.code == "L0206"))
        );

        // 3. Reversed bit slice `[0:3]` -> `[3:0]`.
        let slice_actions = workspace.code_actions(file, offset_of(&after_width, "[0:3]"));
        let slice_fix = slice_actions
            .iter()
            .find(|a| a.title == "Swap slice bounds to '[3:0]'")
            .expect("expected swapped slice quick fix");
        assert_eq!(slice_fix.diagnostic_code.as_deref(), Some("L0203"));
        let after_slice = apply_edits(&after_width, file, slice_fix);
        assert!(after_slice.contains("data[0][3:0]"), "{after_slice}");
        workspace
            .upsert_file("top.luc", &after_slice, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .all(|d| !(d.file == file && d.code == "L0203"))
        );
    }

    #[test]
    fn quick_fix_suggests_typos_and_fixes_partial_driver_and_struct_members() {
        let source = "\
module top (input clk, output out[8]) {
    struct pkt { a[4], b[4] }
    sig value[8]
    const P = <pkt>(.a(4d1))
    always {
        value[3:0] = P.a
        out = valu + clk
    }
}
";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();

        // 1. Unknown signal typo `valu` -> `value`.
        let typo_actions = workspace.code_actions(file, offset_of(source, "valu "));
        let typo_fix = typo_actions
            .iter()
            .find(|a| a.title == "Replace 'valu' with 'value'")
            .expect("expected typo quick fix for 'valu'");
        assert_eq!(typo_fix.diagnostic_code.as_deref(), Some("L0110"));
        let after_typo = apply_edits(source, file, typo_fix);
        assert!(after_typo.contains("out = value + clk"), "{after_typo}");

        // 2. Missing struct member `.b(0)`.
        workspace
            .upsert_file("top.luc", &after_typo, FileRole::Source)
            .unwrap();
        let struct_actions = workspace.code_actions(file, offset_of(&after_typo, "<pkt>"));
        let struct_fix = struct_actions
            .iter()
            .find(|a| a.title == "Add missing struct member '.b(0)'")
            .expect("expected missing struct member quick fix");
        let after_struct = apply_edits(&after_typo, file, struct_fix);
        assert!(
            after_struct.contains("<pkt>(.a(4d1), .b(0))"),
            "{after_struct}"
        );

        // 3. Partial driver on `value` -> assigns default `value = 0` at top of always block.
        workspace
            .upsert_file("top.luc", &after_struct, FileRole::Source)
            .unwrap();
        let partial_actions = workspace.code_actions(file, offset_of(&after_struct, "value[3:0]"));
        let partial_fix = partial_actions
            .iter()
            .find(|a| a.title == "Assign default value (0) to 'value'")
            .expect("expected partial driver quick fix");
        assert_eq!(partial_fix.diagnostic_code.as_deref(), Some("L0515"));
        let after_partial = apply_edits(&after_struct, file, partial_fix);
        workspace
            .upsert_file("top.luc", &after_partial, FileRole::Source)
            .unwrap();
        assert!(
            workspace
                .diagnostics()
                .iter()
                .all(|d| !(d.file == file && d.code == "L0515")),
            "expected L0515 resolved, got: {:?}",
            workspace.diagnostics()
        );
    }

    #[test]
    fn quick_fix_works_on_acf_constraint_diagnostics() {
        let top = "module top (input clk, output led) {\n    always { led = clk }\n}\n";
        let acf = "\
pin clk CLOCK
pin lde LED0 STANDARD(LVCMOS33) INPUT_DELAY(clk, 2ns)
";
        let mut workspace = Workspace::new();
        workspace.set_board(Some(alchitry_boards::Board::Au));
        workspace.set_top(Some("top".to_owned()));
        workspace
            .upsert_file("top.luc", top, FileRole::Source)
            .unwrap();
        let acf_file = workspace
            .upsert_file("pins.acf", acf, FileRole::Source)
            .unwrap();

        // 1. Missing STANDARD on `pin clk CLOCK`.
        let std_actions = workspace.code_actions(acf_file, offset_of(acf, "pin clk CLOCK"));
        let std_fix = std_actions
            .iter()
            .find(|a| a.title.starts_with("Add 'STANDARD("))
            .expect("expected missing STANDARD quick fix");
        assert_eq!(std_fix.diagnostic_code.as_deref(), Some("C0203"));
        let with_std = apply_edits(acf, acf_file, std_fix);
        assert!(with_std.contains("pin clk CLOCK STANDARD("), "{with_std}");

        // 2. Typo on unknown top-level port `lde` -> `led`.
        workspace
            .upsert_file("pins.acf", &with_std, FileRole::Source)
            .unwrap();
        let port_actions = workspace.code_actions(acf_file, offset_of(&with_std, "lde"));
        let port_fix = port_actions
            .iter()
            .find(|a| a.title == "Replace port 'lde' with 'led'")
            .expect("expected unknown ACF port typo quick fix");
        assert_eq!(port_fix.diagnostic_code.as_deref(), Some("C0304"));
        let fixed_port = apply_edits(&with_std, acf_file, port_fix);
        assert!(fixed_port.contains("pin led LED0"), "{fixed_port}");

        // 3. `INPUT_DELAY` on output port `led` -> `OUTPUT_DELAY`.
        workspace
            .upsert_file("pins.acf", &fixed_port, FileRole::Source)
            .unwrap();
        let delay_actions = workspace.code_actions(acf_file, offset_of(&fixed_port, "INPUT_DELAY"));
        let delay_fix = delay_actions
            .iter()
            .find(|a| a.title == "Change 'INPUT_DELAY' to 'OUTPUT_DELAY'")
            .expect("expected INPUT_DELAY -> OUTPUT_DELAY quick fix");
        assert_eq!(delay_fix.diagnostic_code.as_deref(), Some("C0210"));
        let fixed_delay = apply_edits(&fixed_port, acf_file, delay_fix);
        assert!(
            fixed_delay.contains("OUTPUT_DELAY(clk, 2ns)"),
            "{fixed_delay}"
        );
    }

    #[test]
    fn quick_fix_handles_unknown_duplicate_and_empty_connections_and_invalid_attributes() {
        let source = "\
module child #(WIDTH = 8) (input clk, output out, output extra) {
    always {
        out = clk
        extra = 0
    }
}
module top (input clk, output led) {
    #[allow(unconnected(extra, bogus))]
    child u_child (.clck(clk), .clk(clk), #WIDT(4))
    #[async_reg(1)]
    dff reg_a (.clk())
    always {
        reg_a.d = !reg_a.q
        led = u_child.out & reg_a.q
    }
}
";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();

        // 1. Typo on unknown port `.clck` -> `.clk`.
        let port_actions = workspace.code_actions(file, offset_of(source, ".clck"));
        let port_typo = port_actions
            .iter()
            .find(|a| a.title == "Change '.clck' to '.clk'")
            .expect("expected unknown port typo fix");
        assert_eq!(port_typo.diagnostic_code.as_deref(), Some("L0405"));

        // 2. Typo on unknown parameter `#WIDT` -> `#WIDTH`.
        let param_actions = workspace.code_actions(file, offset_of(source, "#WIDT"));
        let param_typo = param_actions
            .iter()
            .find(|a| a.title == "Change '#WIDT' to '#WIDTH'")
            .expect("expected unknown parameter typo fix");
        assert_eq!(param_typo.diagnostic_code.as_deref(), Some("L0403"));

        // 3. Remove invalid port `bogus` from `#[allow(unconnected(extra, bogus))]`.
        let attr_actions = workspace.code_actions(file, offset_of(source, "bogus"));
        let attr_fix = attr_actions
            .iter()
            .find(|a| a.title == "Remove 'bogus' from #[allow(unconnected(...))]")
            .expect("expected invalid allow port removal fix");
        let after_attr = apply_edits(source, file, attr_fix);
        assert!(
            after_attr.contains("#[allow(unconnected(extra))]"),
            "{after_attr}"
        );

        // 4. Remove unexpected arguments from `#[async_reg(1)]`.
        let async_actions = workspace.code_actions(file, offset_of(source, "#[async_reg(1)]"));
        let async_fix = async_actions
            .iter()
            .find(|a| a.title == "Change to '#[async_reg]'")
            .expect("expected #[async_reg(1)] -> #[async_reg] fix");
        let after_async = apply_edits(source, file, async_fix);
        assert!(after_async.contains("#[async_reg]\n"), "{after_async}");

        // 5. Empty parens `.clk()` -> shorthand `.clk`.
        let empty_actions = workspace.code_actions(file, offset_of(source, ".clk()"));
        let shorthand_fix = empty_actions
            .iter()
            .find(|a| a.title == "Use shorthand connection '.clk'")
            .expect("expected shorthand connection quick fix");
        let after_shorthand = apply_edits(source, file, shorthand_fix);
        assert!(
            after_shorthand.contains("dff reg_a (.clk)"),
            "{after_shorthand}"
        );
    }

    #[test]
    fn quick_fix_handles_nested_case_duplicate_and_matching_struct_member_name() {
        let source = "\
module top (input a, input b, output out[4]) {
    struct pkt { food[4], bar[4] }
    sig foo<pkt>
    always {
        foo = <pkt>(.food(4d1), .bar(4d2))
        out = foo.foo
        case (a) {
            1:
                case (b) {
                    0: out = 4d1
                    0: out = 4d2
                    default: out = 4d3
                }
            default:
                out = 4d0
        }
    }
}
";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();

        // 1. Unknown struct member `foo.foo` -> replaces ONLY `.foo` with `.food`, keeping `foo.food`.
        let member_offset = source.find("foo.foo").unwrap() + 4;
        let member_actions =
            workspace.code_actions(file, TextRange::empty(TextSize::from(member_offset as u32)));
        let member_fix = member_actions
            .iter()
            .find(|a| a.title == "Replace '.foo' with '.food'")
            .expect("expected struct member typo fix for foo.foo");
        let fixed_member = apply_edits(source, file, member_fix);
        assert!(fixed_member.contains("out = foo.food"), "{fixed_member}");
        assert!(!fixed_member.contains("food.foo"), "{fixed_member}");

        // 2. Duplicate inner case branch removes ONLY the inner `0: out = 4d2`, keeping outer `1:` branch.
        let dup_pos = source.find("0: out = 4d2").unwrap();
        let dup_actions =
            workspace.code_actions(file, TextRange::empty(TextSize::from(dup_pos as u32)));
        let dup_fix = dup_actions
            .iter()
            .find(|a| a.title == "Remove duplicate case branch")
            .expect("expected duplicate case branch fix");
        let fixed_case = apply_edits(source, file, dup_fix);
        assert!(fixed_case.contains("0: out = 4d1"), "{fixed_case}");
        assert!(!fixed_case.contains("0: out = 4d2"), "{fixed_case}");
        assert!(fixed_case.contains("default: out = 4d3"), "{fixed_case}");
        assert!(
            lucid_syntax::parse(&fixed_case).errors().is_empty(),
            "{fixed_case}"
        );
    }

    #[test]
    fn quick_fix_acf_respects_slew_unsupported_standards_and_attribute_block_headers() {
        let top = "module top (input clk, output led) {\n    always { led = clk }\n}\n";
        let acf = "\
FOO(1) {
    pin clk CLOCK STANDARD(LVCMOS33)
}
pin led LED0 STANDARD(LVCMOS33) SLEW(FAST)
";
        let mut workspace = Workspace::new();
        workspace.set_board(Some(alchitry_boards::Board::Cu));
        workspace.set_top(Some("top".to_owned()));
        workspace
            .upsert_file("top.luc", top, FileRole::Source)
            .unwrap();
        let acf_file = workspace
            .upsert_file("pins.acf", acf, FileRole::Source)
            .unwrap();

        // 1. Unknown attribute in an ATTRIBUTE_BLOCK header must NOT offer a syntax-breaking removal.
        let block_actions = workspace.code_actions(acf_file, offset_of(acf, "FOO(1)"));
        assert!(
            block_actions
                .iter()
                .all(|a| !a.title.contains("Remove unknown attribute")),
            "should not offer raw removal on ATTRIBUTE_BLOCK header: {block_actions:?}"
        );

        // 2. SLEW on Cu LVCMOS33 (which has `slew: None`) must prefer removal and NOT suggest `SLEW(SLOW)`.
        let slew_actions = workspace.code_actions(acf_file, offset_of(acf, "SLEW(FAST)"));
        assert!(
            slew_actions
                .iter()
                .all(|a| !a.title.contains("Change to 'SLEW(")),
            "should not suggest SLEW values on slew-unsupported standard: {slew_actions:?}"
        );
        let remove_slew = slew_actions
            .iter()
            .find(|a| a.title == "Remove unsupported 'SLEW' attribute")
            .expect("expected remove unsupported SLEW quick fix");
        assert!(remove_slew.is_preferred);
        let fixed = apply_edits(acf, acf_file, remove_slew);
        assert!(
            fixed.contains("pin led LED0 STANDARD(LVCMOS33)\n"),
            "{fixed}"
        );
    }

    #[test]
    fn quick_fix_skips_naming_case_rename_when_referenced_by_readonly_library() {
        let user_mod = "module BadMod (input clk, output out) {\n    always { out = clk }\n}\n";
        let lib_user = "module lib_caller (input clk, output out) {\n    BadMod u (.clk(clk))\n    always { out = u.out }\n}\n";
        let mut workspace = Workspace::new();
        let user_file = workspace
            .upsert_file("bad_mod.luc", user_mod, FileRole::Source)
            .unwrap();
        workspace
            .upsert_file("lib_caller.luc", lib_user, FileRole::Library)
            .unwrap();
        let actions = workspace.code_actions(user_file, offset_of(user_mod, "BadMod"));
        assert!(
            actions
                .iter()
                .all(|a| !a.title.starts_with("Rename 'BadMod'")),
            "should not offer partial single-token rename when library references exist: {actions:?}"
        );
    }

    #[test]
    fn quick_fix_nested_struct_literal_targets_outer_struct_and_acf_preserves_trailing_comment() {
        let source = "\
module top (output out[4]) {
    struct inner { x[4] }
    struct outer { a<inner>, b[4] }
    sig s<outer>
    always {
        s = <outer>(.a(<inner>(.x(4d1))))
        out = s.b
    }
}
";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();
        let actions = workspace.code_actions(file, offset_of(source, "<outer>("));
        let fix = actions
            .iter()
            .find(|a| a.title == "Add missing struct member '.b(0)'")
            .expect("expected missing outer struct member '.b' fix");
        let fixed = apply_edits(source, file, fix);
        assert!(
            fixed.contains("s = <outer>(.a(<inner>(.x(4d1))), .b(0))"),
            "{fixed}"
        );

        // ACF pin with trailing line comment inserts STANDARD(...) before the comment.
        let acf = "pin clk CLOCK // system clock\n";
        let mut acf_ws = Workspace::new();
        acf_ws.set_board(Some(alchitry_boards::Board::Au));
        acf_ws.set_top(Some("top".to_owned()));
        acf_ws
            .upsert_file(
                "top.luc",
                "module top (input clk) {\n    always {}\n}\n",
                FileRole::Source,
            )
            .unwrap();
        let acf_file = acf_ws
            .upsert_file("pins.acf", acf, FileRole::Source)
            .unwrap();
        let acf_actions = acf_ws.code_actions(acf_file, offset_of(acf, "CLOCK"));
        let std_fix = acf_actions
            .iter()
            .find(|a| a.title.starts_with("Add 'STANDARD("))
            .expect("expected Add STANDARD quick fix");
        let fixed_acf = apply_edits(acf, acf_file, std_fix);
        assert!(
            fixed_acf.contains("pin clk CLOCK STANDARD(LVCMOS33) // system clock\n"),
            "{fixed_acf}"
        );
    }

    #[test]
    fn quick_fix_handles_hls_signal_typo_and_allow_unconnected_trailing_comma() {
        let source = "\
module child (input clk, output used, output unused_a, output unused_b) {
    always {
        used = clk
        unused_a = 0
        unused_b = 0
    }
}
module top (input clk, output out) {
    #[allow(unconnected(unused_a, ))]
    child u (.clk(clk))
    always {
        out = u.used
    }
}
hls module hls_add (input clk, input a[8], output res[8]) {
    var total[8] = a
    res = totla
}
";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();

        // 1. Existing `#[allow(unconnected(unused_a, ))]` with trailing comma appends cleanly.
        let allow_actions = workspace.code_actions(file, offset_of(source, "u (.clk"));
        let allow_fix = allow_actions
            .iter()
            .find(|a| a.title == "Add 'unused_b' to #[allow(unconnected(...))]")
            .expect("expected append to #[allow(unconnected(...))] fix");
        let after_allow = apply_edits(source, file, allow_fix);
        assert!(
            after_allow.contains("#[allow(unconnected(unused_a, unused_b))]"),
            "{after_allow}"
        );
        assert!(!after_allow.contains(", ,"), "{after_allow}");

        // 2. Typo inside an `hls module` suggests `total` for `totla`.
        let hls_actions = workspace.code_actions(file, offset_of(source, "totla"));
        let hls_fix = hls_actions
            .iter()
            .find(|a| a.title == "Replace 'totla' with 'total'")
            .expect("expected HLS signal typo fix");
        let after_hls = apply_edits(source, file, hls_fix);
        assert!(after_hls.contains("res = total"), "{after_hls}");
    }

    #[test]
    fn quick_fix_adds_context_aware_dff_d_or_q_suffix() {
        let source = "\
module child (input in_sig[8], output out_sig[8]) {
    always {
        out_sig = in_sig
    }
}
module top (input clk, output out[8]) {
    struct pkt { val[8] }
    .clk(clk) {
        dff count[8]
        dff arr[4][8]
        dff idx[2]
        dff p<pkt>
        dff out_sig[8]
        dff in_sig[8]
    }
    child u1 (.in_sig(count), .out_sig(arr[0]))
    child u2 (.in_sig, .out_sig)
    always {
        count = 8d1
        arr[idx] = p.val
        p.val = count[7:0]
        out = count + arr[idx] + p.val
    }
}
";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", source, FileRole::Source)
            .unwrap();

        // 1. Write target `count = 8d1` -> `count.d = 8d1`.
        let write_pos = source.find("count = 8d1").unwrap();
        let write_actions =
            workspace.code_actions(file, TextRange::empty(TextSize::from(write_pos as u32)));
        let write_fix = write_actions
            .iter()
            .find(|a| a.title == "Add '.d' suffix to 'count'")
            .expect("expected .d quick fix on write target");
        assert_eq!(write_fix.diagnostic_code.as_deref(), Some("L0115"));
        assert!(write_fix.is_preferred);
        let after_write = apply_edits(source, file, write_fix);
        assert!(after_write.contains("count.d = 8d1"), "{after_write}");

        // 2. Read expression `count[7:0]` -> `count.q[7:0]`.
        let read_pos = source.find("count[7:0]").unwrap();
        let read_actions =
            workspace.code_actions(file, TextRange::empty(TextSize::from(read_pos as u32)));
        let read_fix = read_actions
            .iter()
            .find(|a| a.title == "Add '.q' suffix to 'count'")
            .expect("expected .q quick fix on indexed read");
        let after_read = apply_edits(source, file, read_fix);
        assert!(after_read.contains("p.val = count.q[7:0]"), "{after_read}");

        // 3. Nested DFF `arr[idx] = p.val`: outer `arr` -> `.d`, inner `idx` -> `.q`, RHS `p.val` -> `p.q.val`.
        let nested_line = source.find("arr[idx] = p.val").unwrap();
        let arr_actions =
            workspace.code_actions(file, TextRange::empty(TextSize::from(nested_line as u32)));
        let arr_fix = arr_actions
            .iter()
            .find(|a| a.title == "Add '.d' suffix to 'arr'")
            .expect("expected .d quick fix on arr[idx] target");
        let after_arr = apply_edits(source, file, arr_fix);
        assert!(after_arr.contains("arr.d[idx] = p.val"), "{after_arr}");

        let idx_actions = workspace.code_actions(
            file,
            TextRange::empty(TextSize::from((nested_line + 4) as u32)),
        );
        let idx_fix = idx_actions
            .iter()
            .find(|a| a.title == "Add '.q' suffix to 'idx'")
            .expect("expected .q quick fix on nested idx inside arr[idx]");
        let after_idx = apply_edits(source, file, idx_fix);
        assert!(after_idx.contains("arr[idx.q] = p.val"), "{after_idx}");

        // 4. Struct DFF write `p.val = ...` -> `p.d.val = ...`, read `p.val` -> `p.q.val`.
        let p_write_pos = source.find("p.val = count").unwrap();
        let p_write_actions =
            workspace.code_actions(file, TextRange::empty(TextSize::from(p_write_pos as u32)));
        let p_write_fix = p_write_actions
            .iter()
            .find(|a| a.title == "Add '.d' suffix to 'p'")
            .expect("expected .d quick fix on struct DFF write");
        let after_p_write = apply_edits(source, file, p_write_fix);
        assert!(
            after_p_write.contains("p.d.val = count[7:0]"),
            "{after_p_write}"
        );

        let p_read_pos = source.find("= p.val").unwrap() + 2;
        let p_read_actions =
            workspace.code_actions(file, TextRange::empty(TextSize::from(p_read_pos as u32)));
        let p_read_fix = p_read_actions
            .iter()
            .find(|a| a.title == "Add '.q' suffix to 'p'")
            .expect("expected .q quick fix on struct DFF read");
        let after_p_read = apply_edits(source, file, p_read_fix);
        assert!(
            after_p_read.contains("arr[idx] = p.q.val"),
            "{after_p_read}"
        );

        // 5. Instance port connections: `.in_sig(count)` -> `.q`, `.out_sig(arr[0])` -> `.d`.
        let in_conn_pos = source.find(".in_sig(count)").unwrap() + 8;
        let in_conn_actions =
            workspace.code_actions(file, TextRange::empty(TextSize::from(in_conn_pos as u32)));
        let in_conn_fix = in_conn_actions
            .iter()
            .find(|a| a.title == "Add '.q' suffix to 'count'")
            .expect("expected .q quick fix on input port connection");
        assert!(apply_edits(source, file, in_conn_fix).contains(".in_sig(count.q)"));

        let out_conn_pos = source.find(".out_sig(arr[0])").unwrap() + 9;
        let out_conn_actions =
            workspace.code_actions(file, TextRange::empty(TextSize::from(out_conn_pos as u32)));
        let out_conn_fix = out_conn_actions
            .iter()
            .find(|a| a.title == "Add '.d' suffix to 'arr'")
            .expect("expected .d quick fix on output port connection");
        assert!(apply_edits(source, file, out_conn_fix).contains(".out_sig(arr.d[0])"));

        // 6. Shorthand connections on `u2`: `.in_sig` -> `.in_sig(in_sig.q)`, `.out_sig` -> `.out_sig(out_sig.d)`.
        let sh_in_pos = source.find("child u2 (.in_sig").unwrap() + 10;
        let sh_in_actions =
            workspace.code_actions(file, TextRange::empty(TextSize::from(sh_in_pos as u32)));
        let sh_in_fix = sh_in_actions
            .iter()
            .find(|a| a.title == "Connect '.in_sig(in_sig.q)'")
            .expect("expected shorthand input DFF connection fix");
        assert!(
            apply_edits(source, file, sh_in_fix).contains("child u2 (.in_sig(in_sig.q), .out_sig)")
        );

        let sh_out_pos = source.find(", .out_sig)").unwrap() + 2;
        let sh_out_actions =
            workspace.code_actions(file, TextRange::empty(TextSize::from(sh_out_pos as u32)));
        let sh_out_fix = sh_out_actions
            .iter()
            .find(|a| a.title == "Connect '.out_sig(out_sig.d)'")
            .expect("expected shorthand output DFF connection fix");
        assert!(
            apply_edits(source, file, sh_out_fix)
                .contains("child u2 (.in_sig, .out_sig(out_sig.d))")
        );
    }
}
