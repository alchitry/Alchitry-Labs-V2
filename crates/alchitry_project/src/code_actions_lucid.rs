use std::collections::HashSet;

use alchitry_diagnostics::{Diagnostic, FileId};
use lucid_analysis::{
    ModuleRef, ParamEnv, codes, default_env, global_scope, module_interface, module_signature,
    project_index,
};
use lucid_syntax::{SyntaxKind, SyntaxNode, ast};
use text_size::{TextRange, TextSize};

use crate::{
    CodeActionKind, Workspace, WorkspaceCodeAction,
    code_actions::{
        best_name_suggestions, extract_single_quoted, insert_connections_edit, line_indent,
        ranges_intersect, removal_range,
    },
};

impl Workspace {
    /// Collects file-level Lucid quick fixes that may apply to modules, HLS modules, or globals
    /// (naming case fixes via workspace rename, deprecated `$width`, reversed slice bounds,
    /// invalid attributes, typo suggestions, missing struct literal members, duplicate case branches).
    pub(crate) fn collect_lucid_file_actions(
        &mut self,
        file: FileId,
        text: &str,
        root: &ast::SourceFile,
        query_range: TextRange,
        diagnostics: &[Diagnostic],
        actions: &mut Vec<WorkspaceCodeAction>,
    ) {
        // 1. Naming-case quick fixes (need `&mut self` to invoke `self.rename`).
        for diag in diagnostics {
            if !ranges_intersect(diag.range, query_range) {
                continue;
            }
            if matches!(
                diag.code,
                codes::MODULE_NAME_CASE | codes::GLOBAL_NAME_CASE | codes::DECLARATION_NAME_CASE
            ) {
                self.collect_naming_case_action(file, text, diag, actions);
            }
        }

        // 2. Diagnostic-driven quick fixes that only need `&self`.
        for diag in diagnostics {
            if diag.code == codes::WIDTH_DIMENSION_DEPRECATED {
                collect_deprecated_width_action(file, root, query_range, diag, actions);
                continue;
            }
            if !ranges_intersect(diag.range, query_range) {
                continue;
            }
            match diag.code {
                codes::INVALID_BOUNDS => {
                    collect_swapped_slice_action(file, text, root, diag, actions);
                }
                codes::INVALID_ATTRIBUTE | codes::HLS_INVALID_ATTRIBUTE => {
                    collect_invalid_attribute_actions(file, text, root, diag, actions);
                }
                codes::DUPLICATE_CASE_VALUE => {
                    collect_duplicate_case_action(file, text, root, diag, actions);
                }
                codes::UNKNOWN_MODULE => {
                    self.collect_unknown_module_typo_actions(file, text, diag, actions);
                }
                codes::UNKNOWN_GLOBAL => {
                    self.collect_unknown_global_typo_actions(file, root, diag, actions);
                }
                codes::UNKNOWN_SIGNAL => {
                    self.collect_unknown_signal_typo_actions(file, text, root, diag, actions);
                }
                codes::UNKNOWN_STRUCT_MEMBER => {
                    collect_unknown_struct_member_actions(file, root, diag, actions);
                }
                codes::MISSING_DFF_SUFFIX => {
                    collect_missing_dff_suffix_action(file, root, diag, actions);
                }
                codes::INVALID_DIMENSIONS => {
                    self.collect_missing_struct_member_actions(file, root, diag, actions);
                }
                _ => {}
            }
        }
    }

    /// Collects quick fixes on a module instance for:
    /// - `L0511` (`INSTANCE_OUTPUT_UNCONNECTED`): adding/updating `#[allow(unconnected(...))]`
    /// - `L0402` (`MISSING_PARAMETER`): adding missing required `#PARAM(...)`
    /// - `L0403`, `L0404`, `L0405`, `L0417`: unknown/duplicate/empty connections
    pub(crate) fn collect_instance_diagnostic_actions(
        &self,
        file: FileId,
        text: &str,
        instance: &ast::ModuleInst,
        diagnostics: &[Diagnostic],
        actions: &mut Vec<WorkspaceCodeAction>,
    ) {
        let instance_range = instance.syntax().text_range();
        let Some(module_name) = instance.module_name().map(|name| name.text()) else {
            return;
        };
        let Some(instance_name) = instance.name().map(|name| name.text()) else {
            return;
        };

        // 1. Unused outputs (`L0511`) -> `#[allow(unconnected(sig1, sig2))]`
        collect_unused_output_actions(file, text, instance, &instance_name, diagnostics, actions);

        let index = project_index(&self.db, self.project);
        let Some(module_ref) = index.module(&module_name) else {
            return;
        };

        // 2. Missing required parameters (`L0402`).
        let (required_params, all_param_names): (Vec<(String, String)>, Vec<String>) =
            match module_ref {
                ModuleRef::Lucid(module_id) => {
                    let sig = module_signature(&self.db, self.project, module_id);
                    let all_names = sig.params.iter().map(|p| p.name.clone()).collect();
                    let req =
                        sig.params
                            .iter()
                            .filter(|p| p.default.is_none() || p.test_only)
                            .map(|p| {
                                let suggested = p.default_expr.clone().unwrap_or_else(|| {
                                    suggest_param_value(p.constraint.as_deref())
                                });
                                (p.name.clone(), suggested)
                            })
                            .collect();
                    (req, all_names)
                }
                ModuleRef::External(_) => {
                    let env = ParamEnv::new(&self.db, Vec::new());
                    let iface = module_interface(&self.db, self.project, module_ref, env);
                    let all_names = iface.params.iter().map(|p| p.name.clone()).collect();
                    let req = iface
                        .params
                        .iter()
                        .filter(|p| p.default.is_none())
                        .map(|p| (p.name.clone(), "0".to_owned()))
                        .collect();
                    (req, all_names)
                }
            };

        let mut connected_params = inherited_param_connections(instance.syntax());
        if let Some(inst_cons) = instance.inst_cons() {
            for connection in inst_cons.connections() {
                if let ast::Connection::Param(param_con) = connection
                    && let Some(name) = param_con.name()
                {
                    connected_params.insert(name.text());
                }
            }
        }
        let missing_params: Vec<(String, String)> = required_params
            .into_iter()
            .filter(|(name, _)| !connected_params.contains(name))
            .collect();
        let has_missing_param_diag = diagnostics.iter().any(|diag| {
            diag.code == codes::MISSING_PARAMETER && ranges_intersect(instance_range, diag.range)
        });
        if !missing_params.is_empty() && has_missing_param_diag {
            let diag_code = Some(codes::MISSING_PARAMETER.to_owned());
            if missing_params.len() == 1 {
                let (name, val) = &missing_params[0];
                let conn = format!("#{name}({val})");
                if let Some((edit_range, replacement)) =
                    insert_connections_edit(text, instance.syntax(), instance.inst_cons(), &[conn])
                {
                    actions.push(WorkspaceCodeAction {
                        title: format!("Add missing parameter '#{name}({val})'"),
                        kind: CodeActionKind::QuickFix,
                        edits: vec![(file, edit_range, replacement)],
                        is_preferred: true,
                        diagnostic_code: diag_code,
                    });
                }
            } else {
                let all_conns: Vec<String> = missing_params
                    .iter()
                    .map(|(name, val)| format!("#{name}({val})"))
                    .collect();
                if let Some((edit_range, replacement)) = insert_connections_edit(
                    text,
                    instance.syntax(),
                    instance.inst_cons(),
                    &all_conns,
                ) {
                    actions.push(WorkspaceCodeAction {
                        title: "Add all missing required parameters".to_owned(),
                        kind: CodeActionKind::QuickFix,
                        edits: vec![(file, edit_range, replacement)],
                        is_preferred: true,
                        diagnostic_code: diag_code.clone(),
                    });
                }
                for (name, val) in &missing_params {
                    let conn = format!("#{name}({val})");
                    if let Some((edit_range, replacement)) = insert_connections_edit(
                        text,
                        instance.syntax(),
                        instance.inst_cons(),
                        &[conn],
                    ) {
                        actions.push(WorkspaceCodeAction {
                            title: format!("Add missing parameter '#{name}({val})'"),
                            kind: CodeActionKind::QuickFix,
                            edits: vec![(file, edit_range, replacement)],
                            is_preferred: false,
                            diagnostic_code: diag_code.clone(),
                        });
                    }
                }
            }
        }

        // 3. Unknown parameter / unknown port / duplicate connection / missing value on this instance.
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
        let all_port_names: Vec<String> = interface.ports.iter().map(|p| p.name.clone()).collect();

        if let Some(inst_cons) = instance.inst_cons() {
            collect_inst_cons_diagnostic_actions(
                file,
                text,
                &inst_cons,
                &all_param_names,
                &all_port_names,
                diagnostics,
                actions,
            );
        }
    }

    /// Collects quick fixes on a DFF declaration for:
    /// - `L0412` (`DFF_RESET_CONFLICT`): removing `.arst(...)` or `.rst(...)`
    /// - `L0413` (`UNKNOWN_DFF_CONNECTION`), `L0414` (`UNKNOWN_DFF_PARAMETER`)
    /// - `L0302` (`DUPLICATE_BODY_NAME` on duplicate DFF connection)
    /// - `L0417` (`MISSING_CONNECTION_VALUE`)
    pub(crate) fn collect_dff_diagnostic_actions(
        &self,
        file: FileId,
        text: &str,
        dff: &ast::DffDec,
        diagnostics: &[Diagnostic],
        actions: &mut Vec<WorkspaceCodeAction>,
    ) {
        let Some(inst_cons) = dff.inst_cons() else {
            return;
        };
        let dff_range = dff.syntax().text_range();

        // DFF reset conflict: both `.rst(...)` and `.arst(...)`.
        if diagnostics.iter().any(|diag| {
            diag.code == codes::DFF_RESET_CONFLICT && ranges_intersect(dff_range, diag.range)
        }) {
            for connection in inst_cons.connections() {
                if let ast::Connection::Sig(sig_con) = connection
                    && let Some(name) = sig_con.name().map(|n| n.text())
                    && matches!(name.as_str(), "arst" | "rst")
                    && let Some((edit_range, replacement)) =
                        remove_connection_edit(text, &inst_cons, sig_con.syntax())
                {
                    let (title, preferred) = if name == "arst" {
                        (
                            "Remove '.arst(...)' (keep synchronous reset)".to_owned(),
                            true,
                        )
                    } else {
                        (
                            "Remove '.rst(...)' (keep asynchronous reset)".to_owned(),
                            false,
                        )
                    };
                    actions.push(WorkspaceCodeAction {
                        title,
                        kind: CodeActionKind::QuickFix,
                        edits: vec![(file, edit_range, replacement)],
                        is_preferred: preferred,
                        diagnostic_code: Some(codes::DFF_RESET_CONFLICT.to_owned()),
                    });
                }
            }
        }

        let valid_params = vec!["INIT".to_owned()];
        let valid_ports = vec![
            "clk".to_owned(),
            "rst".to_owned(),
            "arst".to_owned(),
            "d".to_owned(),
            "q".to_owned(),
        ];
        collect_inst_cons_diagnostic_actions(
            file,
            text,
            &inst_cons,
            &valid_params,
            &valid_ports,
            diagnostics,
            actions,
        );
    }

    fn collect_naming_case_action(
        &mut self,
        file: FileId,
        text: &str,
        diag: &Diagnostic,
        actions: &mut Vec<WorkspaceCodeAction>,
    ) {
        let start = usize::from(diag.range.start()).min(text.len());
        let end = usize::from(diag.range.end()).min(text.len());
        let Some(current) = text.get(start..end) else {
            return;
        };
        if current.is_empty() {
            return;
        }
        let suggested = if diag.message.contains("SCREAMING_SNAKE_CASE") {
            to_screaming_snake_case(current)
        } else if diag.message.contains("PascalCase") {
            to_pascal_case(current)
        } else if diag.message.contains("lowercase") {
            to_snake_case(current)
        } else {
            return;
        };
        if suggested.is_empty() || suggested == current {
            return;
        }

        let edits = match self.rename(file, diag.range.start(), &suggested) {
            Ok(edits) if !edits.is_empty() => edits,
            Ok(_) => return,
            Err(_) => {
                // Only fall back to a local single-token edit when the symbol has no tracked
                // symbol occurrences at all (e.g., an unindexed local declaration). If any
                // occurrences exist, `rename` failed for a safety reason (such as read-only
                // component/IP references or cross-language invalidity), so skip the fix instead
                // of breaking references.
                if !self.references(file, diag.range.start()).is_empty() {
                    return;
                }
                vec![(file, diag.range, suggested.clone())]
            }
        };
        actions.push(WorkspaceCodeAction {
            title: format!("Rename '{current}' to '{suggested}'"),
            kind: CodeActionKind::QuickFix,
            edits,
            is_preferred: true,
            diagnostic_code: Some(diag.code.to_owned()),
        });
    }

    fn collect_unknown_module_typo_actions(
        &self,
        file: FileId,
        text: &str,
        diag: &Diagnostic,
        actions: &mut Vec<WorkspaceCodeAction>,
    ) {
        let start = usize::from(diag.range.start()).min(text.len());
        let end = usize::from(diag.range.end()).min(text.len());
        let Some(current) = text.get(start..end) else {
            return;
        };
        let index = project_index(&self.db, self.project);
        let candidates: Vec<String> = index.modules.iter().map(|(name, _)| name.clone()).collect();
        for (idx, suggestion) in best_name_suggestions(current, &candidates, 2)
            .into_iter()
            .enumerate()
        {
            actions.push(WorkspaceCodeAction {
                title: format!("Replace module '{current}' with '{suggestion}'"),
                kind: CodeActionKind::QuickFix,
                edits: vec![(file, diag.range, suggestion)],
                is_preferred: idx == 0,
                diagnostic_code: Some(diag.code.to_owned()),
            });
        }
    }

    fn collect_unknown_global_typo_actions(
        &self,
        file: FileId,
        root: &ast::SourceFile,
        diag: &Diagnostic,
        actions: &mut Vec<WorkspaceCodeAction>,
    ) {
        let Some(signal) = find_signal_for_range(root, diag.range) else {
            return;
        };
        let names: Vec<ast::Name> = signal.names().collect();
        if names.is_empty() {
            return;
        }
        let index = project_index(&self.db, self.project);
        if diag.message.starts_with("Unknown global namespace") {
            let bad = names[0].text();
            let candidates: Vec<String> = index.globals.iter().map(|(n, _)| n.clone()).collect();
            for (idx, suggestion) in best_name_suggestions(&bad, &candidates, 2)
                .into_iter()
                .enumerate()
            {
                actions.push(WorkspaceCodeAction {
                    title: format!("Replace '{bad}' with '{suggestion}'"),
                    kind: CodeActionKind::QuickFix,
                    edits: vec![(file, names[0].syntax().text_range(), suggestion)],
                    is_preferred: idx == 0,
                    diagnostic_code: Some(diag.code.to_owned()),
                });
            }
        } else if names.len() >= 2
            && diag.message.starts_with("Unknown member")
            && let Some(global_id) = index.global(&names[0].text())
        {
            let global_name = names[0].text();
            let bad = names[1].text();
            let scope = global_scope(&self.db, self.project, global_id);
            let mut candidates: Vec<String> = Vec::new();
            for (path, _) in &scope.constants {
                if path.len() == 2 && path[0] == global_name {
                    candidates.push(path[1].clone());
                }
            }
            for e in &scope.enums {
                if e.global == global_name {
                    candidates.push(e.name.clone());
                }
            }
            for s in &scope.structs {
                if let Some(rest) = s.name.strip_prefix(&format!("{global_name}.")) {
                    candidates.push(rest.to_owned());
                }
            }
            for (idx, suggestion) in best_name_suggestions(&bad, &candidates, 2)
                .into_iter()
                .enumerate()
            {
                actions.push(WorkspaceCodeAction {
                    title: format!("Replace '{bad}' with '{suggestion}'"),
                    kind: CodeActionKind::QuickFix,
                    edits: vec![(file, names[1].syntax().text_range(), suggestion)],
                    is_preferred: idx == 0,
                    diagnostic_code: Some(diag.code.to_owned()),
                });
            }
        }
    }

    fn collect_unknown_signal_typo_actions(
        &self,
        file: FileId,
        text: &str,
        root: &ast::SourceFile,
        diag: &Diagnostic,
        actions: &mut Vec<WorkspaceCodeAction>,
    ) {
        let Some(candidates) = root.items().find_map(|item| match item {
            ast::Item::Module(m) if ranges_intersect(m.syntax().text_range(), diag.range) => {
                Some(collect_all_module_identifiers(
                    m.param_list(),
                    m.port_list(),
                    m.body().as_ref().map(ast::AstNode::syntax),
                ))
            }
            ast::Item::HlsModule(m) if ranges_intersect(m.syntax().text_range(), diag.range) => {
                Some(collect_all_module_identifiers(
                    m.param_list(),
                    m.port_list(),
                    m.body().as_ref().map(ast::AstNode::syntax),
                ))
            }
            _ => None,
        }) else {
            return;
        };
        let (target_range, bad_name) = if let Some(signal) = find_signal_for_range(root, diag.range)
            && let Some(first) = signal.name()
        {
            (first.syntax().text_range(), first.text())
        } else {
            let start = usize::from(diag.range.start()).min(text.len());
            let end = usize::from(diag.range.end()).min(text.len());
            let Some(raw) = text.get(start..end) else {
                return;
            };
            if raw.starts_with('.') || raw.starts_with('#') {
                return;
            }
            (diag.range, raw.to_owned())
        };
        for (idx, suggestion) in best_name_suggestions(&bad_name, &candidates, 2)
            .into_iter()
            .enumerate()
        {
            actions.push(WorkspaceCodeAction {
                title: format!("Replace '{bad_name}' with '{suggestion}'"),
                kind: CodeActionKind::QuickFix,
                edits: vec![(file, target_range, suggestion)],
                is_preferred: idx == 0,
                diagnostic_code: Some(diag.code.to_owned()),
            });
        }
    }

    fn collect_missing_struct_member_actions(
        &self,
        file: FileId,
        root: &ast::SourceFile,
        diag: &Diagnostic,
        actions: &mut Vec<WorkspaceCodeAction>,
    ) {
        if !diag.message.starts_with("Missing required member") {
            return;
        }
        let struct_consts: Vec<ast::StructConst> = root
            .syntax()
            .descendants()
            .filter_map(ast::StructConst::cast)
            .filter(|node| ranges_intersect(node.syntax().text_range(), diag.range))
            .collect();
        let Some(struct_const) = struct_consts
            .iter()
            .find(|node| node.syntax().text_range() == diag.range)
            .or_else(|| {
                struct_consts
                    .iter()
                    .min_by_key(|node| node.syntax().text_range().len())
            })
            .cloned()
        else {
            return;
        };
        let Some(struct_type) = struct_const.struct_type() else {
            return;
        };
        let path: Vec<String> = struct_type.names().map(|n| n.text()).collect();
        let all_members = self.resolve_struct_member_names(struct_const.syntax(), &path);
        if all_members.is_empty() {
            return;
        }
        let present: HashSet<String> = struct_const
            .members()
            .filter_map(|m| m.name().map(|n| n.text()))
            .collect();
        let missing: Vec<String> = all_members
            .into_iter()
            .filter(|name| !present.contains(name))
            .collect();
        if missing.is_empty() {
            return;
        }

        if missing.len() == 1 {
            let member = &missing[0];
            let entry = format!(".{member}(0)");
            if let Some((edit_range, replacement)) =
                insert_struct_const_members_edit(&struct_const, &[entry])
            {
                actions.push(WorkspaceCodeAction {
                    title: format!("Add missing struct member '.{member}(0)'"),
                    kind: CodeActionKind::QuickFix,
                    edits: vec![(file, edit_range, replacement)],
                    is_preferred: true,
                    diagnostic_code: Some(diag.code.to_owned()),
                });
            }
        } else {
            let entries: Vec<String> = missing.iter().map(|m| format!(".{m}(0)")).collect();
            if let Some((edit_range, replacement)) =
                insert_struct_const_members_edit(&struct_const, &entries)
            {
                actions.push(WorkspaceCodeAction {
                    title: "Add all missing struct members".to_owned(),
                    kind: CodeActionKind::QuickFix,
                    edits: vec![(file, edit_range, replacement)],
                    is_preferred: true,
                    diagnostic_code: Some(diag.code.to_owned()),
                });
            }
        }
    }

    fn resolve_struct_member_names(&self, context: &SyntaxNode, path: &[String]) -> Vec<String> {
        // Local struct in enclosing module or global.
        if path.len() == 1 {
            for ancestor in context.ancestors() {
                if let Some(module) = ast::Module::cast(ancestor.clone())
                    && let Some(body) = module.body()
                {
                    for stat in body.stats() {
                        if let ast::Stat::Struct(st) = stat
                            && st.name().is_some_and(|n| n.text() == path[0])
                        {
                            return st
                                .members()
                                .filter_map(|m| m.name().map(|n| n.text()))
                                .collect();
                        }
                    }
                } else if let Some(global) = ast::Global::cast(ancestor) {
                    for stat in global.stats() {
                        if let ast::GlobalStat::Struct(st) = stat
                            && st.name().is_some_and(|n| n.text() == path[0])
                        {
                            return st
                                .members()
                                .filter_map(|m| m.name().map(|n| n.text()))
                                .collect();
                        }
                    }
                }
            }
        }
        // Global struct across workspace (`Global.struct_name`).
        if path.len() == 2 {
            let index = project_index(&self.db, self.project);
            if let Some(global_id) = index.global(&path[0]) {
                let scope = global_scope(&self.db, self.project, global_id);
                let full_name = format!("{}.{}", path[0], path[1]);
                if let Some(st) = scope.structs.iter().find(|s| s.name == full_name) {
                    return st.members.iter().map(|m| m.name.clone()).collect();
                }
            }
        }
        Vec::new()
    }
}

/// Generates quick fixes for `L0511` (`INSTANCE_OUTPUT_UNCONNECTED`) by inserting or updating
/// `#[allow(unconnected(port1, port2))]` above the module instance.
fn collect_unused_output_actions(
    file: FileId,
    text: &str,
    instance: &ast::ModuleInst,
    instance_name: &str,
    diagnostics: &[Diagnostic],
    actions: &mut Vec<WorkspaceCodeAction>,
) {
    let instance_range = instance.syntax().text_range();
    let prefix = format!("{instance_name}.");
    let mut unused_ports = Vec::new();
    let mut seen_ports = HashSet::new();
    for diag in diagnostics {
        if diag.code != codes::INSTANCE_OUTPUT_UNCONNECTED
            || !ranges_intersect(instance_range, diag.range)
        {
            continue;
        }
        if let Some(full) = extract_single_quoted(&diag.message)
            && let Some(port) = full.strip_prefix(&prefix)
            && !port.is_empty()
            && seen_ports.insert(port.to_owned())
        {
            unused_ports.push(port.to_owned());
        }
    }
    if unused_ports.is_empty() {
        return;
    }

    // Check if an existing `#[allow(unconnected(...))]` attribute is already present on this instance.
    if let Some((call_node, existing_ports)) = find_existing_allow_unconnected_call(instance) {
        let to_add: Vec<String> = unused_ports
            .iter()
            .filter(|port| !existing_ports.contains(port.as_str()))
            .cloned()
            .collect();
        if !to_add.is_empty()
            && let Some(r_paren_start) = call_node
                .syntax()
                .children_with_tokens()
                .filter_map(|e| e.into_token())
                .filter(|t| t.kind() == SyntaxKind::R_PAREN)
                .last()
                .map(|t| t.text_range().start())
        {
            let trailing_comma_end = call_node
                .syntax()
                .children_with_tokens()
                .filter(|e| e.text_range().end() <= r_paren_start)
                .filter(|e| match e.as_token() {
                    Some(t) => !t.kind().is_trivia(),
                    None => true,
                })
                .last()
                .and_then(|e| e.into_token())
                .filter(|t| t.kind() == SyntaxKind::COMMA)
                .map(|t| t.text_range().end());
            let joined = to_add.join(", ");
            let (edit_range, insert_text) = if existing_ports.is_empty() {
                (TextRange::empty(r_paren_start), joined.clone())
            } else if let Some(comma_end) = trailing_comma_end {
                let between = text
                    .get(usize::from(comma_end)..usize::from(r_paren_start))
                    .unwrap_or_default();
                if between.bytes().all(|b| matches!(b, b' ' | b'\t')) {
                    (
                        TextRange::new(comma_end, r_paren_start),
                        format!(" {joined}"),
                    )
                } else {
                    (TextRange::empty(comma_end), format!(" {joined}"))
                }
            } else {
                (TextRange::empty(r_paren_start), format!(", {joined}"))
            };
            actions.push(WorkspaceCodeAction {
                title: format!("Add '{joined}' to #[allow(unconnected(...))]"),
                kind: CodeActionKind::QuickFix,
                edits: vec![(file, edit_range, insert_text)],
                is_preferred: true,
                diagnostic_code: Some(codes::INSTANCE_OUTPUT_UNCONNECTED.to_owned()),
            });
            return;
        }
    }

    // Insert a new `#[allow(unconnected(...))]` directly above the instance (or inline if on the
    // same line as an opening brace).
    let Some(insert_offset) = first_non_trivia_offset(instance.syntax()) else {
        return;
    };
    let insert_pos = usize::from(insert_offset);
    let line_start = crate::code_actions::line_start_offset(text, insert_pos);
    let only_ws_before = text
        .get(line_start..insert_pos)
        .is_some_and(|prefix| prefix.bytes().all(|b| matches!(b, b' ' | b'\t')));
    let indent = line_indent(text, insert_pos);
    let ports_joined = unused_ports.join(", ");
    let attr_text = if only_ws_before {
        format!("#[allow(unconnected({ports_joined}))]\n{indent}")
    } else {
        format!("#[allow(unconnected({ports_joined}))] ")
    };
    actions.push(WorkspaceCodeAction {
        title: format!("Add #[allow(unconnected({ports_joined}))]"),
        kind: CodeActionKind::QuickFix,
        edits: vec![(file, TextRange::empty(insert_offset), attr_text)],
        is_preferred: true,
        diagnostic_code: Some(codes::INSTANCE_OUTPUT_UNCONNECTED.to_owned()),
    });

    // Also offer a secondary catch-all `#[allow(unconnected)]`.
    let all_attr_text = if only_ws_before {
        format!("#[allow(unconnected)]\n{indent}")
    } else {
        "#[allow(unconnected)] ".to_owned()
    };
    actions.push(WorkspaceCodeAction {
        title: "Allow all unused outputs with #[allow(unconnected)]".to_owned(),
        kind: CodeActionKind::QuickFix,
        edits: vec![(file, TextRange::empty(insert_offset), all_attr_text)],
        is_preferred: false,
        diagnostic_code: Some(codes::INSTANCE_OUTPUT_UNCONNECTED.to_owned()),
    });
}

fn find_existing_allow_unconnected_call(
    instance: &ast::ModuleInst,
) -> Option<(ast::CallExpr, HashSet<String>)> {
    for attr in instance.attributes() {
        if attr.name().is_none_or(|n| n.text() != "allow") {
            continue;
        }
        for arg in attr.args() {
            if let Some(ast::Expr::Call(call)) = arg.value()
                && call.name().is_some_and(|n| n.text() == "unconnected")
            {
                let mut existing = HashSet::new();
                for port_arg in call.args() {
                    if let ast::Expr::Signal(sig) = port_arg
                        && let Some(name) = sig.name()
                    {
                        existing.insert(name.text());
                    }
                }
                return Some((call, existing));
            }
        }
    }
    None
}

fn collect_inst_cons_diagnostic_actions(
    file: FileId,
    text: &str,
    inst_cons: &ast::InstCons,
    valid_params: &[String],
    valid_ports: &[String],
    diagnostics: &[Diagnostic],
    actions: &mut Vec<WorkspaceCodeAction>,
) {
    let cons_range = inst_cons.syntax().text_range();
    for diag in diagnostics {
        if !ranges_intersect(cons_range, diag.range) {
            continue;
        }
        let Some(conn) = inst_cons
            .connections()
            .find(|c| ranges_intersect(c.syntax().text_range(), diag.range))
        else {
            continue;
        };
        let (is_param, name_node, has_parens) = match &conn {
            ast::Connection::Param(p) => (true, p.name(), p.has_parens()),
            ast::Connection::Sig(s) => (false, s.name(), s.has_parens()),
        };
        let prefix = if is_param { "#" } else { "." };

        match diag.code {
            codes::UNKNOWN_PARAMETER
            | codes::UNKNOWN_PORT
            | codes::UNKNOWN_DFF_CONNECTION
            | codes::UNKNOWN_DFF_PARAMETER => {
                let mut had_suggestion = false;
                if let Some(ref name_node) = name_node {
                    let bad_name = name_node.text();
                    let candidates = if is_param { valid_params } else { valid_ports };
                    for (idx, suggestion) in best_name_suggestions(&bad_name, candidates, 2)
                        .into_iter()
                        .enumerate()
                    {
                        had_suggestion = true;
                        actions.push(WorkspaceCodeAction {
                            title: format!("Change '{prefix}{bad_name}' to '{prefix}{suggestion}'"),
                            kind: CodeActionKind::QuickFix,
                            edits: vec![(file, name_node.syntax().text_range(), suggestion)],
                            is_preferred: idx == 0,
                            diagnostic_code: Some(diag.code.to_owned()),
                        });
                    }
                }
                if let Some((edit_range, replacement)) =
                    remove_connection_edit(text, inst_cons, conn.syntax())
                {
                    let display = name_node
                        .as_ref()
                        .map(|n| format!("{prefix}{}", n.text()))
                        .unwrap_or_else(|| "connection".to_owned());
                    actions.push(WorkspaceCodeAction {
                        title: format!("Remove unknown connection '{display}'"),
                        kind: CodeActionKind::QuickFix,
                        edits: vec![(file, edit_range, replacement)],
                        is_preferred: !had_suggestion,
                        diagnostic_code: Some(diag.code.to_owned()),
                    });
                }
            }
            codes::DUPLICATE_CONNECTION | codes::DUPLICATE_BODY_NAME => {
                if let Some((edit_range, replacement)) =
                    remove_connection_edit(text, inst_cons, conn.syntax())
                {
                    let display = name_node
                        .as_ref()
                        .map(|n| format!("{prefix}{}", n.text()))
                        .unwrap_or_else(|| "connection".to_owned());
                    actions.push(WorkspaceCodeAction {
                        title: format!("Remove duplicate connection '{display}'"),
                        kind: CodeActionKind::QuickFix,
                        edits: vec![(file, edit_range, replacement)],
                        is_preferred: true,
                        diagnostic_code: Some(diag.code.to_owned()),
                    });
                }
            }
            codes::MISSING_CONNECTION_VALUE if has_parens => {
                // Offer removing empty `()` to use shorthand connection `.clk` / `#PARAM`.
                if let Some(ref name_node) = name_node {
                    let name_text = name_node.text();
                    let parens_range = TextRange::new(
                        name_node.syntax().text_range().end(),
                        conn.syntax().text_range().end(),
                    );
                    actions.push(WorkspaceCodeAction {
                        title: format!("Use shorthand connection '{prefix}{name_text}'"),
                        kind: CodeActionKind::QuickFix,
                        edits: vec![(file, parens_range, String::new())],
                        is_preferred: true,
                        diagnostic_code: Some(diag.code.to_owned()),
                    });
                }
            }
            _ => {}
        }
    }
}

fn collect_deprecated_width_action(
    file: FileId,
    root: &ast::SourceFile,
    query_range: TextRange,
    diag: &Diagnostic,
    actions: &mut Vec<WorkspaceCodeAction>,
) {
    let Some(call) = root
        .syntax()
        .descendants()
        .filter_map(ast::FunctionCall::cast)
        .filter(|call| {
            call.function_id().is_some_and(|t| t.text() == "$width")
                && ranges_intersect(call.syntax().text_range(), diag.range)
                && ranges_intersect(call.syntax().text_range(), query_range)
        })
        .min_by_key(|call| call.syntax().text_range().len())
    else {
        return;
    };
    let args: Vec<ast::Expr> = call.args().collect();
    if args.len() != 2 {
        return;
    }
    let dim_text = args[1].syntax().text().to_string();
    let Ok(dim) = dim_text.trim().replace('_', "").parse::<usize>() else {
        return;
    };
    if dim > 16 {
        return;
    }
    let base_raw = args[0].syntax().text().to_string();
    let base_trimmed = base_raw.trim();
    let base_expr = if dim > 0
        && !matches!(
            args[0],
            ast::Expr::Signal(_)
                | ast::Expr::Group(_)
                | ast::Expr::Literal(_)
                | ast::Expr::FunctionCall(_)
                | ast::Expr::Call(_)
        ) {
        format!("({base_trimmed})")
    } else {
        base_trimmed.to_owned()
    };
    let selectors = "[0]".repeat(dim);
    let replacement = format!("$width({base_expr}{selectors})");
    actions.push(WorkspaceCodeAction {
        title: format!("Replace with '{replacement}'"),
        kind: CodeActionKind::QuickFix,
        edits: vec![(file, call.syntax().text_range(), replacement)],
        is_preferred: true,
        diagnostic_code: Some(diag.code.to_owned()),
    });
}

fn collect_swapped_slice_action(
    file: FileId,
    _text: &str,
    root: &ast::SourceFile,
    diag: &Diagnostic,
    actions: &mut Vec<WorkspaceCodeAction>,
) {
    if !diag.message.contains("upper bound") {
        return;
    }
    let selectors: Vec<ast::BitSelectorConst> = root
        .syntax()
        .descendants()
        .filter_map(ast::BitSelectorConst::cast)
        .filter(|sel| ranges_intersect(sel.syntax().text_range(), diag.range))
        .collect();
    let Some(selector) = selectors
        .iter()
        .find(|sel| sel.syntax().text_range() == diag.range)
        .or_else(|| {
            selectors
                .iter()
                .min_by_key(|sel| sel.syntax().text_range().len())
        })
        .cloned()
    else {
        return;
    };
    let exprs: Vec<ast::Expr> = selector.exprs().collect();
    if exprs.len() != 2 {
        return;
    }
    let first = exprs[0].syntax().text().to_string().trim().to_owned();
    let second = exprs[1].syntax().text().to_string().trim().to_owned();
    let replacement = format!("[{second}:{first}]");
    actions.push(WorkspaceCodeAction {
        title: format!("Swap slice bounds to '{replacement}'"),
        kind: CodeActionKind::QuickFix,
        edits: vec![(file, selector.syntax().text_range(), replacement)],
        is_preferred: true,
        diagnostic_code: Some(diag.code.to_owned()),
    });
}

fn collect_invalid_attribute_actions(
    file: FileId,
    text: &str,
    root: &ast::SourceFile,
    diag: &Diagnostic,
    actions: &mut Vec<WorkspaceCodeAction>,
) {
    let Some(attr) = root
        .syntax()
        .descendants()
        .filter_map(ast::Attribute::cast)
        .find(|attr| ranges_intersect(attr.syntax().text_range(), diag.range))
    else {
        return;
    };
    let attr_name = attr
        .name()
        .map(|n| n.text())
        .unwrap_or_else(|| "attribute".to_owned());

    // Case 1: Invalid/unknown port inside `#[allow(unconnected(a, bad, b))]`.
    if attr_name == "allow" {
        for arg in attr.args() {
            if let Some(ast::Expr::Call(call)) = arg.value()
                && call.name().is_some_and(|n| n.text() == "unconnected")
            {
                let port_args: Vec<ast::Expr> = call.args().collect();
                if let Some(idx) = port_args
                    .iter()
                    .position(|p| ranges_intersect(p.syntax().text_range(), diag.range))
                {
                    let bad_port = port_args[idx].syntax().text().to_string().trim().to_owned();
                    if port_args.len() == 1 {
                        actions.push(WorkspaceCodeAction {
                            title: format!("Remove attribute '#[allow(unconnected({bad_port}))]'"),
                            kind: CodeActionKind::QuickFix,
                            edits: vec![(
                                file,
                                removal_range(text, attr.syntax().text_range()),
                                String::new(),
                            )],
                            is_preferred: true,
                            diagnostic_code: Some(diag.code.to_owned()),
                        });
                        return;
                    } else if let Some((edit_range, replacement)) =
                        remove_call_arg_edit(text, &call, idx)
                    {
                        actions.push(WorkspaceCodeAction {
                            title: format!("Remove '{bad_port}' from #[allow(unconnected(...))]"),
                            kind: CodeActionKind::QuickFix,
                            edits: vec![(file, edit_range, replacement)],
                            is_preferred: true,
                            diagnostic_code: Some(diag.code.to_owned()),
                        });
                        return;
                    }
                }
            }
        }
    }

    // Case 2: Attribute does not take arguments (`#[async_reg(...)]` / `#[backpressure(...)]`).
    if diag.message.contains("does not take arguments") && attr.has_args() {
        actions.push(WorkspaceCodeAction {
            title: format!("Change to '#[{attr_name}]'"),
            kind: CodeActionKind::QuickFix,
            edits: vec![(file, attr.syntax().text_range(), format!("#[{attr_name}]"))],
            is_preferred: true,
            diagnostic_code: Some(diag.code.to_owned()),
        });
    }

    // General fallback: remove the invalid/unknown attribute.
    actions.push(WorkspaceCodeAction {
        title: format!("Remove attribute '#[{attr_name}]'"),
        kind: CodeActionKind::QuickFix,
        edits: vec![(
            file,
            removal_range(text, attr.syntax().text_range()),
            String::new(),
        )],
        is_preferred: false,
        diagnostic_code: Some(diag.code.to_owned()),
    });
}

fn collect_duplicate_case_action(
    file: FileId,
    text: &str,
    root: &ast::SourceFile,
    diag: &Diagnostic,
    actions: &mut Vec<WorkspaceCodeAction>,
) {
    let Some(elem) = root
        .syntax()
        .descendants()
        .filter_map(ast::CaseElem::cast)
        .filter(|elem| ranges_intersect(elem.syntax().text_range(), diag.range))
        .min_by_key(|elem| elem.syntax().text_range().len())
    else {
        return;
    };
    let title = if elem.is_default() {
        "Remove duplicate 'default:' branch".to_owned()
    } else {
        "Remove duplicate case branch".to_owned()
    };
    actions.push(WorkspaceCodeAction {
        title,
        kind: CodeActionKind::QuickFix,
        edits: vec![(
            file,
            removal_range(text, elem.syntax().text_range()),
            String::new(),
        )],
        is_preferred: false,
        diagnostic_code: Some(diag.code.to_owned()),
    });
}

fn collect_unknown_struct_member_actions(
    file: FileId,
    root: &ast::SourceFile,
    diag: &Diagnostic,
    actions: &mut Vec<WorkspaceCodeAction>,
) {
    // Diagnostic message includes "Available members: a, b, c."
    let Some((_, rest)) = diag.message.split_once("Available members: ") else {
        return;
    };
    let available: Vec<String> = rest
        .trim_end_matches('.')
        .split(", ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if available.is_empty() {
        return;
    }
    let Some(bad_member) = extract_single_quoted(&diag.message) else {
        return;
    };
    let Some(signal) = find_signal_for_range(root, diag.range) else {
        return;
    };
    let Some(name_node) = signal
        .names()
        .skip(1)
        .find(|n| n.text() == bad_member && ranges_intersect(n.syntax().text_range(), diag.range))
        .or_else(|| {
            signal
                .names()
                .skip(1)
                .filter(|n| n.text() == bad_member)
                .last()
        })
    else {
        return;
    };
    for (idx, suggestion) in best_name_suggestions(&bad_member, &available, 2)
        .into_iter()
        .enumerate()
    {
        actions.push(WorkspaceCodeAction {
            title: format!("Replace '.{bad_member}' with '.{suggestion}'"),
            kind: CodeActionKind::QuickFix,
            edits: vec![(file, name_node.syntax().text_range(), suggestion)],
            is_preferred: idx == 0,
            diagnostic_code: Some(diag.code.to_owned()),
        });
    }
}

fn collect_missing_dff_suffix_action(
    file: FileId,
    root: &ast::SourceFile,
    diag: &Diagnostic,
    actions: &mut Vec<WorkspaceCodeAction>,
) {
    let suffix = if diag.message.contains("to write to the DFF") {
        "d"
    } else {
        "q"
    };

    // Shorthand connection on an instance or DFF, e.g. `.count` -> `.count(count.q)` / `.count(count.d)`.
    if diag.message.contains("Connect '.") {
        let sig_cons: Vec<ast::SigCon> = root
            .syntax()
            .descendants()
            .filter_map(ast::SigCon::cast)
            .filter(|con| ranges_intersect(con.syntax().text_range(), diag.range))
            .collect();
        let Some(sig_con) = sig_cons
            .iter()
            .find(|con| con.syntax().text_range() == diag.range)
            .or_else(|| {
                sig_cons.iter().find(|con| {
                    con.syntax().text_range().end() == diag.range.end()
                        && con.syntax().text_range().start() <= diag.range.start()
                })
            })
            .or_else(|| {
                sig_cons
                    .iter()
                    .min_by_key(|con| con.syntax().text_range().len())
            })
            .cloned()
        else {
            return;
        };
        if sig_con.value().is_some() {
            return;
        }
        let Some(name) = sig_con.name() else {
            return;
        };
        let port_name = name.text();
        actions.push(WorkspaceCodeAction {
            title: format!("Connect '.{port_name}({port_name}.{suffix})'"),
            kind: CodeActionKind::QuickFix,
            edits: vec![(
                file,
                TextRange::empty(name.syntax().text_range().end()),
                format!("({port_name}.{suffix})"),
            )],
            is_preferred: true,
            diagnostic_code: Some(diag.code.to_owned()),
        });
        return;
    }

    // Signal expression or assignment target, e.g. `count`, `count[3:0]`, `pkt.field`, `arr[idx]`.
    // Prefer an exact `diag.range` match so nested signals like `arr[count]` target the right node.
    let signals: Vec<ast::Signal> = root
        .syntax()
        .descendants()
        .filter_map(ast::Signal::cast)
        .filter(|sig| ranges_intersect(sig.syntax().text_range(), diag.range))
        .collect();
    let Some(signal) = signals
        .iter()
        .find(|sig| sig.syntax().text_range() == diag.range)
        .or_else(|| {
            signals.iter().find(|sig| {
                sig.syntax().text_range().end() == diag.range.end()
                    && sig.syntax().text_range().start() <= diag.range.start()
            })
        })
        .or_else(|| {
            signals
                .iter()
                .min_by_key(|sig| sig.syntax().text_range().len())
        })
        .cloned()
    else {
        return;
    };
    let Some(first_name) = signal.name() else {
        return;
    };
    let dff_name = first_name.text();
    actions.push(WorkspaceCodeAction {
        title: format!("Add '.{suffix}' suffix to '{dff_name}'"),
        kind: CodeActionKind::QuickFix,
        edits: vec![(
            file,
            TextRange::empty(first_name.syntax().text_range().end()),
            format!(".{suffix}"),
        )],
        is_preferred: true,
        diagnostic_code: Some(diag.code.to_owned()),
    });
}

fn find_signal_for_range(root: &ast::SourceFile, range: TextRange) -> Option<ast::Signal> {
    root.syntax()
        .descendants()
        .filter_map(ast::Signal::cast)
        .filter(|sig| ranges_intersect(sig.syntax().text_range(), range))
        .min_by_key(|sig| sig.syntax().text_range().len())
}

fn inherited_param_connections(node: &SyntaxNode) -> HashSet<String> {
    let mut connected = HashSet::new();
    for ancestor in node.ancestors().skip(1) {
        if let Some(assign_block) = ast::AssignBlock::cast(ancestor)
            && let Some(con_list) = assign_block.con_list()
        {
            for connection in con_list.connections() {
                if let ast::Connection::Param(param_con) = connection
                    && let Some(name) = param_con.name()
                {
                    connected.insert(name.text());
                }
            }
        }
    }
    connected
}

fn suggest_param_value(constraint: Option<&str>) -> String {
    if let Some(constraint) = constraint
        && (constraint.contains("> 0") || constraint.contains(">= 1"))
    {
        return "1".to_owned();
    }
    "0".to_owned()
}

fn first_non_trivia_offset(node: &SyntaxNode) -> Option<TextSize> {
    node.descendants_with_tokens()
        .filter_map(|e| e.into_token())
        .find(|t| !t.kind().is_trivia() && t.kind() != SyntaxKind::NEWLINE)
        .map(|t| t.text_range().start())
}

fn remove_connection_edit(
    text: &str,
    inst_cons: &ast::InstCons,
    target: &SyntaxNode,
) -> Option<(TextRange, String)> {
    let target_range = target.text_range();
    let bytes = text.as_bytes();

    // Check for a comma immediately following this connection inside `inst_cons`.
    let trailing_comma = inst_cons
        .syntax()
        .children_with_tokens()
        .filter_map(|e| e.into_token())
        .find(|t| {
            t.kind() == SyntaxKind::COMMA
                && t.text_range().start() >= target_range.end()
                && !inst_cons.connections().any(|other| {
                    other.syntax().text_range().start() >= target_range.end()
                        && other.syntax().text_range().end() <= t.text_range().start()
                })
        });
    if let Some(comma) = trailing_comma {
        let mut start = usize::from(target_range.start());
        let mut end = usize::from(comma.text_range().end());
        // Eat horizontal spaces after comma.
        while end < bytes.len() && matches!(bytes[end], b' ' | b'\t') {
            end += 1;
        }
        // If this was on its own line in a multiline list, also eat leading indent and newline.
        let line_start = crate::code_actions::line_start_offset(text, start);
        let only_ws_before = bytes[line_start..start]
            .iter()
            .all(|b| matches!(b, b' ' | b'\t'));
        if only_ws_before && end < bytes.len() && bytes[end] == b'\r' {
            end += 1;
        }
        if only_ws_before && end < bytes.len() && bytes[end] == b'\n' {
            start = line_start;
            end += 1;
        }
        return Some((
            TextRange::new(
                TextSize::from(u32::try_from(start).ok()?),
                TextSize::from(u32::try_from(end).ok()?),
            ),
            String::new(),
        ));
    }

    // Check for a comma immediately preceding this connection inside `inst_cons`.
    let leading_comma = inst_cons
        .syntax()
        .children_with_tokens()
        .filter_map(|e| e.into_token())
        .filter(|t| t.kind() == SyntaxKind::COMMA && t.text_range().end() <= target_range.start())
        .last();
    if let Some(comma) = leading_comma {
        let start = usize::from(comma.text_range().start());
        let end = usize::from(target_range.end());
        return Some((
            TextRange::new(
                TextSize::from(u32::try_from(start).ok()?),
                TextSize::from(u32::try_from(end).ok()?),
            ),
            String::new(),
        ));
    }

    // Only connection inside `(...)`: remove just this connection.
    Some((target_range, String::new()))
}

fn remove_call_arg_edit(
    text: &str,
    call: &ast::CallExpr,
    arg_index: usize,
) -> Option<(TextRange, String)> {
    let args: Vec<ast::Expr> = call.args().collect();
    let target = args.get(arg_index)?;
    let target_range = target.syntax().text_range();
    let bytes = text.as_bytes();

    if arg_index + 1 < args.len() {
        let next_start = usize::from(args[arg_index + 1].syntax().text_range().start());
        return Some((
            TextRange::new(
                target_range.start(),
                TextSize::from(u32::try_from(next_start).ok()?),
            ),
            String::new(),
        ));
    }
    if arg_index > 0 {
        let prev_end = usize::from(args[arg_index - 1].syntax().text_range().end());
        let end = usize::from(target_range.end()).min(bytes.len());
        return Some((
            TextRange::new(
                TextSize::from(u32::try_from(prev_end).ok()?),
                TextSize::from(u32::try_from(end).ok()?),
            ),
            String::new(),
        ));
    }
    Some((target_range, String::new()))
}

fn insert_struct_const_members_edit(
    struct_const: &ast::StructConst,
    entries: &[String],
) -> Option<(TextRange, String)> {
    if entries.is_empty() {
        return None;
    }
    let mut l_end = None;
    let mut r_start = None;
    for token in struct_const
        .syntax()
        .children_with_tokens()
        .filter_map(|e| e.into_token())
    {
        match token.kind() {
            SyntaxKind::L_PAREN if l_end.is_none() => {
                l_end = Some(usize::from(token.text_range().end()));
            }
            SyntaxKind::R_PAREN => {
                r_start = Some(usize::from(token.text_range().start()));
            }
            _ => {}
        }
    }
    let l_end = l_end?;
    let r_start = r_start?;
    let existing: Vec<ast::StructMemberConst> = struct_const.members().collect();
    if existing.is_empty() {
        return Some((
            TextRange::new(
                TextSize::from(u32::try_from(l_end).ok()?),
                TextSize::from(u32::try_from(r_start).ok()?),
            ),
            entries.join(", "),
        ));
    }
    let last_end = existing.last()?.syntax().text_range().end();
    let r_start_size = TextSize::from(u32::try_from(r_start).ok()?);
    let trailing_comma_end = struct_const
        .syntax()
        .children_with_tokens()
        .filter_map(|e| e.into_token())
        .find(|t| {
            t.kind() == SyntaxKind::COMMA
                && t.text_range().start() >= last_end
                && t.text_range().end() <= r_start_size
        })
        .map(|t| t.text_range().end());
    let (insert_at, prefix) = match trailing_comma_end {
        Some(comma_end) => (comma_end, " "),
        None => (last_end, ", "),
    };
    Some((
        TextRange::empty(insert_at),
        format!("{prefix}{}", entries.join(", ")),
    ))
}

fn collect_all_module_identifiers(
    param_list: Option<ast::ParamList>,
    port_list: Option<ast::PortList>,
    body: Option<&SyntaxNode>,
) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(params) = param_list {
        for p in params.params() {
            if let Some(n) = p.name() {
                names.push(n.text());
            }
        }
    }
    if let Some(ports) = port_list {
        for p in ports.ports() {
            if let Some(n) = p.name() {
                names.push(n.text());
            }
        }
    }
    if let Some(body) = body {
        for node in body.descendants() {
            if let Some(s) = ast::SigDec::cast(node.clone())
                && let Some(n) = s.name()
            {
                names.push(n.text());
            } else if let Some(v) = ast::VarDec::cast(node.clone())
                && let Some(n) = v.name()
            {
                names.push(n.text());
            } else if let Some(m) = ast::MemDec::cast(node.clone())
                && let Some(n) = m.name()
            {
                names.push(n.text());
            } else if let Some(d) = ast::DffDec::cast(node.clone())
                && let Some(n) = d.name()
            {
                names.push(n.text());
            } else if let Some(c) = ast::ConstDec::cast(node.clone())
                && let Some(n) = c.name()
            {
                names.push(n.text());
            } else if let Some(i) = ast::ModuleInst::cast(node.clone())
                && let Some(n) = i.name()
            {
                names.push(n.text());
            } else if let Some(e) = ast::EnumDec::cast(node)
                && let Some(n) = e.name()
            {
                names.push(n.text());
            }
        }
    }
    names
}

fn split_identifier_words(name: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = name.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        if ch == '_' {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            continue;
        }
        let is_boundary = !current.is_empty()
            && ch.is_ascii_uppercase()
            && (chars
                .get(i.wrapping_sub(1))
                .is_some_and(|prev| prev.is_ascii_lowercase() || prev.is_ascii_digit())
                || chars
                    .get(i + 1)
                    .is_some_and(|next| next.is_ascii_lowercase()));
        if is_boundary {
            words.push(std::mem::take(&mut current));
        }
        current.push(ch);
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn to_screaming_snake_case(name: &str) -> String {
    let words = split_identifier_words(name);
    let mut out: String = words
        .into_iter()
        .map(|w| w.to_ascii_uppercase())
        .collect::<Vec<_>>()
        .join("_");
    if out.chars().next().is_some_and(|c| !c.is_ascii_uppercase()) {
        out.insert(0, 'C');
    }
    out
}

fn to_snake_case(name: &str) -> String {
    let words = split_identifier_words(name);
    let mut out: String = words
        .into_iter()
        .map(|w| w.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("_");
    if out.chars().next().is_some_and(|c| !c.is_ascii_lowercase()) {
        out.insert(0, 's');
    }
    out
}

fn to_pascal_case(name: &str) -> String {
    let words = split_identifier_words(name);
    let mut out = String::new();
    for word in words {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            for ch in chars {
                out.push(ch.to_ascii_lowercase());
            }
        }
    }
    if out.chars().next().is_some_and(|c| !c.is_ascii_uppercase()) {
        out.insert(0, 'T');
    }
    if !out.chars().any(|c| c.is_ascii_lowercase()) {
        out.push('t');
    }
    out
}
