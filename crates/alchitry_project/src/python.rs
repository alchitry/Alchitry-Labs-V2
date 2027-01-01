use std::collections::{BTreeMap, HashMap, HashSet};

use alchitry_diagnostics::{Diagnostic, FileId, Origin, Severity};
use lucid_analysis::{ModuleRef, module_signature, parse_file, project_index};
use lucid_syntax::ast;
use text_size::{TextRange, TextSize};

use crate::{CompletionKind, FileRole, Language, Workspace};

const UNKNOWN_TARGET: &str = "PY0001";
const UNKNOWN_PARAMETER: &str = "PY0002";
const NON_INTEGER_PARAMETER: &str = "PY0003";
const UNKNOWN_SIMULATOR: &str = "PY0004";
const TARGET_WITHOUT_TEST: &str = "PY0005";
const NO_TESTS: &str = "PY0006";
const UNKNOWN_DUT_SIGNAL: &str = "PY0007";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PythonSource {
    pub id: FileId,
    pub path: std::path::PathBuf,
    pub text: String,
    pub role: FileRole,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PythonCompletion {
    pub label: String,
    pub kind: CompletionKind,
    pub detail: Option<String>,
    pub insert_text: Option<String>,
}

pub trait PythonChecker: Send {
    fn check(&mut self, files: &[PythonSource]) -> Vec<Diagnostic>;

    fn completions(
        &mut self,
        _files: &[PythonSource],
        _file: FileId,
        _offset: TextSize,
    ) -> Vec<PythonCompletion> {
        Vec::new()
    }

    fn cache_results(&self) -> bool {
        true
    }
}

#[derive(Clone, Debug)]
struct Token {
    kind: TokenKind,
    range: TextRange,
    line: usize,
    column: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TokenKind {
    Ident(String),
    String(String),
    Number(String),
    Punct(char),
}

#[derive(Default)]
struct Imports {
    alchitry_modules: HashSet<String>,
    alchitry_targets: HashSet<String>,
    cocotb_modules: HashSet<String>,
    cocotb_tests: HashSet<String>,
}

#[derive(Clone, Debug)]
struct CallArg {
    name: Option<(String, TextRange)>,
    value: Vec<Token>,
}

#[derive(Clone, Debug)]
struct Decorator {
    path: String,
    range: TextRange,
    arguments: Vec<CallArg>,
}

#[derive(Clone, Debug)]
struct Function {
    first_parameter: Option<String>,
    decorators: Vec<Decorator>,
    body_start_line: usize,
    body_end_line: usize,
}

#[derive(Default)]
struct TargetInfo {
    parameters: HashSet<String>,
    ports: HashSet<String>,
    internal_signals: HashSet<String>,
    instances: HashSet<String>,
    is_primitive: bool,
}

#[derive(Clone, Copy)]
struct CallSegment {
    start: usize,
    end: usize,
    start_offset: usize,
    end_offset: usize,
}

pub(crate) fn python_completions(
    workspace: &mut Workspace,
    file_id: FileId,
    offset: TextSize,
) -> Vec<PythonCompletion> {
    let Some(file) = workspace.file(file_id).cloned() else {
        return Vec::new();
    };
    if file.language != Language::Python {
        return Vec::new();
    }

    workspace.refresh_sv_analysis();
    let externals = workspace.sync_external_modules();
    workspace.sync_lucid_project_inputs(externals);
    let project_top = workspace.top().map(str::to_owned);
    let tokens = tokenize(&file.text);
    let imports = find_imports(&tokens);
    let cursor = (u32::from(offset) as usize).min(file.text.len());
    let dut_target_at_cursor = test_function_at_cursor(
        &tokens,
        &imports,
        &file.text,
        cursor,
        project_top.as_deref(),
    );
    let sv_targets = dut_target_at_cursor
        .as_ref()
        .and_then(|(_, target)| target.clone())
        .into_iter()
        .collect::<HashSet<String>>();
    let modules = python_module_info(workspace, Some(&sv_targets));
    let mut completions = Vec::new();

    if let Some((segments, current_segment)) = target_call_at_cursor(&tokens, &imports, cursor) {
        if let Some(string_index) = tokens.iter().position(|token| {
            matches!(token.kind, TokenKind::String(_))
                && u32::from(token.range.start()) as usize <= cursor
                && cursor <= u32::from(token.range.end()) as usize
        }) && let Some(segment_index) = segments
            .iter()
            .position(|segment| segment.start <= string_index && string_index < segment.end)
            && is_module_value(
                &tokens,
                &segments[segment_index],
                segment_index,
                string_index,
            )
        {
            completions.extend(modules.iter().filter(|(_, info)| !info.is_primitive).map(
                |(name, _)| PythonCompletion {
                    label: name.clone(),
                    kind: CompletionKind::Module,
                    detail: Some("Alchitry module".to_owned()),
                    insert_text: None,
                },
            ));
        } else if let Some(current_segment) = current_segment {
            let segment_has_equals = tokens[current_segment.start..current_segment.end]
                .iter()
                .any(|token| punct(token, '='));
            if !segment_has_equals {
                let target_name = segments
                    .iter()
                    .enumerate()
                    .take_while(|(_, segment)| segment.start < current_segment.start)
                    .find_map(|(index, segment)| module_value(&tokens, *segment, index))
                    .or_else(|| project_top.clone());
                if let Some(target) = target_name.and_then(|name| modules.get(&name)) {
                    let mut used = HashSet::new();
                    for segment in &segments {
                        if segment.start >= current_segment.start {
                            break;
                        }
                        if let Some(name) = keyword_argument_name(&tokens, segment) {
                            used.insert(name.to_owned());
                        }
                    }
                    completions.extend(
                        target
                            .parameters
                            .iter()
                            .filter(|name| !used.contains(name.as_str()))
                            .map(|name| PythonCompletion {
                                label: name.clone(),
                                kind: CompletionKind::Param,
                                detail: Some("Target parameter".to_owned()),
                                insert_text: None,
                            }),
                    );
                }
                completions.push(PythonCompletion {
                    label: "simulator".to_owned(),
                    kind: CompletionKind::Keyword,
                    detail: Some("Simulator selection".to_owned()),
                    insert_text: None,
                });
            }
        }
    }

    if let Some((function, target_name)) = dut_target_at_cursor
        && let Some(dut) = function.first_parameter.as_deref()
        && has_receiver_dot_before_cursor(&file.text, cursor, dut)
        && let Some(target) = target_name.and_then(|name| modules.get(&name))
    {
        completions.extend(target.ports.iter().map(|name| PythonCompletion {
            label: name.clone(),
            kind: CompletionKind::Port,
            detail: Some("DUT port".to_owned()),
            insert_text: None,
        }));
        completions.extend(target.internal_signals.iter().map(|name| PythonCompletion {
            label: name.clone(),
            kind: CompletionKind::Signal,
            detail: Some("DUT signal".to_owned()),
            insert_text: None,
        }));
        completions.extend(target.instances.iter().map(|name| PythonCompletion {
            label: name.clone(),
            kind: CompletionKind::Instance,
            detail: Some("DUT instance".to_owned()),
            insert_text: None,
        }));
    }

    completions
}

pub(crate) fn check_static(workspace: &mut Workspace, files: &[PythonSource]) -> Vec<Diagnostic> {
    if files.is_empty() {
        return Vec::new();
    }
    let externals = workspace.sync_external_modules();
    workspace.sync_lucid_project_inputs(externals);
    let project_top = workspace.top().map(str::to_owned);
    let mut parsed_files = Vec::with_capacity(files.len());
    let mut referenced_targets = HashSet::new();
    for file in files {
        let tokens = tokenize(&file.text);
        let imports = find_imports(&tokens);
        let functions = find_functions(&tokens);
        for function in &functions {
            let mut explicit_target = false;
            for decorator in &function.decorators {
                if is_target_decorator(&decorator.path, &imports)
                    && let Some((module_name, _)) = decorator_module_arg(decorator)
                {
                    referenced_targets.insert(module_name);
                    explicit_target = true;
                }
            }
            if !explicit_target
                && function
                    .decorators
                    .iter()
                    .any(|decorator| is_test_decorator(&decorator.path, &imports))
                && let Some(top) = &project_top
            {
                referenced_targets.insert(top.clone());
            }
        }
        parsed_files.push((file, tokens, imports, functions));
    }
    let modules = python_module_info(workspace, Some(&referenced_targets));
    let mut diagnostics = Vec::new();

    for (file, tokens, imports, functions) in parsed_files {
        let has_test = functions.iter().any(|function| {
            function
                .decorators
                .iter()
                .any(|decorator| is_test_decorator(&decorator.path, &imports))
        });

        for function in &functions {
            let test_function = function
                .decorators
                .iter()
                .any(|decorator| is_test_decorator(&decorator.path, &imports));
            let target_decorators = function
                .decorators
                .iter()
                .filter(|decorator| is_target_decorator(&decorator.path, &imports))
                .collect::<Vec<_>>();
            let mut selected_target = None;

            for decorator in target_decorators {
                let module_arg = decorator_module_arg(decorator);
                if let Some((module_name, range)) = module_arg {
                    selected_target = Some(module_name.clone());
                    let target = modules.get(&module_name);
                    if target.is_none() {
                        diagnostics.push(python_diagnostic(
                            file,
                            Severity::Error,
                            UNKNOWN_TARGET,
                            format!(
                                "Unknown target module '{module_name}'. Check the spelling or ensure the module is included in the project."
                            ),
                            range,
                        ));
                    }
                    if let Some(target) = target {
                        for argument in &decorator.arguments {
                            let Some((parameter, parameter_range)) = &argument.name else {
                                continue;
                            };
                            if parameter == "simulator" || parameter == "module" {
                                continue;
                            }
                            if !target.parameters.contains(parameter) {
                                diagnostics.push(python_diagnostic(
                                    file,
                                    Severity::Error,
                                    UNKNOWN_PARAMETER,
                                    format!(
                                        "Unknown parameter '{parameter}' on target module '{module_name}'. Check the module's '#(...)' parameter list."
                                    ),
                                    *parameter_range,
                                ));
                            }
                            if is_non_integer_literal(&argument.value) {
                                diagnostics.push(python_diagnostic(
                                    file,
                                    Severity::Error,
                                    NON_INTEGER_PARAMETER,
                                    format!(
                                        "Target parameter '{parameter}' must be an integer literal (e.g. '{parameter}=8')."
                                    ),
                                    argument.value[0].range,
                                ));
                            }
                        }
                    }
                }

                for argument in &decorator.arguments {
                    if argument
                        .name
                        .as_ref()
                        .is_some_and(|(name, _)| name == "simulator")
                        && let Some(Token {
                            kind: TokenKind::String(simulator),
                            range,
                            ..
                        }) = argument.value.first()
                        && !matches!(
                            simulator.to_ascii_lowercase().as_str(),
                            "icarus" | "iverilog" | "verilator"
                        )
                    {
                        diagnostics.push(python_diagnostic(
                            file,
                            Severity::Error,
                            UNKNOWN_SIMULATOR,
                            format!(
                                "Unknown simulator '{simulator}'. Supported simulators are \"iverilog\" (or \"icarus\") and \"verilator\"."
                            ),
                            *range,
                        ));
                    }
                }

                if !test_function {
                    diagnostics.push(python_diagnostic(
                        file,
                        Severity::Warning,
                        TARGET_WITHOUT_TEST,
                        "'@alchitry.target' has no effect without '@cocotb.test'. Add '@cocotb.test()' to this function.",
                        decorator.range,
                    ));
                }
            }

            if test_function {
                let target_name = selected_target.or_else(|| project_top.clone());
                let Some(target_name) = target_name.as_deref() else {
                    continue;
                };
                let Some(target) = modules.get(target_name) else {
                    continue;
                };
                let Some(dut) = function.first_parameter.as_deref() else {
                    continue;
                };
                for token_index in 0..tokens.len().saturating_sub(2) {
                    let [
                        Token {
                            kind: TokenKind::Ident(receiver),
                            line,
                            ..
                        },
                        Token {
                            kind: TokenKind::Punct('.'),
                            line: dot_line,
                            ..
                        },
                        Token {
                            kind: TokenKind::Ident(signal),
                            range,
                            line: signal_line,
                            ..
                        },
                    ] = &tokens[token_index..token_index + 3]
                    else {
                        continue;
                    };
                    if receiver == dut
                        && line == dot_line
                        && dot_line == signal_line
                        && *signal_line > function.body_start_line
                        && *signal_line <= function.body_end_line
                        && !signal.starts_with('_')
                        && !target.ports.contains(signal)
                        && !target.internal_signals.contains(signal)
                        && !target.instances.contains(signal)
                    {
                        diagnostics.push(python_diagnostic(
                            file,
                            Severity::Error,
                            UNKNOWN_DUT_SIGNAL,
                            format!(
                                "Unknown DUT signal '{signal}' on target module '{target_name}'. Check the module's ports and internal signal names."
                            ),
                            *range,
                        ));
                    }
                }
            }
        }

        if file.role == FileRole::Test && !has_test {
            diagnostics.push(python_diagnostic(
                file,
                Severity::Warning,
                NO_TESTS,
                "Python testbench contains no '@cocotb.test' functions. Decorate an async test function with '@cocotb.test()'.",
                TextRange::empty(TextSize::from(0)),
            ));
        }
    }

    diagnostics
}

fn python_module_info(
    workspace: &Workspace,
    elaborate_sv_targets: Option<&HashSet<String>>,
) -> HashMap<String, TargetInfo> {
    let index = project_index(&workspace.db, workspace.project);
    let needs_sv_session = index.modules.iter().any(|(name, module)| match module {
        ModuleRef::External(external) => {
            let targeted = elaborate_sv_targets.is_none_or(|targets| targets.contains(name));
            targeted
                && !external
                    .location(&workspace.db)
                    .and_then(|(file_id, _)| workspace.file(file_id))
                    .is_some_and(|file| file.role == FileRole::Primitive)
        }
        ModuleRef::Lucid(_) => false,
    });
    let sv_session = if needs_sv_session {
        workspace.sv_elaboration_session()
    } else {
        None
    };

    let mut modules = HashMap::new();
    for (name, module) in &index.modules {
        let mut info = TargetInfo::default();
        match module {
            ModuleRef::Lucid(module_id) => {
                let signature = module_signature(&workspace.db, workspace.project, *module_id);
                info.parameters.extend(
                    signature
                        .params
                        .iter()
                        .map(|parameter| parameter.name.clone()),
                );
                for port in &signature.ports {
                    info.ports.insert(lucid_sv::sv_signal_name(&port.name));
                }
                let source = module_id.file(&workspace.db);
                let parsed = parse_file(&workspace.db, source);
                if let Some(ast_module) = parsed.tree().items().find_map(|item| match item {
                    ast::Item::Module(ast_module)
                        if ast_module
                            .name()
                            .is_some_and(|module_name| module_name.text() == *name) =>
                    {
                        Some(ast_module)
                    }
                    _ => None,
                }) && let Some(body) = ast_module.body()
                {
                    for signal in body.syntax().descendants().filter_map(ast::SigDec::cast) {
                        if let Some(signal_name) = signal.name() {
                            info.internal_signals
                                .insert(lucid_sv::sv_signal_name(&signal_name.text()));
                        }
                    }
                    for register in body.syntax().descendants().filter_map(ast::DffDec::cast) {
                        if let Some(register_name) = register.name() {
                            info.internal_signals
                                .insert(lucid_sv::sv_signal_name(&register_name.text()));
                        }
                    }
                    for instance in body
                        .syntax()
                        .descendants()
                        .filter_map(ast::ModuleInst::cast)
                    {
                        if let Some(instance_name) = instance.name() {
                            info.instances.insert(instance_name.text());
                            info.instances
                                .insert(lucid_sv::sv_signal_name(&instance_name.text()));
                        }
                    }
                }
            }
            ModuleRef::External(external) => {
                let file_entry = external
                    .location(&workspace.db)
                    .and_then(|(file_id, _)| workspace.file(file_id));
                info.is_primitive = file_entry.is_some_and(|file| file.role == FileRole::Primitive);
                let interface = external.interface(&workspace.db);
                info.parameters.extend(
                    interface
                        .params
                        .iter()
                        .map(|parameter| parameter.name.clone()),
                );
                for port in &interface.ports {
                    info.ports.insert(port.name.clone());
                    info.ports.insert(lucid_sv::sv_signal_name(&port.name));
                }

                let should_inspect = !info.is_primitive
                    && elaborate_sv_targets.is_none_or(|targets| targets.contains(name));
                if should_inspect {
                    if let Some(elab) = sv_session
                        .as_ref()
                        .and_then(|session| session.elaborate_module(name, &[]))
                    {
                        for sig in &elab.signals {
                            let root_name = sig.name.split('.').next().unwrap_or(&sig.name);
                            if !info.ports.contains(root_name) {
                                info.internal_signals.insert(root_name.to_owned());
                            }
                        }
                        collect_sv_elaborated_instance_names(&elab.children, &mut info.instances);
                    }
                    // Also merge CST signals & instances so signals in modules with required
                    // parameters or syntactic edge cases (e.g. unpacked arrays) are still known.
                    if let Some(file) = file_entry
                        && file.language == Language::SystemVerilog
                    {
                        for sig in
                            sv_adapter::extract_sv_module_signals(&file.path, &file.text, name)
                        {
                            let root_name = sig.name.split('.').next().unwrap_or(&sig.name);
                            if !info.ports.contains(root_name) {
                                info.internal_signals.insert(root_name.to_owned());
                            }
                        }
                        for summary in sv_adapter::extract_module_summaries(&file.path, &file.text)
                        {
                            if summary.name == *name {
                                for inst in summary.instances {
                                    info.instances.insert(inst.instance_name);
                                }
                            }
                        }
                    }
                }
            }
        }
        modules.insert(name.clone(), info);
    }
    modules
}

fn collect_sv_elaborated_instance_names(
    children: &[sv_adapter::SvElaboratedChild],
    out: &mut HashSet<String>,
) {
    for child in children {
        match child {
            sv_adapter::SvElaboratedChild::Instance { instance_name, .. } => {
                if !instance_name.is_empty() {
                    out.insert(instance_name.clone());
                }
            }
            sv_adapter::SvElaboratedChild::GenerateBlock { label, children } => {
                if !label.is_empty() {
                    let base = label.split('[').next().unwrap_or(label);
                    if !base.is_empty() {
                        out.insert(base.to_owned());
                    }
                }
                collect_sv_elaborated_instance_names(children, out);
            }
        }
    }
}

fn target_call_at_cursor(
    tokens: &[Token],
    imports: &Imports,
    cursor: usize,
) -> Option<(Vec<CallSegment>, Option<CallSegment>)> {
    for (index, token) in tokens.iter().enumerate() {
        if !punct(token, '@') {
            continue;
        }
        let Some((path, after_path)) = qualified_name(tokens, index + 1) else {
            continue;
        };
        if !is_target_decorator(&path, imports)
            || !tokens
                .get(after_path)
                .is_some_and(|token| punct(token, '('))
        {
            continue;
        }
        let open = after_path;
        let close = find_matching(tokens, open, '(', ')').unwrap_or(tokens.len());
        let call_start = u32::from(tokens[open].range.end()) as usize;
        let call_end = tokens
            .get(close)
            .map(|token| u32::from(token.range.start()) as usize)
            .or_else(|| {
                tokens
                    .last()
                    .map(|token| u32::from(token.range.end()) as usize)
            })
            .unwrap_or(call_start);
        if cursor < call_start || cursor > call_end {
            continue;
        }

        let segments = call_segments(tokens, open, close);
        let current = segments
            .iter()
            .copied()
            .find(|segment| cursor >= segment.start_offset && cursor <= segment.end_offset);
        return Some((segments, current));
    }
    None
}

fn call_segments(tokens: &[Token], open: usize, close: usize) -> Vec<CallSegment> {
    let mut segments = Vec::new();
    let mut start = open + 1;
    let mut start_offset = u32::from(tokens[open].range.end()) as usize;
    let end = close.min(tokens.len());
    let mut depth = 0i32;
    let mut index = start;
    while index < end {
        if punct(&tokens[index], ',') && depth == 0 {
            segments.push(CallSegment {
                start,
                end: index,
                start_offset,
                end_offset: u32::from(tokens[index].range.start()) as usize,
            });
            start = index + 1;
            start_offset = u32::from(tokens[index].range.end()) as usize;
        } else if matches!(tokens[index].kind, TokenKind::Punct('(' | '[' | '{')) {
            depth += 1;
        } else if matches!(tokens[index].kind, TokenKind::Punct(')' | ']' | '}')) {
            depth -= 1;
        }
        index += 1;
    }
    let end_offset = tokens
        .get(end)
        .map(|token| u32::from(token.range.start()) as usize)
        .or_else(|| {
            tokens
                .last()
                .map(|token| u32::from(token.range.end()) as usize)
        })
        .unwrap_or(start_offset);
    segments.push(CallSegment {
        start,
        end,
        start_offset,
        end_offset,
    });
    segments
}

fn is_module_value(
    tokens: &[Token],
    segment: &CallSegment,
    segment_index: usize,
    string_index: usize,
) -> bool {
    let expected = if tokens.get(segment.start).and_then(ident) == Some("module")
        && tokens
            .get(segment.start + 1)
            .is_some_and(|token| punct(token, '='))
    {
        segment.start + 2
    } else if segment_index == 0 {
        segment.start
    } else {
        return false;
    };
    expected == string_index
}

fn module_value(tokens: &[Token], segment: CallSegment, segment_index: usize) -> Option<String> {
    let expected = if ident(tokens.get(segment.start)?) == Some("module")
        && tokens
            .get(segment.start + 1)
            .is_some_and(|token| punct(token, '='))
    {
        segment.start + 2
    } else if segment_index == 0 {
        segment.start
    } else {
        return None;
    };
    match &tokens.get(expected)?.kind {
        TokenKind::String(value) => Some(value.clone()),
        _ => None,
    }
}

fn keyword_argument_name<'a>(tokens: &'a [Token], segment: &CallSegment) -> Option<&'a str> {
    let name = ident(tokens.get(segment.start)?)?;
    tokens
        .get(segment.start + 1)
        .is_some_and(|token| punct(token, '='))
        .then_some(name)
}

fn test_function_at_cursor(
    tokens: &[Token],
    imports: &Imports,
    text: &str,
    cursor: usize,
    project_top: Option<&str>,
) -> Option<(Function, Option<String>)> {
    let line = text[..cursor].bytes().filter(|byte| *byte == b'\n').count();
    find_functions(tokens).into_iter().find_map(|function| {
        (line > function.body_start_line
            && line <= function.body_end_line
            && function
                .decorators
                .iter()
                .any(|decorator| is_test_decorator(&decorator.path, imports)))
        .then(|| {
            let target = function
                .decorators
                .iter()
                .find(|decorator| is_target_decorator(&decorator.path, imports))
                .and_then(decorator_module_arg)
                .map(|(name, _)| name)
                .or_else(|| project_top.map(str::to_owned));
            (function, target)
        })
    })
}

fn has_receiver_dot_before_cursor(text: &str, cursor: usize, receiver: &str) -> bool {
    let before_cursor = &text[..cursor];
    let prefix_start = before_cursor
        .char_indices()
        .rev()
        .take_while(|(_, character)| is_python_identifier_continue(*character))
        .last()
        .map(|(offset, _)| offset)
        .unwrap_or(before_cursor.len());
    let before_prefix = before_cursor[..prefix_start].trim_end();
    let Some(before_dot) = before_prefix.strip_suffix('.') else {
        return false;
    };
    let before_dot = before_dot.trim_end();
    let Some(receiver_start) = before_dot.rfind(receiver) else {
        return false;
    };
    receiver_start + receiver.len() == before_dot.len()
        && (receiver_start == 0
            || !is_python_identifier_continue(
                before_dot[..receiver_start].chars().next_back().unwrap(),
            ))
}

fn is_python_identifier_continue(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

fn python_diagnostic(
    file: &PythonSource,
    severity: Severity,
    code: &'static str,
    message: impl Into<String>,
    range: TextRange,
) -> Diagnostic {
    Diagnostic {
        severity,
        code,
        message: message.into(),
        file: file.id,
        range,
        labels: Vec::new(),
        notes: Vec::new(),
        origin: Origin::Project,
    }
}

fn tokenize(text: &str) -> Vec<Token> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut offset = 0;
    let mut line = 0;
    let mut line_start = 0;
    while offset < bytes.len() {
        let byte = bytes[offset];
        if byte == b'\n' {
            line += 1;
            offset += 1;
            line_start = offset;
            continue;
        }
        if byte.is_ascii_whitespace() {
            offset += 1;
            continue;
        }
        if byte == b'#' {
            while offset < bytes.len() && bytes[offset] != b'\n' {
                offset += char_len(text, offset);
            }
            continue;
        }

        let start = offset;
        let column = offset - line_start;
        if byte == b'\'' || byte == b'"' {
            let (end, value, end_line) = scan_string(text, offset, line);
            tokens.push(Token {
                kind: TokenKind::String(value),
                range: text_range(start, end),
                line,
                column,
            });
            offset = end;
            line = end_line;
            if let Some(newline) = text[..offset].rfind('\n') {
                line_start = newline + 1;
            }
        } else if byte.is_ascii_alphabetic() || byte == b'_' {
            offset += 1;
            while offset < bytes.len()
                && (bytes[offset].is_ascii_alphanumeric() || bytes[offset] == b'_')
            {
                offset += 1;
            }
            tokens.push(Token {
                kind: TokenKind::Ident(text[start..offset].to_owned()),
                range: text_range(start, offset),
                line,
                column,
            });
        } else if byte.is_ascii_digit() {
            offset += 1;
            while offset < bytes.len()
                && (bytes[offset].is_ascii_alphanumeric()
                    || bytes[offset] == b'_'
                    || bytes[offset] == b'.')
            {
                offset += 1;
            }
            tokens.push(Token {
                kind: TokenKind::Number(text[start..offset].to_owned()),
                range: text_range(start, offset),
                line,
                column,
            });
        } else {
            let character = text[offset..].chars().next().unwrap_or_default();
            offset += character.len_utf8();
            tokens.push(Token {
                kind: TokenKind::Punct(character),
                range: text_range(start, offset),
                line,
                column,
            });
        }
    }
    tokens
}

fn scan_string(text: &str, start: usize, mut line: usize) -> (usize, String, usize) {
    let bytes = text.as_bytes();
    let quote = bytes[start];
    let triple = bytes.get(start..start + 3) == Some(&[quote, quote, quote]);
    let delimiter = if triple { 3 } else { 1 };
    let mut offset = start + delimiter;
    let mut value = String::new();
    while offset < bytes.len() {
        if triple && bytes.get(offset..offset + 3) == Some(&[quote, quote, quote]) {
            return (offset + 3, value, line);
        }
        if !triple && bytes[offset] == quote {
            return (offset + 1, value, line);
        }
        if bytes[offset] == b'\\' && offset + 1 < bytes.len() {
            let escaped = text[offset + 1..].chars().next().unwrap_or_default();
            if escaped == '\n' {
                line += 1;
            }
            if escaped == quote as char || escaped == '\\' {
                value.push(escaped);
            } else {
                value.push('\\');
                value.push(escaped);
            }
            offset += 1 + escaped.len_utf8();
        } else {
            let character = text[offset..].chars().next().unwrap_or_default();
            if character == '\n' {
                line += 1;
            }
            value.push(character);
            offset += character.len_utf8();
        }
    }
    (offset, value, line)
}

fn char_len(text: &str, offset: usize) -> usize {
    text[offset..]
        .chars()
        .next()
        .map(char::len_utf8)
        .unwrap_or(1)
}

fn text_range(start: usize, end: usize) -> TextRange {
    TextRange::new(TextSize::from(start as u32), TextSize::from(end as u32))
}

fn find_imports(tokens: &[Token]) -> Imports {
    let mut lines: BTreeMap<usize, Vec<&Token>> = BTreeMap::new();
    for token in tokens {
        lines.entry(token.line).or_default().push(token);
    }
    let mut imports = Imports::default();
    for line in lines.values() {
        let Some(first) = line.first().and_then(|token| ident(token)) else {
            continue;
        };
        if first == "import" {
            let Some(module) = line.get(1).and_then(|token| ident(token)) else {
                continue;
            };
            if matches!(module, "alchitry" | "cocotb") {
                let alias = if line.get(2).and_then(|token| ident(token)) == Some("as") {
                    line.get(3).and_then(|token| ident(token)).unwrap_or(module)
                } else {
                    module
                };
                if module == "alchitry" {
                    imports.alchitry_modules.insert(alias.to_owned());
                } else {
                    imports.cocotb_modules.insert(alias.to_owned());
                }
            }
        } else if first == "from" {
            let Some(module) = line.get(1).and_then(|token| ident(token)) else {
                continue;
            };
            if line.get(2).and_then(|token| ident(token)) != Some("import") {
                continue;
            }
            let destination = match module {
                "alchitry" => &mut imports.alchitry_targets,
                "cocotb" => &mut imports.cocotb_tests,
                _ => continue,
            };
            let mut index = 3;
            while index < line.len() {
                let Some(imported) = ident(line[index]) else {
                    index += 1;
                    continue;
                };
                let alias = if line.get(index + 1).and_then(|token| ident(token)) == Some("as") {
                    line.get(index + 2)
                        .and_then(|token| ident(token))
                        .unwrap_or(imported)
                } else {
                    imported
                };
                if imported == "target" || (module == "cocotb" && imported == "test") {
                    destination.insert(alias.to_owned());
                }
                index += if alias != imported { 3 } else { 1 };
            }
        }
    }
    imports
}

fn find_functions(tokens: &[Token]) -> Vec<Function> {
    let mut lines: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (index, token) in tokens.iter().enumerate() {
        lines.entry(token.line).or_default().push(index);
    }
    let line_numbers = lines.keys().copied().collect::<Vec<_>>();
    let mut functions = Vec::new();
    let mut pending = Vec::new();
    let mut decorator_end_line: Option<usize> = None;

    for (line_position, line) in line_numbers.iter().enumerate() {
        if decorator_end_line.is_some_and(|end| *line <= end) {
            continue;
        }
        let indexes = &lines[line];
        let first = &tokens[indexes[0]];
        if punct(first, '@') {
            if let Some((decorator, end_line)) = parse_decorator(tokens, indexes[0]) {
                pending.push(decorator);
                decorator_end_line = Some(end_line);
            }
            continue;
        }

        let def_index = if ident(&tokens[indexes[0]]) == Some("async")
            && indexes
                .get(1)
                .is_some_and(|index| ident(&tokens[*index]) == Some("def"))
        {
            indexes[1]
        } else if ident(first) == Some("def") {
            indexes[0]
        } else {
            pending.clear();
            continue;
        };

        let open = (def_index + 1..tokens.len()).find(|index| punct(&tokens[*index], '('));
        let close = open.and_then(|open| find_matching(tokens, open, '(', ')'));
        let first_parameter = open.zip(close).and_then(|(open, close)| {
            (open + 1..close).find_map(|index| match &tokens[index].kind {
                TokenKind::Ident(name) if name != "*" => Some(name.clone()),
                TokenKind::Punct(',') | TokenKind::Punct('*') | TokenKind::Punct('/') => None,
                _ => None,
            })
        });
        let header_end_line = close
            .and_then(|close_idx| {
                (close_idx + 1..tokens.len())
                    .find(|&idx| punct(&tokens[idx], ':'))
                    .map(|colon_idx| tokens[colon_idx].line)
                    .or_else(|| Some(tokens[close_idx].line))
            })
            .unwrap_or(*line);
        let def_indent = first.column;
        let mut end_line = header_end_line;
        for next_line in line_numbers.iter().skip(line_position + 1) {
            if *next_line <= header_end_line {
                continue;
            }
            let next_tokens = &lines[next_line];
            let next = &tokens[next_tokens[0]];
            if next.column <= def_indent {
                break;
            }
            end_line = *next_line;
        }
        functions.push(Function {
            first_parameter,
            decorators: std::mem::take(&mut pending),
            body_start_line: *line,
            body_end_line: end_line,
        });
    }
    functions
}

fn parse_decorator(tokens: &[Token], start: usize) -> Option<(Decorator, usize)> {
    let mut index = start + 1;
    let (path, after_path) = qualified_name(tokens, index)?;
    index = after_path;
    let mut arguments = Vec::new();
    if tokens.get(index).is_some_and(|token| punct(token, '(')) {
        let close = find_matching(tokens, index, '(', ')')?;
        arguments = parse_arguments(tokens, index + 1, close);
        index = close + 1;
    }
    let end_token = &tokens[index - 1];
    Some((
        Decorator {
            path,
            range: TextRange::new(tokens[start].range.start(), end_token.range.end()),
            arguments,
        },
        end_token.line,
    ))
}

fn qualified_name(tokens: &[Token], start: usize) -> Option<(String, usize)> {
    let mut index = start;
    let mut parts = vec![ident(tokens.get(index)?)?.to_owned()];
    index += 1;
    while tokens.get(index).is_some_and(|token| punct(token, '.')) {
        let part = ident(tokens.get(index + 1)?)?;
        parts.push(part.to_owned());
        index += 2;
    }
    Some((parts.join("."), index))
}

fn parse_arguments(tokens: &[Token], start: usize, end: usize) -> Vec<CallArg> {
    let mut args = Vec::new();
    let mut arg_start = start;
    let mut depth = 0i32;
    for index in start..=end {
        let separator = index == end || (depth == 0 && punct(&tokens[index], ','));
        if separator {
            if arg_start < index {
                let mut value_start = arg_start;
                let name = if index > arg_start + 1
                    && let Some(name) = ident(&tokens[arg_start])
                    && punct(&tokens[arg_start + 1], '=')
                {
                    value_start = arg_start + 2;
                    Some((name.to_owned(), tokens[arg_start].range))
                } else {
                    None
                };
                args.push(CallArg {
                    name,
                    value: tokens[value_start..index].to_vec(),
                });
            }
            arg_start = index + 1;
        } else if matches!(tokens[index].kind, TokenKind::Punct('(' | '[' | '{')) {
            depth += 1;
        } else if matches!(tokens[index].kind, TokenKind::Punct(')' | ']' | '}')) {
            depth -= 1;
        }
    }
    args
}

fn find_matching(tokens: &[Token], start: usize, open: char, close: char) -> Option<usize> {
    let mut depth = 0i32;
    for (index, token) in tokens.iter().enumerate().skip(start) {
        if punct(token, open) {
            depth += 1;
        } else if punct(token, close) {
            depth -= 1;
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}

fn decorator_module_arg(decorator: &Decorator) -> Option<(String, TextRange)> {
    let argument = decorator
        .arguments
        .iter()
        .find(|argument| {
            argument
                .name
                .as_ref()
                .is_some_and(|(name, _)| name == "module")
        })
        .or_else(|| {
            decorator
                .arguments
                .iter()
                .find(|argument| argument.name.is_none())
        })?;
    match argument.value.first()? {
        Token {
            kind: TokenKind::String(module),
            range,
            ..
        } => Some((module.clone(), *range)),
        _ => None,
    }
}

fn is_non_integer_literal(value: &[Token]) -> bool {
    let Some(first) = value.first() else {
        return false;
    };
    if matches!(first.kind, TokenKind::Punct('+' | '-')) {
        return value.get(1).is_some_and(|token| match &token.kind {
            TokenKind::Number(value) => !is_integer_literal(value),
            _ => false,
        });
    }
    match &first.kind {
        TokenKind::String(_) => true,
        TokenKind::Ident(identifier) => {
            matches!(identifier.as_str(), "True" | "False" | "None")
                || (matches!(identifier.as_str(), "b" | "r" | "u")
                    && value
                        .get(1)
                        .is_some_and(|token| matches!(token.kind, TokenKind::String(_))))
        }
        TokenKind::Number(value) => !is_integer_literal(value),
        TokenKind::Punct('[' | '{') => true,
        TokenKind::Punct('(') => {
            value.last().is_some_and(|token| punct(token, ')'))
                && (value.len() == 2
                    || value[1..value.len() - 1]
                        .iter()
                        .any(|token| punct(token, ',')))
        }
        _ => false,
    }
}

fn is_integer_literal(value: &str) -> bool {
    let value = value.replace('_', "");
    let value = value.strip_prefix(['+', '-']).unwrap_or(&value);
    if let Some(digits) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        return !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_hexdigit());
    }
    if let Some(digits) = value
        .strip_prefix("0b")
        .or_else(|| value.strip_prefix("0B"))
    {
        return !digits.is_empty() && digits.bytes().all(|byte| matches!(byte, b'0' | b'1'));
    }
    if let Some(digits) = value
        .strip_prefix("0o")
        .or_else(|| value.strip_prefix("0O"))
    {
        return !digits.is_empty() && digits.bytes().all(|byte| (b'0'..=b'7').contains(&byte));
    }
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_target_decorator(path: &str, imports: &Imports) -> bool {
    imports
        .alchitry_modules
        .iter()
        .any(|alias| path == format!("{alias}.target"))
        || imports.alchitry_targets.contains(path)
}

fn is_test_decorator(path: &str, imports: &Imports) -> bool {
    imports
        .cocotb_modules
        .iter()
        .any(|alias| path == format!("{alias}.test"))
        || imports.cocotb_tests.contains(path)
}

fn ident(token: &Token) -> Option<&str> {
    match &token.kind {
        TokenKind::Ident(value) => Some(value),
        _ => None,
    }
}

fn punct(token: &Token, expected: char) -> bool {
    token.kind == TokenKind::Punct(expected)
}

#[cfg(test)]
mod tests {
    use alchitry_diagnostics::Severity;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use crate::{
        CompletionKind, FileRole, PythonChecker, PythonCompletion, PythonSource, Workspace,
        WorkspaceCompletion,
    };
    use text_size::TextSize;

    fn diagnostics(python: &str, role: FileRole) -> Vec<alchitry_diagnostics::Diagnostic> {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file(
                "top.luc",
                "module child (input data) {}\nmodule top #(width = 8) (input inside, output data) {\n    sig internal = 0\n    child child_inst (.data(data))\n}",
                FileRole::Source,
            )
            .unwrap();
        workspace.set_top(Some("top".to_owned()));
        workspace
            .upsert_file("tests/test.py", python, role)
            .unwrap();
        workspace
            .diagnostics()
            .into_iter()
            .filter(|diagnostic| diagnostic.code.starts_with("PY"))
            .collect()
    }

    fn has_code(diagnostics: &[alchitry_diagnostics::Diagnostic], code: &str) -> bool {
        diagnostics.iter().any(|diagnostic| diagnostic.code == code)
    }

    struct FakeCompletionChecker {
        completions: Vec<PythonCompletion>,
    }

    impl PythonChecker for FakeCompletionChecker {
        fn check(&mut self, _files: &[PythonSource]) -> Vec<alchitry_diagnostics::Diagnostic> {
            Vec::new()
        }

        fn completions(
            &mut self,
            _files: &[PythonSource],
            _file: alchitry_diagnostics::FileId,
            _offset: TextSize,
        ) -> Vec<PythonCompletion> {
            self.completions.clone()
        }
    }

    fn python_completion(label: impl Into<String>) -> PythonCompletion {
        PythonCompletion {
            label: label.into(),
            kind: CompletionKind::Signal,
            detail: None,
            insert_text: None,
        }
    }

    fn workspace_with_checker(
        checker: FakeCompletionChecker,
    ) -> (Workspace, alchitry_diagnostics::FileId) {
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("tests/completion.py", "co", FileRole::Test)
            .unwrap();
        workspace.set_python_checker(checker);
        (workspace, file)
    }

    #[test]
    fn python_completions_rank_prefix_matches_and_preserve_checker_order() {
        let checker = FakeCompletionChecker {
            completions: vec![
                python_completion("compile"),
                python_completion("counter_value"),
                python_completion("py_compile"),
                python_completion("Compile"),
                python_completion("compile"),
            ],
        };
        let (mut workspace, file) = workspace_with_checker(checker);
        let completions = workspace.completions(file, TextSize::from(2));
        assert_eq!(
            completions
                .iter()
                .map(|completion| completion.label.as_str())
                .collect::<Vec<_>>(),
            ["compile", "counter_value", "Compile", "py_compile"]
        );
    }

    #[test]
    fn python_completions_are_limited_to_one_hundred() {
        let checker = FakeCompletionChecker {
            completions: (0..110)
                .map(|index| python_completion(format!("co_suggestion_{index}")))
                .collect(),
        };
        let (mut workspace, file) = workspace_with_checker(checker);
        let completions = workspace.completions(file, TextSize::from(2));
        assert_eq!(completions.len(), 100);
        assert_eq!(completions[0].label, "co_suggestion_0");
        assert_eq!(completions[99].label, "co_suggestion_99");
    }

    fn completions(source: &str) -> Vec<WorkspaceCompletion> {
        let (before_cursor, after_cursor) = source.split_once('|').unwrap();
        let offset = before_cursor.len();
        let mut workspace = Workspace::new();
        workspace
            .upsert_file(
                "top.luc",
                "module child (input data) {}\nmodule top #(width = 8) (input inside, output data) {\n    sig internal = 0\n    child child_inst (.data(data))\n}",
                FileRole::Source,
            )
            .unwrap();
        workspace.set_top(Some("top".to_owned()));
        let file = workspace
            .upsert_file(
                "tests/test.py",
                format!("{before_cursor}{after_cursor}"),
                FileRole::Test,
            )
            .unwrap();
        workspace.completions(file, TextSize::from(offset as u32))
    }

    #[test]
    fn checks_unknown_target_module_and_parameter() {
        let unknown_target = diagnostics(
            "import alchitry\nimport cocotb\n@cocotb.test()\n@alchitry.target('missing', WIDTH=8, BAD=1)\nasync def test_it(dut):\n    pass\n",
            FileRole::Test,
        );
        assert!(has_code(&unknown_target, "PY0001"));

        let diagnostics = diagnostics(
            "import alchitry\nimport cocotb\n@cocotb.test()\n@alchitry.target('top', BAD=1)\nasync def test_it(dut):\n    pass\n",
            FileRole::Test,
        );
        assert!(has_code(&diagnostics, "PY0002"));
    }

    #[test]
    fn checks_non_integer_parameter_and_unknown_simulator() {
        let diagnostics = diagnostics(
            "import alchitry\nimport cocotb\n@cocotb.test()\n@alchitry.target('top', WIDTH='wide', simulator='modelsim')\nasync def test_it(dut):\n    pass\n",
            FileRole::Test,
        );
        assert!(has_code(&diagnostics, "PY0003"));
        assert!(has_code(&diagnostics, "PY0004"));
    }

    #[test]
    fn catches_signed_float_and_tuple_parameter_literals() {
        let diagnostics = diagnostics(
            "import alchitry\nimport cocotb\n@cocotb.test()\n@alchitry.target('top', width=-1.5)\nasync def test_float(dut):\n    pass\n@cocotb.test()\n@alchitry.target('top', width=(1,))\nasync def test_tuple(dut):\n    pass\n",
            FileRole::Test,
        );
        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "PY0003")
                .count(),
            2
        );
    }

    #[test]
    fn warns_about_target_without_test_and_empty_test_file() {
        let diagnostics = diagnostics(
            "import alchitry\n@alchitry.target('top')\ndef helper(dut):\n    pass\n",
            FileRole::Test,
        );
        assert!(has_code(&diagnostics, "PY0005"));
        assert!(has_code(&diagnostics, "PY0006"));
    }

    #[test]
    fn checks_unknown_dut_signal_and_skips_known_escaped_port() {
        let diagnostics = diagnostics(
            "import cocotb\n@cocotb.test()\nasync def test_it(dut):\n    dut.unknown.value = 1\n    dut.L_inside.value = 0\n    dut.internal.value = 1\n    dut.child_inst.value = 0\n    dut._private.value = 0\n",
            FileRole::Test,
        );
        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "PY0007")
                .count(),
            1,
            "{}",
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "PY0007")
                .map(|diagnostic| diagnostic.message.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    #[test]
    fn tracks_import_aliases_and_ignores_comments_and_strings() {
        let diagnostics = diagnostics(
            "import alchitry as a\nimport cocotb as c\n# @a.target('missing', BAD='x')\ntext = \"dut.not_a_signal @a.target('missing')\"\n@c.test()\n@a.target('top', width=4)\nasync def test_it(dut):\n    # dut.not_a_signal\n    value = 'dut.not_a_signal'\n    dut.L_inside.value = 0\n",
            FileRole::Test,
        );
        assert!(!has_code(&diagnostics, "PY0001"));
        assert!(!has_code(&diagnostics, "PY0002"));
        assert!(!has_code(&diagnostics, "PY0003"));
        assert!(!has_code(&diagnostics, "PY0007"));
    }

    #[test]
    fn accepts_imported_decorator_aliases() {
        let diagnostics = diagnostics(
            "from alchitry import target as board\nfrom cocotb import test as sim_test\n@sim_test()\n@board('top', width=2)\nasync def test_it(dut):\n    dut.L_inside.value = 0\n",
            FileRole::Test,
        );
        assert!(!has_code(&diagnostics, "PY0001"));
        assert!(!has_code(&diagnostics, "PY0006"));
        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == Severity::Error)
        );
    }

    #[test]
    fn skips_no_test_warning_for_python_helpers() {
        let diagnostics = diagnostics("def helper():\n    return 1\n", FileRole::Source);
        assert!(!has_code(&diagnostics, "PY0006"));
    }

    #[test]
    fn completes_target_module_names_inside_target_string() {
        let completions = completions("import alchitry\n@alchitry.target('|\n");
        let labels = completions
            .iter()
            .map(|completion| completion.label.as_str())
            .collect::<Vec<_>>();
        assert!(labels.contains(&"top"));
        assert!(labels.contains(&"child"));
    }

    #[test]
    fn completes_dut_ports_signals_and_instances_for_target_module() {
        let completions = completions(
            "import alchitry\nimport cocotb\n@cocotb.test()\n@alchitry.target('top')\nasync def test_it(dut):\n    dut.|\n",
        );
        let labels = completions
            .iter()
            .map(|completion| completion.label.as_str())
            .collect::<Vec<_>>();
        assert!(labels.contains(&"L_inside"));
        assert!(labels.contains(&"internal"));
        assert!(labels.contains(&"child_inst"));
    }

    #[test]
    fn completes_target_keyword_parameters_and_simulator() {
        let completions = completions("import alchitry\n@alchitry.target('top', |)\n");
        let labels = completions
            .iter()
            .map(|completion| completion.label.as_str())
            .collect::<Vec<_>>();
        assert!(labels.contains(&"width"));
        assert!(labels.contains(&"simulator"));
    }

    #[test]
    fn python_completions_do_not_include_lucid_symbols_outside_context() {
        let completions = completions("ins|");
        assert!(
            !completions
                .iter()
                .any(|completion| completion.label == "inside")
        );
    }

    #[test]
    fn caches_type_checker_results_by_python_file_content() {
        struct CountingChecker(Arc<AtomicUsize>);

        impl PythonChecker for CountingChecker {
            fn check(&mut self, _: &[PythonSource]) -> Vec<alchitry_diagnostics::Diagnostic> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Vec::new()
            }
        }

        let calls = Arc::new(AtomicUsize::new(0));
        let mut workspace = Workspace::new();
        workspace.set_python_checker(CountingChecker(calls.clone()));
        workspace
            .upsert_file("tests/test.py", "x = 1", FileRole::Test)
            .unwrap();

        workspace.diagnostics();
        workspace.diagnostics();
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        workspace
            .upsert_file("tests/test.py", "x = 2", FileRole::Test)
            .unwrap();
        workspace.diagnostics();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn target_accepts_module_keyword_and_valid_integer_and_simulator_forms() {
        let diags = diagnostics(
            "import alchitry\nimport cocotb\n\
@cocotb.test()\n@alchitry.target(module='top', width=0x10, simulator='icarus')\nasync def t1(dut): pass\n\
@cocotb.test()\n@alchitry.target(module='top', width=0b1010, simulator='iverilog')\nasync def t2(dut): pass\n\
@cocotb.test()\n@alchitry.target(module='top', width=0o77, simulator='Verilator')\nasync def t3(dut): pass\n\
@cocotb.test()\n@alchitry.target(module='top', width=1_000)\nasync def t4(dut): pass\n\
@cocotb.test()\n@alchitry.target(module='top', width=-4)\nasync def t5(dut): pass\n",
            FileRole::Test,
        );
        assert!(diags.is_empty(), "{diags:#?}");
    }

    #[test]
    fn rejects_bool_none_and_collection_parameter_literals() {
        let diags = diagnostics(
            "import alchitry\nimport cocotb\n\
@cocotb.test()\n@alchitry.target('top', width=True)\nasync def t1(dut): pass\n\
@cocotb.test()\n@alchitry.target('top', width=None)\nasync def t2(dut): pass\n\
@cocotb.test()\n@alchitry.target('top', width=[1, 2])\nasync def t3(dut): pass\n",
            FileRole::Test,
        );
        assert_eq!(
            diags.iter().filter(|d| d.code == "PY0003").count(),
            3,
            "{diags:#?}"
        );
    }

    #[test]
    fn ignores_triple_quoted_strings_and_scopes_multi_function_targets() {
        let diags = diagnostics(
            "import alchitry\nimport cocotb\n\
DOC = \"\"\"\n@alchitry.target('missing')\ndut.bogus = 1\n\"\"\"\n\
@cocotb.test()\n@alchitry.target('child')\nasync def t_child(dut):\n    dut.data.value = 1\n    dut.internal.value = 0\n\
@cocotb.test()\n@alchitry.target('top')\nasync def t_top(dut):\n    dut.internal.value = 1\n",
            FileRole::Test,
        );
        // Only t_child accessing `internal` (which belongs to `top`, not `child`) triggers PY0007.
        assert!(!has_code(&diags, "PY0001"), "{diags:#?}");
        let py0007: Vec<_> = diags.iter().filter(|d| d.code == "PY0007").collect();
        assert_eq!(py0007.len(), 1, "{py0007:#?}");
        assert!(py0007[0].message.contains("child"));
    }

    #[test]
    fn validates_external_sv_targets_and_lucid_dff_signals() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file(
                "rtl/ext.sv",
                "module ext_mod #(parameter DEPTH = 4) (input logic clk, output logic valid); endmodule\n",
                FileRole::Source,
            )
            .unwrap();
        workspace
            .upsert_file(
                "src/reg.luc",
                "module reg_mod (input clk) {\n    dff state[4] (.clk(clk))\n    always { state.d = state.q }\n}\n",
                FileRole::Source,
            )
            .unwrap();
        workspace
            .upsert_file(
                "tests/test_ext.py",
                "import alchitry\nimport cocotb\n\
@cocotb.test()\n@alchitry.target('ext_mod', DEPTH=8, NOPE=1)\nasync def test_sv(dut):\n    dut.clk.value = 0\n    dut.valid.value = 0\n    dut.missing_sig.value = 0\n\
@cocotb.test()\n@alchitry.target('reg_mod')\nasync def test_dff(dut):\n    dut.state.value = 0\n",
                FileRole::Test,
            )
            .unwrap();

        let py_diags: Vec<_> = workspace
            .diagnostics()
            .into_iter()
            .filter(|d| d.code.starts_with("PY"))
            .collect();
        assert!(has_code(&py_diags, "PY0002"), "{py_diags:#?}");
        let unknown_sigs: Vec<_> = py_diags.iter().filter(|d| d.code == "PY0007").collect();
        assert_eq!(unknown_sigs.len(), 1, "{unknown_sigs:#?}");
        assert!(unknown_sigs[0].message.contains("missing_sig"));
    }

    #[test]
    fn python_completion_edge_cases_omit_used_params_skip_values_and_support_custom_dut_name() {
        // Module keyword form completes module names.
        let mod_kw = completions("import alchitry\n@alchitry.target(module='|')\n");
        assert!(mod_kw.iter().any(|c| c.label == "top"));

        // Already-specified `width` is omitted from subsequent keyword suggestions.
        let after_used = completions("import alchitry\n@alchitry.target('top', width=8, |)\n");
        assert!(!after_used.iter().any(|c| c.label == "width"));
        assert!(after_used.iter().any(|c| c.label == "simulator"));

        // After `=` (value position), neither parameter names nor `simulator` are suggested.
        let after_eq = completions("import alchitry\n@alchitry.target('top', width=|)\n");
        assert!(after_eq.is_empty(), "{after_eq:?}");

        // Custom DUT parameter name still gets DUT completions.
        let custom_dut = completions(
            "import alchitry\nimport cocotb\n@cocotb.test()\n@alchitry.target('top')\nasync def test_it(my_dut):\n    my_dut.|\n",
        );
        assert!(custom_dut.iter().any(|c| c.label == "internal"));
    }

    #[test]
    fn validates_and_completes_sv_dut_internal_signals_and_submodules() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file(
                "source/child.sv",
                "module child (input logic clk, output logic q); assign q = clk; endmodule\n",
                FileRole::Source,
            )
            .unwrap();
        workspace
            .upsert_file(
                "source/sv_dut.sv",
                r#"
module sv_dut (
    input  logic clk,
    output logic out_q
);
    logic [7:0] acc_q;
    child u_child (.clk(clk), .q(out_q));
    generate
        if (1) begin : gen_lane
            child u_gen (.clk(clk), .q());
        end
    endgenerate
    always_ff @(posedge clk) acc_q <= acc_q + 1'b1;
endmodule
"#,
                FileRole::Source,
            )
            .unwrap();
        let py_src = "\
import alchitry
import cocotb

@cocotb.test()
@alchitry.target('sv_dut')
async def test_internals(dut):
    _ = dut.acc_q.value
    _ = dut.u_child.q.value
    _ = dut.gen_lane.u_gen.q.value
    _ = dut.u_gen.q.value
    _ = dut.does_not_exist.value
";
        let test_file = workspace
            .upsert_file("tests/test_sv_dut.py", py_src, FileRole::Test)
            .unwrap();

        let py_diags: Vec<_> = workspace
            .diagnostics()
            .into_iter()
            .filter(|d| d.code == "PY0007")
            .collect();
        assert_eq!(py_diags.len(), 1, "unexpected PY0007 diags: {py_diags:#?}");
        assert!(py_diags[0].message.contains("does_not_exist"));

        // Completions after `dut.` include internal signals and submodule instances of the SV DUT.
        let cursor_src = "\
import alchitry
import cocotb

@cocotb.test()
@alchitry.target('sv_dut')
async def test_complete(dut):
    dut.
";
        workspace
            .upsert_file("tests/test_sv_dut.py", cursor_src, FileRole::Test)
            .unwrap();
        let offset = TextSize::from(cursor_src.find("dut.").unwrap() as u32 + 4);
        let items = workspace.completions(test_file, offset);
        let labels: Vec<&str> = items.iter().map(|c| c.label.as_str()).collect();
        assert!(labels.contains(&"acc_q"), "labels: {labels:?}");
        assert!(labels.contains(&"u_child"), "labels: {labels:?}");
        assert!(labels.contains(&"clk"), "labels: {labels:?}");
    }
}
