use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use alchitry_diagnostics::{Diagnostic, LineIndex, Origin, Severity};
use alchitry_library::create_project as create_template_project;
use alchitry_project::{
    DesignHierarchy, FileRole, HierarchyModuleOrigin, HierarchyNode, Language, ModuleDeclaration,
    NewFileKind, PortDirection, Workspace, add_project_components, create_project_file,
    python_testbench_template, set_project_board, set_project_top,
    system_verilog_testbench_template,
};
use lucid_sv::TranslateOptions;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    protocol::ToolOutcome,
    resources::project_info_summary_json,
    state::{ServerState, canonical_or_clone, has_extension, parse_board_arg},
};

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectSummaryArgs {
    project: Option<String>,
    #[serde(default)]
    components: Vec<String>,
}

pub fn project_summary(state: &mut ServerState, args: Value) -> ToolOutcome {
    let args: ProjectSummaryArgs = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
    };
    let project_path = match state.resolve_project_path(args.project.as_deref()) {
        Ok(path) => path,
        Err(error) => return ToolOutcome::error(error),
    };
    let extra_components: Vec<PathBuf> = args.components.into_iter().map(PathBuf::from).collect();
    let info = match state.load_project(&project_path, &extra_components) {
        Ok(info) => info,
        Err(error) => return ToolOutcome::error(error),
    };
    ToolOutcome::ok(project_info_summary_json(&info))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckProjectArgs {
    project: Option<String>,
    #[serde(default)]
    paths: Vec<String>,
    board: Option<String>,
    top: Option<String>,
    #[serde(default)]
    components: Vec<String>,
    #[serde(default = "default_true")]
    lint: bool,
}

fn default_true() -> bool {
    true
}

pub fn check_project(state: &mut ServerState, args: Value) -> ToolOutcome {
    let args: CheckProjectArgs = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
    };
    let extra_components: Vec<PathBuf> = args.components.into_iter().map(PathBuf::from).collect();
    let board_override = match args.board.as_deref() {
        Some(name) => match parse_board_arg(name) {
            Ok(board) => Some(board),
            Err(error) => return ToolOutcome::error(error),
        },
        None => None,
    };

    if args.paths.is_empty() {
        let project_path = match state.resolve_project_path(args.project.as_deref()) {
            Ok(path) => path,
            Err(error) => return ToolOutcome::error(error),
        };
        if let Err(error) = state.load_project(&project_path, &extra_components) {
            return ToolOutcome::error(error);
        }
        let workspace = state.workspace_mut();
        workspace.set_lint_enabled(args.lint);
        if let Some(board) = board_override {
            workspace.set_board(Some(board));
        }
        if let Some(top) = args.top {
            workspace.set_top(Some(top));
        }
        let diagnostics = workspace.diagnostics();
        return ToolOutcome::ok(diagnostics_payload(workspace, &diagnostics));
    }

    // Standalone file/directory check without mutating the cached project workspace.
    let mut workspace = Workspace::new();
    workspace.set_lint_enabled(args.lint);
    if let Some(checker) = alchitry_python::TyChecker::from_environment() {
        workspace.set_python_checker(checker);
    }
    let library = state.component_library(&extra_components);
    let mut files = Vec::new();
    for raw in &args.paths {
        let path = PathBuf::from(raw);
        if path.is_file() && has_extension(&path, "alp") {
            let text = match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(error) => {
                    return ToolOutcome::error(format!(
                        "failed to read {}: {error}",
                        path.display()
                    ));
                }
            };
            workspace.load_project(&path, text, &library);
        } else if let Err(error) = collect_supported_sources(&path, &mut files) {
            return ToolOutcome::error(error);
        }
    }
    for file in files {
        let text = match fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) => {
                return ToolOutcome::error(format!("failed to read {}: {error}", file.display()));
            }
        };
        let role = if has_extension(&file, "py") {
            FileRole::Test
        } else {
            FileRole::Source
        };
        if let Err(error) = workspace.upsert_file(&file, text, role) {
            return ToolOutcome::error(format!("failed to load {}: {error}", file.display()));
        }
    }
    if let Some(board) = board_override {
        workspace.set_board(Some(board));
    }
    if let Some(top) = args.top {
        workspace.set_top(Some(top));
    }
    let diagnostics = workspace.diagnostics();
    ToolOutcome::ok(diagnostics_payload(&workspace, &diagnostics))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetHierarchyArgs {
    project: Option<String>,
    module: Option<String>,
}

pub fn get_hierarchy(state: &mut ServerState, args: Value) -> ToolOutcome {
    let args: GetHierarchyArgs = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
    };
    let project_path = match state.resolve_project_path(args.project.as_deref()) {
        Ok(path) => path,
        Err(error) => return ToolOutcome::error(error),
    };
    if let Err(error) = state.load_project(&project_path, &[]) {
        return ToolOutcome::error(error);
    }

    let file_metas: Vec<_> = state
        .workspace()
        .files()
        .filter(|file| {
            matches!(file.language, Language::Lucid | Language::SystemVerilog)
                && !matches!(file.role, FileRole::Primitive)
        })
        .map(|file| (file.id, file.path.clone(), file.role))
        .collect();

    let (hierarchy, modules) = {
        let workspace = state.workspace_mut();
        let hierarchy = workspace.design_hierarchy_with_resolved_widths();
        let mut modules = Vec::new();
        for (file_id, path, role) in &file_metas {
            for decl in workspace.module_declarations_in_file(*file_id) {
                if let Some(filter) = args.module.as_deref()
                    && decl.name != filter
                {
                    continue;
                }
                modules.push(module_decl_json(&decl, path, *role));
            }
        }
        modules.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
        (hierarchy, modules)
    };
    let workspace = state.workspace();

    if let Some(filter) = args.module.as_deref()
        && modules.is_empty()
    {
        return ToolOutcome::error(format!("module '{filter}' was not found in project"));
    }

    ToolOutcome::ok(json!({
        "topModule": hierarchy.top_module,
        "root": hierarchy
            .root
            .as_ref()
            .map(|node| hierarchy_node_json(workspace, &hierarchy, node, Some(""))),
        "unreferenced": hierarchy
            .unreferenced
            .iter()
            .map(|node| hierarchy_node_json(workspace, &hierarchy, node, None))
            .collect::<Vec<_>>(),
        "modules": modules,
    }))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TranslateArgs {
    project: Option<String>,
    #[serde(default)]
    simulation: bool,
    module: Option<String>,
    #[serde(default = "default_true")]
    include_name_map: bool,
}

pub fn translate_to_sv(state: &mut ServerState, args: Value) -> ToolOutcome {
    let args: TranslateArgs = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
    };
    let project_path = match state.resolve_project_path(args.project.as_deref()) {
        Ok(path) => path,
        Err(error) => return ToolOutcome::error(error),
    };
    if let Err(error) = state.load_project(&project_path, &[]) {
        return ToolOutcome::error(error);
    }

    let workspace = state.workspace_mut();
    let diagnostics = workspace.diagnostics();
    let has_errors = diagnostics.iter().any(|d| d.severity == Severity::Error);
    if has_errors {
        return ToolOutcome::error_with(json!({
            "error": "project has analysis errors; fix them before translating",
            "diagnostics": serialize_diagnostics(workspace, &diagnostics),
        }));
    }

    let translation = workspace.translate_with(&TranslateOptions {
        simulation: args.simulation,
        ..Default::default()
    });
    let trans_errors = translation
        .diagnostics
        .iter()
        .any(|d| d.severity == Severity::Error);

    let files: Vec<Value> = translation
        .files
        .iter()
        .filter(|file| {
            let Some(filter) = args.module.as_deref() else {
                return true;
            };
            let stem = Path::new(&file.name)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&file.name);
            stem == filter
                || file.name == filter
                || translation
                    .name_map
                    .modules
                    .iter()
                    .any(|m| m.lucid_module == filter && m.sv_file == file.name)
        })
        .map(|file| {
            json!({
                "name": file.name,
                "text": file.text,
            })
        })
        .collect();

    let mut payload = json!({
        "ok": !trans_errors,
        "simulation": args.simulation,
        "files": files,
        "diagnostics": serialize_diagnostics(workspace, &translation.diagnostics),
    });
    if args.include_name_map {
        payload["nameMap"] = serde_json::to_value(&translation.name_map).unwrap_or(Value::Null);
    }

    if trans_errors {
        ToolOutcome::error_with(payload)
    } else {
        ToolOutcome::ok(payload)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManageProjectArgs {
    action: String,
    project: Option<String>,
    // create_project
    template: Option<String>,
    name: Option<String>,
    destination: Option<String>,
    // add_component
    #[serde(default)]
    components: Vec<String>,
    #[serde(default = "default_true")]
    include_dependencies: bool,
    // create_file / format_file
    path: Option<String>,
    kind: Option<String>,
    contents: Option<String>,
    #[serde(default = "default_true")]
    write: bool,
    // set_board / create_project
    board: Option<String>,
    // scaffold_testbench
    module: Option<String>,
    language: Option<String>,
}

pub fn manage_project(state: &mut ServerState, args: Value) -> ToolOutcome {
    let args: ManageProjectArgs = match serde_json::from_value(args) {
        Ok(parsed) => parsed,
        Err(error) => return ToolOutcome::error(format!("invalid arguments: {error}")),
    };

    match args.action.as_str() {
        "create_project" => {
            let Some(template_id) = args.template.as_deref() else {
                return ToolOutcome::error("action 'create_project' requires `template`");
            };
            let Some(name) = args.name.as_deref() else {
                return ToolOutcome::error("action 'create_project' requires `name`");
            };
            let Some(board_name) = args.board.as_deref() else {
                return ToolOutcome::error("action 'create_project' requires `board`");
            };
            let Some(destination) = args.destination.as_deref() else {
                return ToolOutcome::error("action 'create_project' requires `destination`");
            };
            let board = match parse_board_arg(board_name) {
                Ok(board) => board,
                Err(error) => return ToolOutcome::error(error),
            };
            match create_template_project(template_id, name, board, destination) {
                Ok(alp_path) => {
                    let info = state.load_project(&alp_path, &[]).ok();
                    ToolOutcome::ok(json!({
                        "action": "create_project",
                        "projectPath": alp_path.display().to_string(),
                        "board": board.name(),
                        "summary": info.as_ref().map(project_info_summary_json),
                    }))
                }
                Err(error) => ToolOutcome::error(format!("failed to create project: {error}")),
            }
        }
        "add_component" => {
            if args.components.is_empty() {
                return ToolOutcome::error(
                    "action 'add_component' requires non-empty `components` array",
                );
            }
            let project_path = match state.resolve_project_path(args.project.as_deref()) {
                Ok(path) => path,
                Err(error) => return ToolOutcome::error(error),
            };
            let library = state.component_library(&[]);
            let catalog = library.catalog();
            let mut to_add = BTreeSet::new();
            for requested in &args.components {
                let entry = catalog.iter().find(|entry| {
                    entry.file == *requested
                        || entry.component.name.eq_ignore_ascii_case(requested)
                        || Path::new(&entry.file)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n == requested)
                });
                let Some(entry) = entry else {
                    return ToolOutcome::error(format!(
                        "component '{requested}' not found in component library; read `alchitry://components` for valid paths"
                    ));
                };
                to_add.insert(entry.file.clone());
                if args.include_dependencies {
                    for dep in &entry.dependencies {
                        to_add.insert(dep.clone());
                    }
                }
            }
            let paths: Vec<String> = to_add.into_iter().collect();
            if let Err(error) = add_project_components(&project_path, &paths) {
                return ToolOutcome::error(format!("failed to add components: {error}"));
            }
            let _ = state.load_project(&project_path, &[]);
            ToolOutcome::ok(json!({
                "action": "add_component",
                "project": project_path.display().to_string(),
                "addedComponents": paths,
            }))
        }
        "create_file" => {
            let Some(rel_path) = args.path.as_deref() else {
                return ToolOutcome::error("action 'create_file' requires `path`");
            };
            let Some(kind_str) = args.kind.as_deref() else {
                return ToolOutcome::error(
                    "action 'create_file' requires `kind` (lucid|sv|sv_header|acf|xdc|pcf|sdc|python_test|sv_test)",
                );
            };
            let kind = match parse_new_file_kind(kind_str) {
                Ok(kind) => kind,
                Err(error) => return ToolOutcome::error(error),
            };
            let project_path = match state.resolve_project_path(args.project.as_deref()) {
                Ok(path) => path,
                Err(error) => return ToolOutcome::error(error),
            };
            let contents = args.contents.as_deref().unwrap_or("");
            match create_project_file(&project_path, rel_path, kind, contents) {
                Ok(created_path) => {
                    let _ = state.load_project(&project_path, &[]);
                    ToolOutcome::ok(json!({
                        "action": "create_file",
                        "project": project_path.display().to_string(),
                        "path": created_path.display().to_string(),
                        "kind": kind_str,
                    }))
                }
                Err(error) => ToolOutcome::error(format!("failed to create project file: {error}")),
            }
        }
        "set_board" => {
            let Some(board_name) = args.board.as_deref() else {
                return ToolOutcome::error("action 'set_board' requires `board`");
            };
            let board = match parse_board_arg(board_name) {
                Ok(board) => board,
                Err(error) => return ToolOutcome::error(error),
            };
            let project_path = match state.resolve_project_path(args.project.as_deref()) {
                Ok(path) => path,
                Err(error) => return ToolOutcome::error(error),
            };
            if let Err(error) = set_project_board(&project_path, board) {
                return ToolOutcome::error(format!("failed to set project board: {error}"));
            }
            let _ = state.load_project(&project_path, &[]);
            ToolOutcome::ok(json!({
                "action": "set_board",
                "project": project_path.display().to_string(),
                "board": board.name(),
            }))
        }
        "set_top" => {
            let path_arg = args
                .path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let module_arg = args
                .module
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let target = match (path_arg, module_arg) {
                (Some(path), Some(module)) if path != module => {
                    return ToolOutcome::error(
                        "action 'set_top' accepts either `path` or `module`, not both with different values",
                    );
                }
                (Some(path), _) => path,
                (None, Some(module)) => module,
                (None, None) => {
                    return ToolOutcome::error(
                        "action 'set_top' requires `path` (project-relative source path) or `module` (declared module name)",
                    );
                }
            };
            let project_path = match state.resolve_project_path(args.project.as_deref()) {
                Ok(path) => path,
                Err(error) => return ToolOutcome::error(error),
            };
            let top_file = match set_project_top(&project_path, target) {
                Ok(top_file) => top_file,
                Err(error) => {
                    return ToolOutcome::error(format!("failed to set project top: {error}"));
                }
            };
            let info = match state.load_project(&project_path, &[]) {
                Ok(info) => info,
                Err(error) => {
                    return ToolOutcome::error(format!(
                        "set top file to '{top_file}', but failed to reload project: {error}"
                    ));
                }
            };
            ToolOutcome::ok(json!({
                "action": "set_top",
                "project": project_path.display().to_string(),
                "topFile": top_file,
                "topModule": info.top,
            }))
        }
        "format_file" => {
            let Some(file_path) = args.path.as_deref() else {
                return ToolOutcome::error("action 'format_file' requires `path`");
            };
            let project_path = match state.resolve_project_path(args.project.as_deref()) {
                Ok(path) => path,
                Err(error) => return ToolOutcome::error(error),
            };
            if let Err(error) = state.load_project(&project_path, &[]) {
                return ToolOutcome::error(error);
            }
            let target = resolve_file_in_project(&project_path, file_path);
            let canonical = canonical_or_clone(&target);
            let file_id = state
                .workspace()
                .files()
                .find(|file| canonical_or_clone(&file.path) == canonical)
                .map(|file| file.id);
            let Some(file_id) = file_id else {
                return ToolOutcome::error(format!(
                    "file '{}' is not part of project {}",
                    target.display(),
                    project_path.display()
                ));
            };
            let original = state
                .workspace()
                .file(file_id)
                .map(|f| f.text.clone())
                .unwrap_or_default();
            let formatted = match state.workspace().format(file_id) {
                Ok(text) => text,
                Err(error) => return ToolOutcome::error(format!("format failed: {error}")),
            };
            let changed = formatted != original;
            if args.write
                && changed
                && let Err(error) = fs::write(&canonical, &formatted)
            {
                return ToolOutcome::error(format!(
                    "failed to write formatted file {}: {error}",
                    canonical.display()
                ));
            }
            ToolOutcome::ok(json!({
                "action": "format_file",
                "path": canonical.display().to_string(),
                "changed": changed,
                "written": args.write && changed,
                "formatted": if args.write { Value::Null } else { Value::String(formatted) },
            }))
        }
        "scaffold_testbench" => {
            let Some(module_name) = args.module.as_deref() else {
                return ToolOutcome::error("action 'scaffold_testbench' requires `module`");
            };
            let lang = args.language.as_deref().unwrap_or("python");
            let project_path = match state.resolve_project_path(args.project.as_deref()) {
                Ok(path) => path,
                Err(error) => return ToolOutcome::error(error),
            };
            if let Err(error) = state.load_project(&project_path, &[]) {
                return ToolOutcome::error(error);
            }
            let decl = state.workspace_mut().find_module_declaration(module_name);
            let Some(decl) = decl else {
                return ToolOutcome::error(format!(
                    "module '{module_name}' not found in project {}",
                    project_path.display()
                ));
            };
            let (kind, default_rel, template_code) = match lang {
                "python" | "py" => (
                    NewFileKind::PythonTest,
                    format!("tests/test_{module_name}.py"),
                    python_testbench_template(&decl),
                ),
                "sv" | "systemverilog" => (
                    NewFileKind::SystemVerilogTest,
                    format!("tests/{module_name}_tb.sv"),
                    system_verilog_testbench_template(&decl),
                ),
                other => {
                    return ToolOutcome::error(format!(
                        "unsupported testbench language '{other}'; expected 'python' or 'sv'"
                    ));
                }
            };
            let rel_path = args.path.as_deref().unwrap_or(&default_rel);
            if args.write {
                match create_project_file(&project_path, rel_path, kind, &template_code) {
                    Ok(created_path) => {
                        let _ = state.load_project(&project_path, &[]);
                        ToolOutcome::ok(json!({
                            "action": "scaffold_testbench",
                            "module": module_name,
                            "language": lang,
                            "path": created_path.display().to_string(),
                            "written": true,
                            "contents": template_code,
                        }))
                    }
                    Err(error) => {
                        ToolOutcome::error(format!("failed to create testbench file: {error}"))
                    }
                }
            } else {
                ToolOutcome::ok(json!({
                    "action": "scaffold_testbench",
                    "module": module_name,
                    "language": lang,
                    "suggestedPath": rel_path,
                    "written": false,
                    "contents": template_code,
                }))
            }
        }
        other => ToolOutcome::error(format!(
            "unknown manage_project action '{other}'; expected one of: create_project, add_component, create_file, set_board, set_top, format_file, scaffold_testbench"
        )),
    }
}

pub fn diagnostics_payload(workspace: &Workspace, diagnostics: &[Diagnostic]) -> Value {
    let errors = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    let warnings = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Warning)
        .count();
    let infos = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Info)
        .count();
    json!({
        "ok": errors == 0,
        "summary": {
            "errors": errors,
            "warnings": warnings,
            "info": infos,
            "total": diagnostics.len(),
        },
        "diagnostics": serialize_diagnostics(workspace, diagnostics),
    })
}

pub fn serialize_diagnostics(workspace: &Workspace, diagnostics: &[Diagnostic]) -> Vec<Value> {
    diagnostics
        .iter()
        .map(|diag| {
            let (file_path, start_line, start_col, end_line, end_col) =
                if let Some(file) = workspace.file(diag.file) {
                    let index = LineIndex::new(&file.text);
                    let (sl, sc) = index.line_col(diag.range.start());
                    let (el, ec) = index.line_col(diag.range.end());
                    (Some(file.path.display().to_string()), sl, sc, el, ec)
                } else {
                    (None, 0, 0, 0, 0)
                };
            let labels: Vec<Value> = diag
                .labels
                .iter()
                .map(|label| {
                    let (lpath, sl, sc) = if let Some(file) = workspace.file(label.file) {
                        let index = LineIndex::new(&file.text);
                        let (l, c) = index.line_col(label.range.start());
                        (Some(file.path.display().to_string()), l, c)
                    } else {
                        (None, 0, 0)
                    };
                    json!({
                        "file": lpath,
                        "line": sl,
                        "column": sc,
                        "message": label.message,
                    })
                })
                .collect();
            json!({
                "severity": diag.severity.as_str(),
                "code": diag.code,
                "origin": origin_str(diag.origin),
                "message": diag.message,
                "file": file_path,
                "line": start_line,
                "column": start_col,
                "endLine": end_line,
                "endColumn": end_col,
                "labels": labels,
                "notes": diag.notes,
            })
        })
        .collect()
}

fn origin_str(origin: Origin) -> &'static str {
    match origin {
        Origin::LucidSyntax => "lucid_syntax",
        Origin::LucidSemantic => "lucid_semantic",
        Origin::SystemVerilog => "systemverilog",
        Origin::Constraint => "constraint",
        Origin::Project => "project",
        Origin::Translator => "translator",
    }
}

pub(crate) fn hierarchy_node_json(
    workspace: &Workspace,
    hierarchy: &DesignHierarchy,
    node: &HierarchyNode,
    instance_path: Option<&str>,
) -> Value {
    let def = node.definition.and_then(|loc| {
        let file = workspace.file(loc.file)?;
        let index = LineIndex::new(&file.text);
        let (line, col) = index.line_col(loc.range.start());
        Some(json!({
            "file": file.path.display().to_string(),
            "line": line,
            "column": col,
        }))
    });
    let resolved_widths: BTreeMap<&str, &str> = instance_path
        .and_then(|path| hierarchy.resolved_signal_widths.get(path))
        .map(|widths| {
            widths
                .iter()
                .map(|(signal, width)| (signal.as_str(), width.as_str()))
                .collect()
        })
        .unwrap_or_default();
    let children: Vec<Value> = node
        .children
        .iter()
        .map(|child| {
            let child_path = instance_path.map(|prefix| {
                let seg = if child.is_generate_block || child.array_dims.is_empty() {
                    child.instance_name.clone()
                } else {
                    format!("{}[0]", child.instance_name)
                };
                if prefix.is_empty() {
                    seg
                } else {
                    format!("{prefix}.{seg}")
                }
            });
            hierarchy_node_json(workspace, hierarchy, child, child_path.as_deref())
        })
        .collect();
    let mut obj = json!({
        "instance": node.instance_name,
        "module": node.module_name,
        "arrayDims": node.array_dims,
        "origin": match node.origin {
            HierarchyModuleOrigin::Source => "source",
            HierarchyModuleOrigin::IpCore => "ip_core",
            HierarchyModuleOrigin::Component => "component",
            HierarchyModuleOrigin::Primitive => "primitive",
            HierarchyModuleOrigin::Unresolved => "unresolved",
        },
        "isCycle": node.is_cycle,
        "isGenerateBlock": node.is_generate_block,
        "definition": def,
        "children": children,
    });
    if !resolved_widths.is_empty()
        && let Some(map) = obj.as_object_mut()
    {
        map.insert("resolvedWidths".to_owned(), json!(resolved_widths));
    }
    obj
}

pub(crate) fn module_decl_json(decl: &ModuleDeclaration, path: &Path, role: FileRole) -> Value {
    json!({
        "name": decl.name,
        "language": format!("{:?}", decl.language),
        "role": format!("{role:?}"),
        "file": path.display().to_string(),
        "parameters": decl.params.iter().map(|param| {
            json!({
                "name": param.name,
                "default": param.default,
            })
        }).collect::<Vec<_>>(),
        "ports": decl.ports.iter().map(|port| {
            json!({
                "name": port.name,
                "direction": match port.direction {
                    PortDirection::Input => "input",
                    PortDirection::Output => "output",
                    PortDirection::InOut => "inout",
                    PortDirection::Ref => "ref",
                },
                "dims": port.dims,
            })
        }).collect::<Vec<_>>(),
    })
}

fn parse_new_file_kind(kind: &str) -> Result<NewFileKind, String> {
    match kind.to_ascii_lowercase().as_str() {
        "lucid" | "luc" => Ok(NewFileKind::Lucid),
        "sv" | "systemverilog" => Ok(NewFileKind::SystemVerilog),
        "sv_header" | "systemverilog_header" | "svh" | "vh" => Ok(NewFileKind::SystemVerilogHeader),
        "acf" => Ok(NewFileKind::Acf),
        "xdc" => Ok(NewFileKind::Xdc),
        "pcf" => Ok(NewFileKind::Pcf),
        "sdc" => Ok(NewFileKind::Sdc),
        "python_test" | "py_test" | "python" => Ok(NewFileKind::PythonTest),
        "sv_test" | "systemverilog_test" => Ok(NewFileKind::SystemVerilogTest),
        other => Err(format!(
            "unknown file kind '{other}'; expected lucid, sv, sv_header, acf, xdc, pcf, sdc, python_test, or sv_test"
        )),
    }
}

fn resolve_file_in_project(project_path: &Path, requested: &str) -> PathBuf {
    let path = PathBuf::from(requested);
    if path.is_absolute() {
        path
    } else {
        project_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(path)
    }
}

fn collect_supported_sources(path: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    if path.is_dir() {
        let mut entries: Vec<PathBuf> = fs::read_dir(path)
            .map_err(|error| format!("failed to read directory {}: {error}", path.display()))?
            .flatten()
            .map(|entry| entry.path())
            .collect();
        entries.sort();
        for entry in entries {
            let name = entry
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            if name.starts_with('.') || matches!(name, "target" | "node_modules" | "build") {
                continue;
            }
            if entry.is_dir() {
                collect_supported_sources(&entry, out)?;
            } else if is_supported_source(&entry) {
                out.push(entry);
            }
        }
        Ok(())
    } else if path.is_file() && is_supported_source(path) {
        out.push(path.to_path_buf());
        Ok(())
    } else {
        Err(format!(
            "expected a supported HDL/constraint/test source or directory: {}",
            path.display()
        ))
    }
}

fn is_supported_source(path: &Path) -> bool {
    [
        "luc", "sv", "v", "svh", "vh", "acf", "xdc", "pcf", "sdc", "py",
    ]
    .iter()
    .any(|ext| has_extension(path, ext))
}
