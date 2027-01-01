use std::collections::HashSet;

use alchitry_diagnostics::{Diagnostic, FileId, Origin};
use lucid_analysis::{ModuleRef, default_env, module_interface, project_index};
use sv_adapter::{
    SvDeclRemovalKind, SvInstanceEditInfo, extract_sv_code_action_facts,
    sv_always_comb_replacement_range, sv_attribute_anchor_offset,
};
use text_size::{TextRange, TextSize};

use crate::{
    CodeActionKind, Workspace, WorkspaceCodeAction,
    code_actions::{
        best_name_suggestions, extract_single_quoted, line_indent, line_start_offset,
        ranges_intersect, removal_range,
    },
};

impl Workspace {
    pub(crate) fn sv_code_actions(
        &mut self,
        file: FileId,
        text: &str,
        query_range: TextRange,
        diagnostics: &[Diagnostic],
    ) -> Vec<WorkspaceCodeAction> {
        let Some(file_path) = self.file(file).map(|f| f.path.clone()) else {
            return Vec::new();
        };
        let facts = extract_sv_code_action_facts(&file_path, text);
        let mut actions = Vec::new();

        // 1. Expose every `astli-lint` auto-fix stored in `SvAnalysis` intersecting `query_range`.
        for fix in self.sv_diagnostic_fixes() {
            if fix.file != file || !ranges_intersect(fix.range, query_range) || fix.edits.is_empty()
            {
                continue;
            }
            actions.push(WorkspaceCodeAction {
                title: fix.message,
                kind: CodeActionKind::QuickFix,
                edits: fix
                    .edits
                    .into_iter()
                    .map(|edit| (edit.file, edit.range, edit.replacement))
                    .collect(),
                is_preferred: true,
                diagnostic_code: Some(fix.code.to_owned()),
            });
        }

        // 2. Missing / unconnected port quick fixes on instantiations intersecting `query_range`.
        for inst in &facts.instances {
            if !ranges_intersect(inst.range, query_range)
                || inst.has_wildcard
                || inst.has_positional
            {
                continue;
            }
            let target_ports = self.sv_target_port_names(&inst.module_name);
            if target_ports.is_empty() {
                continue;
            }
            let connected: HashSet<&str> =
                inst.connected_ports.iter().map(String::as_str).collect();
            let missing: Vec<String> = target_ports
                .into_iter()
                .filter(|port| !connected.contains(port.as_str()))
                .collect();
            if missing.is_empty() {
                continue;
            }
            let port_diag = diagnostics.iter().find(|d| {
                matches!(d.code, "port-not-connected" | "unconnected-input")
                    && ranges_intersect(d.range, inst.range)
            });
            let diag_code = port_diag.map(|d| d.code.to_owned());

            // Offer individual fix for a specifically diagnosed missing port, plus a combined fix.
            if let Some(diag) = port_diag
                && let Some(port_name) = extract_quoted_name(&diag.message)
                && missing.iter().any(|p| p == &port_name)
                && let Some(edit) =
                    insert_sv_ports_edit(text, inst, std::slice::from_ref(&port_name))
            {
                actions.push(WorkspaceCodeAction {
                    title: format!("Connect missing port `.{port_name}()`"),
                    kind: CodeActionKind::QuickFix,
                    edits: vec![(file, edit.0, edit.1)],
                    is_preferred: missing.len() == 1,
                    diagnostic_code: Some(diag.code.to_owned()),
                });
            }

            if let Some(edit) = insert_sv_ports_edit(text, inst, &missing) {
                let title = if missing.len() == 1 {
                    format!("Connect missing port `.{}()`", missing[0])
                } else {
                    format!("Connect all {} missing ports", missing.len())
                };
                actions.push(WorkspaceCodeAction {
                    title,
                    kind: if port_diag.is_some() {
                        CodeActionKind::QuickFix
                    } else {
                        CodeActionKind::Refactor
                    },
                    edits: vec![(file, edit.0, edit.1)],
                    is_preferred: port_diag.is_some() && missing.len() > 1,
                    diagnostic_code: diag_code,
                });
            }
        }

        // 3. Diagnostic-driven SV quick fixes.
        for diag in diagnostics {
            if !ranges_intersect(diag.range, query_range) {
                continue;
            }
            let span_text = slice_range(text, diag.range).unwrap_or_default().trim();

            match diag.code {
                "unknown-definition" => {
                    let bad_name = if !span_text.is_empty() {
                        span_text.to_owned()
                    } else if let Some(q) = extract_quoted_name(&diag.message) {
                        q
                    } else {
                        continue;
                    };
                    let candidates = self.all_sv_and_lucid_module_names();
                    for (idx, suggestion) in best_name_suggestions(&bad_name, &candidates, 3)
                        .into_iter()
                        .enumerate()
                    {
                        actions.push(WorkspaceCodeAction {
                            title: format!("Replace with `{suggestion}`"),
                            kind: CodeActionKind::QuickFix,
                            edits: vec![(file, diag.range, suggestion)],
                            is_preferred: idx == 0,
                            diagnostic_code: Some(diag.code.to_owned()),
                        });
                    }
                }
                "unknown-port" => {
                    let Some(inst) = facts
                        .instances
                        .iter()
                        .find(|inst| ranges_intersect(inst.range, diag.range))
                    else {
                        continue;
                    };
                    let bad_name = if !span_text.is_empty() {
                        span_text.trim_start_matches('.').to_owned()
                    } else if let Some(q) = extract_quoted_name(&diag.message) {
                        q
                    } else {
                        continue;
                    };
                    let edit_range = trim_leading_dot_range(text, diag.range);
                    let candidates = self.sv_target_port_names(&inst.module_name);
                    for (idx, suggestion) in best_name_suggestions(&bad_name, &candidates, 3)
                        .into_iter()
                        .enumerate()
                    {
                        actions.push(WorkspaceCodeAction {
                            title: format!("Replace with port `{suggestion}`"),
                            kind: CodeActionKind::QuickFix,
                            edits: vec![(file, edit_range, suggestion)],
                            is_preferred: idx == 0,
                            diagnostic_code: Some(diag.code.to_owned()),
                        });
                    }
                }
                "unknown-parameter" => {
                    let Some(inst) = facts
                        .instances
                        .iter()
                        .find(|inst| ranges_intersect(inst.range, diag.range))
                    else {
                        continue;
                    };
                    let bad_name = if !span_text.is_empty() {
                        span_text.trim_start_matches('.').to_owned()
                    } else if let Some(q) = extract_quoted_name(&diag.message) {
                        q
                    } else {
                        continue;
                    };
                    let edit_range = trim_leading_dot_range(text, diag.range);
                    let candidates = self.sv_target_param_names(&inst.module_name);
                    for (idx, suggestion) in best_name_suggestions(&bad_name, &candidates, 3)
                        .into_iter()
                        .enumerate()
                    {
                        actions.push(WorkspaceCodeAction {
                            title: format!("Replace with parameter `{suggestion}`"),
                            kind: CodeActionKind::QuickFix,
                            edits: vec![(file, edit_range, suggestion)],
                            is_preferred: idx == 0,
                            diagnostic_code: Some(diag.code.to_owned()),
                        });
                    }
                }
                "undeclared-name" | "implicit-net" => {
                    let bad_name = if is_sv_ident(span_text) {
                        span_text.to_owned()
                    } else if let Some(q) = extract_quoted_name(&diag.message)
                        && is_sv_ident(&q)
                    {
                        q
                    } else {
                        continue;
                    };
                    if let Some(module_scope) = facts
                        .modules
                        .iter()
                        .find(|m| ranges_intersect(m.range, diag.range))
                    {
                        // Typo suggestions against in-scope signals/ports/params.
                        if diag.code == "undeclared-name" {
                            for (idx, suggestion) in
                                best_name_suggestions(&bad_name, &module_scope.local_names, 3)
                                    .into_iter()
                                    .enumerate()
                            {
                                actions.push(WorkspaceCodeAction {
                                    title: format!("Replace with `{suggestion}`"),
                                    kind: CodeActionKind::QuickFix,
                                    edits: vec![(file, diag.range, suggestion)],
                                    is_preferred: idx == 0,
                                    diagnostic_code: Some(diag.code.to_owned()),
                                });
                            }
                        }
                        // Declare `logic <name>;` inside the enclosing module.
                        let insert_pos = TextSize::from(
                            module_scope.decl_insert_offset.min(u32::MAX as usize) as u32,
                        );
                        let replacement = if module_scope.inline_decl {
                            format!(" logic {bad_name};")
                        } else {
                            let indent = module_body_indent(text, module_scope.range);
                            format!("{indent}logic {bad_name};\n")
                        };
                        actions.push(WorkspaceCodeAction {
                            title: format!("Declare `logic {bad_name};`"),
                            kind: CodeActionKind::QuickFix,
                            edits: vec![(file, TextRange::empty(insert_pos), replacement)],
                            is_preferred: diag.code == "implicit-net",
                            diagnostic_code: Some(diag.code.to_owned()),
                        });
                    }
                }
                "case-incomplete" | "case-missing-default" | "inferred-latch" => {
                    if let Some(case_info) = facts
                        .cases
                        .iter()
                        .filter(|c| !c.has_default && ranges_intersect(c.range, diag.range))
                        .min_by_key(|c| c.range.len())
                    {
                        let endcase_line_start = line_start_offset(text, case_info.endcase_offset);
                        let shares_line_with_code = text
                            .get(endcase_line_start..case_info.endcase_offset)
                            .is_some_and(|before| !before.trim().is_empty());
                        let (insert_at, replacement) = if shares_line_with_code {
                            let needs_leading_space = text
                                .get(..case_info.endcase_offset)
                                .and_then(|s| s.chars().next_back())
                                .is_some_and(|c| !c.is_whitespace());
                            let prefix = if needs_leading_space { " " } else { "" };
                            (
                                TextSize::from(
                                    case_info.endcase_offset.min(u32::MAX as usize) as u32
                                ),
                                format!("{prefix}default: ; "),
                            )
                        } else {
                            let case_indent = line_indent(text, case_info.endcase_offset);
                            let branch_indent = format!("{case_indent}  ");
                            (
                                TextSize::from(endcase_line_start.min(u32::MAX as usize) as u32),
                                format!("{branch_indent}default: ;\n"),
                            )
                        };
                        actions.push(WorkspaceCodeAction {
                            title: "Add `default: ;` branch".to_owned(),
                            kind: CodeActionKind::QuickFix,
                            edits: vec![(file, TextRange::empty(insert_at), replacement)],
                            is_preferred: diag.code != "inferred-latch",
                            diagnostic_code: Some(diag.code.to_owned()),
                        });
                    }
                }
                "unused-signal" | "unused-parameter" | "unused-import" | "unused-genvar" => {
                    let expected_kind = match diag.code {
                        "unused-import" => Some(SvDeclRemovalKind::Import),
                        "unused-parameter" => Some(SvDeclRemovalKind::Parameter),
                        "unused-genvar" => Some(SvDeclRemovalKind::Genvar),
                        _ => Some(SvDeclRemovalKind::Signal),
                    };
                    if let Some(removal) = facts.removals.iter().find(|r| {
                        expected_kind.is_none_or(|k| r.kind == k)
                            && (ranges_intersect(r.name_range, diag.range)
                                || (r.kind == SvDeclRemovalKind::Import
                                    && ranges_intersect(r.removal_range, diag.range)))
                    }) {
                        let edit_range = if removal.whole_statement {
                            removal_range(text, removal.removal_range)
                        } else {
                            removal.removal_range
                        };
                        let label = match removal.kind {
                            SvDeclRemovalKind::Signal => {
                                format!("Remove unused signal `{}`", removal.name)
                            }
                            SvDeclRemovalKind::Parameter => {
                                format!("Remove unused parameter `{}`", removal.name)
                            }
                            SvDeclRemovalKind::Import => "Remove unused import".to_owned(),
                            SvDeclRemovalKind::Genvar => {
                                format!("Remove unused genvar `{}`", removal.name)
                            }
                        };
                        actions.push(WorkspaceCodeAction {
                            title: label,
                            kind: CodeActionKind::QuickFix,
                            edits: vec![(file, edit_range, String::new())],
                            is_preferred: false,
                            diagnostic_code: Some(diag.code.to_owned()),
                        });
                    }
                }
                "always-ff-non-blocking" if span_text == "=" => {
                    actions.push(WorkspaceCodeAction {
                        title: "Use non-blocking assignment `<=`".to_owned(),
                        kind: CodeActionKind::QuickFix,
                        edits: vec![(file, diag.range, "<=".to_owned())],
                        is_preferred: true,
                        diagnostic_code: Some(diag.code.to_owned()),
                    });
                }
                "always-comb-blocking" if span_text == "<=" => {
                    actions.push(WorkspaceCodeAction {
                        title: "Use blocking assignment `=`".to_owned(),
                        kind: CodeActionKind::QuickFix,
                        edits: vec![(file, diag.range, "=".to_owned())],
                        is_preferred: true,
                        diagnostic_code: Some(diag.code.to_owned()),
                    });
                }
                "always-comb" => {
                    if let Some(replace_range) =
                        sv_always_comb_replacement_range(&file_path, text, diag.range)
                    {
                        actions.push(WorkspaceCodeAction {
                            title: "Convert to `always_comb`".to_owned(),
                            kind: CodeActionKind::QuickFix,
                            edits: vec![(file, replace_range, "always_comb".to_owned())],
                            is_preferred: true,
                            diagnostic_code: Some(diag.code.to_owned()),
                        });
                    }
                }
                "always-ff" if span_text == "always" => {
                    actions.push(WorkspaceCodeAction {
                        title: "Convert to `always_ff`".to_owned(),
                        kind: CodeActionKind::QuickFix,
                        edits: vec![(file, diag.range, "always_ff".to_owned())],
                        is_preferred: true,
                        diagnostic_code: Some(diag.code.to_owned()),
                    });
                }
                _ => {}
            }

            // 4. Offer `(* astli_allow = "<rule>" *)` suppression for any suppressible astli lint rule.
            if diag.origin == Origin::SystemVerilog && is_suppressible_astli_lint_rule(diag.code) {
                let anchor = sv_attribute_anchor_offset(&file_path, text, diag.range);
                let line_start = line_start_offset(text, anchor);
                let clamped_anchor = anchor.min(text.len());
                let leading_only_ws = text
                    .get(line_start..clamped_anchor)
                    .is_some_and(|prefix| prefix.bytes().all(|b| b == b' ' || b == b'\t'));
                let (insert_at, replacement) = if leading_only_ws {
                    let indent = line_indent(text, clamped_anchor);
                    (
                        TextSize::from(line_start.min(u32::MAX as usize) as u32),
                        format!("{indent}(* astli_allow = \"{}\" *)\n", diag.code),
                    )
                } else {
                    (
                        TextSize::from(clamped_anchor.min(u32::MAX as usize) as u32),
                        format!("(* astli_allow = \"{}\" *) ", diag.code),
                    )
                };
                actions.push(WorkspaceCodeAction {
                    title: format!("Suppress `{}` with `(* astli_allow *)`", diag.code),
                    kind: CodeActionKind::QuickFix,
                    edits: vec![(file, TextRange::empty(insert_at), replacement)],
                    is_preferred: false,
                    diagnostic_code: Some(diag.code.to_owned()),
                });
            }
        }

        // Deduplicate by identical edits (keeping the first action, e.g. native astli-lint fix)
        // while preserving stable order.
        let mut seen_edits = HashSet::new();
        actions.retain(|action| seen_edits.insert(action.edits.clone()));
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

    fn sv_target_port_names(&self, module_name: &str) -> Vec<String> {
        if let Some(sv_mod) = self
            .sv
            .analysis
            .modules
            .iter()
            .find(|m| m.name == module_name)
        {
            let mut names: Vec<String> = sv_mod.ports.iter().map(|p| p.name.clone()).collect();
            names.extend(sv_mod.interface_ports.iter().map(|p| p.name.clone()));
            return names;
        }
        // Also support SV instantiating Lucid modules (raw or L_-mangled SV name).
        let index = project_index(&self.db, self.project);
        for (lucid_name, module_ref) in &index.modules {
            let ModuleRef::Lucid(module_id) = *module_ref else {
                continue;
            };
            let sv_name = lucid_sv::sv_signal_name(lucid_name);
            if lucid_name == module_name || sv_name == module_name {
                let env = *default_env(&self.db, self.project, module_id);
                let iface = module_interface(&self.db, self.project, *module_ref, env);
                return iface
                    .ports
                    .iter()
                    .map(|p| lucid_sv::sv_signal_name(&p.name))
                    .collect();
            }
        }
        Vec::new()
    }

    fn sv_target_param_names(&self, module_name: &str) -> Vec<String> {
        if let Some(sv_mod) = self
            .sv
            .analysis
            .modules
            .iter()
            .find(|m| m.name == module_name)
        {
            return sv_mod
                .params
                .iter()
                .filter(|p| !p.local)
                .map(|p| p.name.clone())
                .collect();
        }
        let index = project_index(&self.db, self.project);
        for (lucid_name, module_ref) in &index.modules {
            let ModuleRef::Lucid(module_id) = *module_ref else {
                continue;
            };
            let sv_name = lucid_sv::sv_signal_name(lucid_name);
            if lucid_name == module_name || sv_name == module_name {
                let env = *default_env(&self.db, self.project, module_id);
                let iface = module_interface(&self.db, self.project, *module_ref, env);
                return iface
                    .params
                    .iter()
                    .map(|p| lucid_sv::sv_signal_name(&p.name))
                    .collect();
            }
        }
        Vec::new()
    }

    fn all_sv_and_lucid_module_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .sv
            .analysis
            .modules
            .iter()
            .map(|m| m.name.clone())
            .collect();
        let index = project_index(&self.db, self.project);
        for (lucid_name, module_ref) in &index.modules {
            if matches!(module_ref, ModuleRef::Lucid(_)) {
                names.push(lucid_sv::sv_signal_name(lucid_name));
            }
        }
        names.sort();
        names.dedup();
        names
    }
}

fn insert_sv_ports_edit(
    text: &str,
    inst: &SvInstanceEditInfo,
    ports: &[String],
) -> Option<(TextRange, String)> {
    if ports.is_empty() || inst.port_list_open >= inst.port_list_close {
        return None;
    }
    let inside = text.get((inst.port_list_open + 1)..inst.port_list_close)?;
    let trimmed = inside.trim();
    let entries: Vec<String> = ports.iter().map(|p| format!(".{p}()")).collect();

    if inst.is_multiline {
        let inst_indent = line_indent(text, usize::from(inst.range.start()));
        let close_line_start = line_start_offset(text, inst.port_list_close);
        let item_indent = format!("{inst_indent}  ");
        let body = entries
            .iter()
            .map(|e| format!("{item_indent}{e}"))
            .collect::<Vec<_>>()
            .join(",\n");

        let Some(after_last) = inst.last_arg_end else {
            if trimmed.is_empty() {
                let insert_at = TextSize::from((inst.port_list_open + 1) as u32);
                let replace_range =
                    TextRange::new(insert_at, TextSize::from(inst.port_list_close as u32));
                return Some((replace_range, format!("\n{body}\n{inst_indent}")));
            }
            // Port list has comments but no arguments; insert before the closing paren line
            // unless `close_line_start` lands inside a multi-line block comment.
            if close_line_start > inst.port_list_open + 1
                && text
                    .get((inst.port_list_open + 1)..close_line_start)
                    .is_some_and(|prefix| !ends_in_unclosed_block_comment(prefix))
            {
                let insert_at = TextSize::from(close_line_start as u32);
                return Some((TextRange::empty(insert_at), format!("{body}\n")));
            }
            let insert_at = TextSize::from(inst.port_list_close as u32);
            return Some((
                TextRange::empty(insert_at),
                format!("\n{body}\n{inst_indent}"),
            ));
        };

        if after_last < inst.port_list_open + 1 || after_last > inst.port_list_close {
            return None;
        }
        let comma = if inst.has_trailing_comma { "" } else { "," };
        if close_line_start > after_last
            && let Some(trailing) = text.get(after_last..close_line_start)
            && !ends_in_unclosed_block_comment(trailing)
        {
            // Preserve any trailing comment/newline on the last argument's line.
            let replace_range = TextRange::new(
                TextSize::from(after_last as u32),
                TextSize::from(close_line_start as u32),
            );
            return Some((replace_range, format!("{comma}{trailing}{body}\n")));
        }
        // Closing `)` shares a line with the last argument (or closes a multi-line block comment
        // spanning onto its line); move `)` cleanly onto its own indented line after the new ports.
        let between = text.get(after_last..inst.port_list_close)?;
        let trailing_comment = between.trim_end();
        let replace_range = TextRange::new(
            TextSize::from(after_last as u32),
            TextSize::from(inst.port_list_close as u32),
        );
        return Some((
            replace_range,
            format!("{comma}{trailing_comment}\n{body}\n{inst_indent}"),
        ));
    }

    // Single-line port list: `sub u0 (.clk(clk))` -> `sub u0 (.clk(clk), .din())`.
    let Some(after_last) = inst.last_arg_end else {
        if trimmed.is_empty() {
            let range = TextRange::new(
                TextSize::from((inst.port_list_open + 1) as u32),
                TextSize::from(inst.port_list_close as u32),
            );
            return Some((range, entries.join(", ")));
        }
        let needs_space = text
            .get(..inst.port_list_close)
            .and_then(|s| s.chars().next_back())
            .is_some_and(|c| !c.is_whitespace());
        let prefix = if needs_space { " " } else { "" };
        return Some((
            TextRange::empty(TextSize::from(inst.port_list_close as u32)),
            format!("{prefix}{}", entries.join(", ")),
        ));
    };
    if after_last < inst.port_list_open + 1 || after_last > inst.port_list_close {
        return None;
    }
    let sep = if inst.has_trailing_comma { " " } else { ", " };
    Some((
        TextRange::empty(TextSize::from(after_last as u32)),
        format!("{sep}{}", entries.join(", ")),
    ))
}

fn ends_in_unclosed_block_comment(trivia: &str) -> bool {
    let bytes = trivia.as_bytes();
    let mut i = 0;
    let mut in_block = false;
    let mut in_line = false;
    while i < bytes.len() {
        if in_line {
            if bytes[i] == b'\n' {
                in_line = false;
            }
            i += 1;
        } else if in_block {
            if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                in_block = false;
                i += 2;
            } else {
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            in_line = true;
            i += 2;
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            in_block = true;
            i += 2;
        } else {
            i += 1;
        }
    }
    in_block
}

fn module_body_indent(text: &str, module_range: TextRange) -> String {
    let base = line_indent(text, usize::from(module_range.start()));
    format!("{base}  ")
}

fn slice_range(text: &str, range: TextRange) -> Option<&str> {
    let start = usize::from(range.start());
    let end = usize::from(range.end());
    text.get(start..end)
}

fn trim_leading_dot_range(text: &str, range: TextRange) -> TextRange {
    if slice_range(text, range).is_some_and(|s| s.starts_with('.')) {
        TextRange::new(range.start() + TextSize::from(1), range.end())
    } else {
        range
    }
}

fn extract_quoted_name(message: &str) -> Option<String> {
    extract_single_quoted(message).or_else(|| {
        let start = message.find('`')? + 1;
        let end = message[start..].find('`')?;
        Some(message[start..start + end].to_owned())
    })
}

fn is_sv_ident(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$'))
}

fn is_suppressible_astli_lint_rule(code: &str) -> bool {
    matches!(
        code,
        "always-comb-blocking"
            | "always-ff-non-blocking"
            | "duplicate-case-item"
            | "mixed-assignment"
            | "always-comb"
            | "case-incomplete"
            | "case-overlap"
            | "constant-comparison"
            | "explicit-static"
            | "forbid-defparam"
            | "implicit-net"
            | "inferred-latch"
            | "mixed-signedness"
            | "real-conversion"
            | "select-out-of-range"
            | "shadowed-declaration"
            | "shift-overflow"
            | "unconnected-input"
            | "undriven-signal"
            | "unknown-system-name"
            | "unused-genvar"
            | "unused-import"
            | "unused-parameter"
            | "unused-signal"
            | "unused-subroutine"
            | "unused-type"
            | "variable-initializer"
            | "width-expand"
            | "width-trunc"
            | "always-ff"
            | "case-missing-default"
            | "forbid-reg"
            | "forbid-wildcard-connection"
            | "explicit-begin"
            | "one-bit-comparison"
    )
}
