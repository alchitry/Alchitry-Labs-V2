use std::collections::HashMap;

use alchitry_diagnostics::{Diagnostic, Label, Origin, Severity};
use lucid_syntax::{ast, parse};
use num_traits::ToPrimitive;
use salsa::Accumulator as _;
use text_size::TextRange;

use crate::codes;
use crate::db::{
    Db, Diagnostics, Direction, ModuleId, ModuleInterface, ModuleRef, ParamEnv, ParamInfo,
    PortInfo, Project,
};
use crate::eval::{EvalDiagnostic, EvalScope, evaluate};
use crate::global::{GlobalScope, global_scope};
use crate::index::{ProjectIndex, project_index};
use crate::names::{is_lowercase_name, is_parameter_name};
use crate::syntax::parse_file;
use crate::value::{Constness, ExprInfo, Width};

const DUPLICATE_HEADER_NAME: &str = "L0108";
const DEFAULT_CONSTRAINT: &str = "L0109";

#[salsa::tracked]
pub fn module_header(db: &dyn Db, file: crate::db::SourceFile, name: String) -> String {
    let parsed = parse_file(db, file);
    let Some(module) = parsed.tree().items().find_map(|item| match item {
        ast::Item::Module(module)
            if module
                .name()
                .is_some_and(|module_name| module_name.text() == name) =>
        {
            Some(module)
        }
        _ => None,
    }) else {
        return String::new();
    };
    let Some(body) = module.body() else {
        return String::new();
    };
    let module_range = module.syntax().text_range();
    let body_start = u32::from(body.syntax().text_range().start())
        .saturating_sub(u32::from(module_range.start())) as usize;
    module
        .syntax()
        .text()
        .to_string()
        .get(..body_start)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct ParamSignature {
    pub name: String,
    pub default: Option<ExprInfo>,
    pub test_only: bool,
    pub has_constraint: bool,
    pub constraint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct WidthExpr {
    pub struct_type: Option<Vec<String>>,
    pub dimensions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct PortSignature {
    pub name: String,
    pub direction: Direction,
    pub signed: bool,
    pub width: WidthExpr,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct ModuleSignature {
    pub name: String,
    pub params: Vec<ParamSignature>,
    pub ports: Vec<PortSignature>,
}

#[salsa::tracked]
pub fn module_signature<'db>(
    db: &'db dyn Db,
    project: Project,
    module: ModuleId<'db>,
) -> ModuleSignature {
    let file = module.file(db);
    let header = module_header(db, file, module.name(db).clone());
    let parsed = parse(&format!("{} {{ }}", header.as_str()));
    let Some(ast_module) = parsed.tree().items().find_map(|item| match item {
        ast::Item::Module(ast_module) => Some(ast_module),
        _ => None,
    }) else {
        return ModuleSignature {
            name: module.name(db).clone(),
            params: Vec::new(),
            ports: Vec::new(),
        };
    };
    let index = project_index(db, project);
    let globals = project_global_scope(db, project, index);
    build_module_signature(db, file, module.name(db), &ast_module, &globals, false)
}

#[salsa::tracked]
pub fn module_signature_diagnostics<'db>(db: &'db dyn Db, project: Project, module: ModuleId<'db>) {
    let file = module.file(db);
    let parsed = parse_file(db, file);
    let Some(ast_module) = parsed.tree().items().find_map(|item| match item {
        ast::Item::Module(ast_module)
            if ast_module
                .name()
                .is_some_and(|name| name.text() == *module.name(db)) =>
        {
            Some(ast_module)
        }
        _ => None,
    }) else {
        return;
    };
    let index = project_index(db, project);
    let globals = project_global_scope(db, project, index);
    let _ = build_module_signature(db, file, module.name(db), &ast_module, &globals, true);
}

fn build_module_signature(
    db: &dyn Db,
    file: crate::db::SourceFile,
    module_name: &str,
    ast_module: &ast::Module,
    globals: &GlobalScope,
    emit_diagnostics: bool,
) -> ModuleSignature {
    let mut params = Vec::new();
    let mut param_values = Vec::<(String, ExprInfo)>::new();
    let mut seen_params = HashMap::<String, TextRange>::new();
    if let Some(param_list) = ast_module.param_list() {
        for param in param_list.params() {
            let Some(name) = param.name() else {
                continue;
            };
            let name_text = name.text();
            let range = name.syntax().text_range();
            if emit_diagnostics && !is_parameter_name(&name_text) {
                emit_header_diagnostic(
                    db,
                    file.id(db),
                    range,
                    codes::GLOBAL_NAME_CASE,
                    format!(
                        "Parameter '{name_text}' must use uppercase letters, digits, or underscores"
                    ),
                    Vec::new(),
                );
            }
            if let Some(previous_range) = seen_params.insert(name_text.clone(), range)
                && emit_diagnostics
            {
                emit_header_diagnostic(
                    db,
                    file.id(db),
                    range,
                    DUPLICATE_HEADER_NAME,
                    format!("Duplicate parameter '{name_text}'"),
                    vec![Label {
                        file: file.id(db),
                        range: previous_range,
                        message: "previously declared here".to_owned(),
                    }],
                );
            }
            let mut default = None;
            let mut current_value = ExprInfo::undefined(Width::Unknown, Constness::Constant);
            if let Some(expression) = param.default().and_then(|default| default.expr()) {
                let scope = ModuleEvalScope {
                    params: &param_values,
                    globals,
                };
                let mut diagnostics = Vec::new();
                let evaluated = evaluate(&expression, &scope, &mut diagnostics);
                if emit_diagnostics {
                    emit_eval_diagnostics(db, file.id(db), diagnostics);
                }
                if !evaluated.is_poisoned() {
                    default = Some(evaluated.clone());
                }
                current_value = evaluated;
            }
            if let Some(constraint) = param.constraint().and_then(|constraint| constraint.expr()) {
                let mut with_current = param_values.clone();
                with_current.push((name_text.clone(), current_value));
                let scope = ModuleEvalScope {
                    params: &with_current,
                    globals,
                };
                let mut diagnostics = Vec::new();
                let constraint_result = evaluate(&constraint, &scope, &mut diagnostics);
                if emit_diagnostics {
                    emit_eval_diagnostics(db, file.id(db), diagnostics);
                }
                if emit_diagnostics
                    && default.is_some()
                    && constraint_result.constness.is_known()
                    && constraint_result.value.logical_truth() == crate::value::Bit::B0
                {
                    emit_header_diagnostic(
                        db,
                        file.id(db),
                        constraint.syntax().text_range(),
                        DEFAULT_CONSTRAINT,
                        format!(
                            "Default value for parameter '{name_text}' does not satisfy its constraint"
                        ),
                        Vec::new(),
                    );
                }
            }
            let constraint = param
                .constraint()
                .and_then(|constraint| constraint.expr())
                .map(|expression| expression.syntax().text().to_string());
            params.push(ParamSignature {
                name: name_text,
                default,
                test_only: param.default().is_some_and(|default| {
                    default
                        .syntax()
                        .children_with_tokens()
                        .filter_map(|element| element.into_token())
                        .any(|token| token.kind() == lucid_syntax::SyntaxKind::TILDE)
                }),
                has_constraint: constraint.is_some(),
                constraint,
            });
            let current = params.last().expect("parameter signature was just added");
            param_values.push((
                current.name.clone(),
                current
                    .default
                    .clone()
                    .unwrap_or_else(|| ExprInfo::undefined(Width::Unknown, Constness::Fixed)),
            ));
        }
    }

    let mut ports = Vec::new();
    let mut seen_ports = HashMap::<String, TextRange>::new();
    if let Some(port_list) = ast_module.port_list() {
        for port in port_list.ports() {
            let Some(name) = port.name() else {
                continue;
            };
            let name_text = name.text();
            let range = name.syntax().text_range();
            if emit_diagnostics && !is_lowercase_name(&name_text) {
                emit_header_diagnostic(
                    db,
                    file.id(db),
                    range,
                    codes::MODULE_NAME_CASE,
                    format!("Port name '{name_text}' must start with a lowercase letter"),
                    Vec::new(),
                );
            }
            if let Some(previous_range) = seen_ports.insert(name_text.clone(), range)
                && emit_diagnostics
            {
                emit_header_diagnostic(
                    db,
                    file.id(db),
                    range,
                    DUPLICATE_HEADER_NAME,
                    format!("Duplicate port '{name_text}'"),
                    vec![Label {
                        file: file.id(db),
                        range: previous_range,
                        message: "previously declared here".to_owned(),
                    }],
                );
            }
            let direction = match port.direction().and_then(|direction| direction.token()) {
                Some(token) if token.kind() == lucid_syntax::SyntaxKind::OUTPUT_KW => {
                    Direction::Output
                }
                Some(token) if token.kind() == lucid_syntax::SyntaxKind::INOUT_KW => {
                    Direction::InOut
                }
                _ => Direction::Input,
            };
            let width = port
                .width()
                .map(|width| width_expr(&width))
                .unwrap_or(WidthExpr {
                    struct_type: None,
                    dimensions: Vec::new(),
                });
            ports.push(PortSignature {
                name: name_text,
                direction,
                signed: port.is_signed(),
                width,
            });
        }
    }
    ModuleSignature {
        name: module_name.to_owned(),
        params,
        ports,
    }
}

#[salsa::tracked]
pub fn default_env<'db>(db: &'db dyn Db, project: Project, module: ModuleId<'db>) -> ParamEnv<'db> {
    let signature = module_signature(db, project, module);
    let values: Vec<(String, ExprInfo)> = signature
        .params
        .iter()
        .map(|param| {
            (
                param.name.clone(),
                param
                    .default
                    .clone()
                    .unwrap_or_else(|| ExprInfo::undefined(Width::Unknown, Constness::Fixed)),
            )
        })
        .collect();
    ParamEnv::new(db, values)
}

#[salsa::tracked]
pub fn module_interface<'db>(
    db: &'db dyn Db,
    project: Project,
    module: ModuleRef<'db>,
    env: ParamEnv<'db>,
) -> ModuleInterface {
    let ModuleRef::Lucid(module) = module else {
        let ModuleRef::External(external) = module else {
            unreachable!()
        };
        return external.interface(db).clone();
    };
    let signature = module_signature(db, project, module);
    let index = project_index(db, project);
    let globals = project_global_scope(db, project, index);
    let params = signature
        .params
        .iter()
        .map(|param| ParamInfo {
            name: param.name.clone(),
            default: param.default.as_ref().map(|value| value.value.clone()),
            has_constraint: param.has_constraint,
        })
        .collect();
    let ports = signature
        .ports
        .iter()
        .map(|port| PortInfo {
            name: port.name.clone(),
            direction: port.direction,
            signed: port.signed,
            width: resolve_width(&port.width, env.values(db), &globals),
            sv_dims: None,
        })
        .collect();
    ModuleInterface {
        name: signature.name.clone(),
        params,
        ports,
    }
}

fn width_expr(width: &ast::SignalWidth) -> WidthExpr {
    WidthExpr {
        struct_type: width
            .struct_type()
            .map(|struct_type| struct_type.names().map(|name| name.text()).collect()),
        dimensions: width
            .array_sizes()
            .filter_map(|size| size.expr())
            .map(|expression| expression.syntax().text().to_string())
            .collect(),
    }
}

fn resolve_width(
    expression: &WidthExpr,
    env: &[(String, ExprInfo)],
    globals: &GlobalScope,
) -> Width {
    let is_struct = expression.struct_type.is_some();
    let mut width = match &expression.struct_type {
        Some(path) => globals
            .resolve_struct(path)
            .map(|struct_type| Width::Struct(struct_type.id))
            .unwrap_or(Width::Unknown),
        None => match expression.dimensions.last() {
            Some(packed_width) => resolve_dimension(packed_width, env, globals)
                .map(Width::Bits)
                .unwrap_or(Width::UnknownBits),
            None => Width::Bits(1),
        },
    };
    let array_dimensions = if is_struct {
        expression.dimensions.as_slice()
    } else {
        &expression.dimensions[..expression.dimensions.len().saturating_sub(1)]
    };
    for dimension in array_dimensions.iter().rev() {
        let size = resolve_dimension(dimension, env, globals);
        width = match size {
            Some(size) => Width::Array(size, Box::new(width)),
            None => Width::UnknownArray(Box::new(width)),
        };
    }
    width
}

fn resolve_dimension(
    source: &str,
    env: &[(String, ExprInfo)],
    globals: &GlobalScope,
) -> Option<u32> {
    let expression = parse_expression(source)?;
    let scope = ModuleEvalScope {
        params: env,
        globals,
    };
    let mut diagnostics = Vec::new();
    let result = evaluate(&expression, &scope, &mut diagnostics);
    result
        .constness
        .is_known()
        .then(|| result.value.integer())
        .flatten()
        .and_then(|value| value.to_u32())
        .filter(|size| *size > 0)
}

fn parse_expression(source: &str) -> Option<ast::Expr> {
    let parsed = parse(&format!("module m () {{\n    const VALUE = {source}\n}}\n"));
    if !parsed.errors().is_empty() {
        return None;
    }
    let module = parsed.tree().items().find_map(|item| match item {
        ast::Item::Module(module) => Some(module),
        _ => None,
    })?;
    module.body()?.stats().find_map(|stat| match stat {
        ast::Stat::Const(constant) => constant.value(),
        _ => None,
    })
}

fn project_global_scope(db: &dyn Db, project: Project, index: &ProjectIndex<'_>) -> GlobalScope {
    index
        .globals
        .first()
        .map(|(_, global)| global_scope(db, project, *global).clone())
        .unwrap_or_default()
}

struct ModuleEvalScope<'a> {
    params: &'a [(String, ExprInfo)],
    globals: &'a GlobalScope,
}

impl EvalScope for ModuleEvalScope<'_> {
    fn resolve_signal(&self, path: &[String]) -> Option<ExprInfo> {
        if path.len() == 1
            && let Some((_, value)) = self.params.iter().find(|(name, _)| name == &path[0])
        {
            return Some(value.clone());
        }
        self.globals.resolve_signal(path)
    }

    fn resolve_struct(&self, path: &[String]) -> Option<crate::value::StructType> {
        self.globals.resolve_struct(path)
    }

    fn struct_type(&self, id: u32) -> Option<crate::value::StructType> {
        self.globals.struct_type(id)
    }

    fn unresolved_signal(&self, path: &[String]) -> Option<(&'static str, String)> {
        let first = path.first()?;
        if path.len() > 1 {
            if self.globals.global_names.contains(first) {
                return Some((
                    codes::UNKNOWN_GLOBAL,
                    format!("Unknown global member '{}.{}'", first, path[1]),
                ));
            }
            if self.params.iter().any(|(name, _)| name == first) {
                return None;
            }
            if first
                .chars()
                .next()
                .is_some_and(|character| character.is_ascii_uppercase())
            {
                return Some((
                    codes::UNKNOWN_GLOBAL,
                    format!("Unknown global namespace '{first}'"),
                ));
            }
        }
        Some((codes::UNKNOWN_SIGNAL, format!("Unknown signal '{first}'")))
    }
}

fn emit_header_diagnostic(
    db: &dyn Db,
    file: alchitry_diagnostics::FileId,
    range: TextRange,
    code: &'static str,
    message: String,
    labels: Vec<Label>,
) {
    Diagnostics(Diagnostic {
        severity: Severity::Error,
        code,
        message,
        file,
        range,
        labels,
        notes: Vec::new(),
        origin: Origin::LucidSemantic,
    })
    .accumulate(db);
}

fn emit_eval_diagnostics(
    db: &dyn Db,
    file: alchitry_diagnostics::FileId,
    diagnostics: Vec<EvalDiagnostic>,
) {
    for diagnostic in diagnostics {
        Diagnostics(Diagnostic {
            severity: diagnostic.severity,
            code: diagnostic.code,
            message: diagnostic.message,
            file,
            range: diagnostic.range,
            labels: Vec::new(),
            notes: Vec::new(),
            origin: Origin::LucidSemantic,
        })
        .accumulate(db);
    }
}
