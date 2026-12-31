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
use crate::eval::{EvalDiagnostic, EvalScope, Evaluator, evaluate};
use crate::global::{GlobalScope, global_scope_with_sim};
use crate::index::{ProjectIndex, project_index};
use crate::names::{is_lowercase_name, is_parameter_name};
use crate::syntax::parse_file;
use crate::value::{Constness, ExprInfo, Width};

const DUPLICATE_HEADER_NAME: &str = "L0108";
const DEFAULT_CONSTRAINT: &str = "L0109";

#[salsa::tracked]
pub fn module_header(db: &dyn Db, file: crate::db::SourceFile, name: String) -> String {
    let parsed = parse_file(db, file);
    for item in parsed.tree().items() {
        match item {
            ast::Item::Module(module)
                if module
                    .name()
                    .is_some_and(|module_name| module_name.text() == name) =>
            {
                let Some(body) = module.body() else {
                    return String::new();
                };
                let module_range = module.syntax().text_range();
                let body_start = u32::from(body.syntax().text_range().start())
                    .saturating_sub(u32::from(module_range.start()))
                    as usize;
                return module
                    .syntax()
                    .text()
                    .to_string()
                    .get(..body_start)
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
            }
            ast::Item::HlsModule(module)
                if module
                    .name()
                    .is_some_and(|module_name| module_name.text() == name) =>
            {
                let Some(body) = module.body() else {
                    return String::new();
                };
                let module_range = module.syntax().text_range();
                let body_start = u32::from(body.syntax().text_range().start())
                    .saturating_sub(u32::from(module_range.start()))
                    as usize;
                return module
                    .syntax()
                    .text()
                    .to_string()
                    .get(..body_start)
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
            }
            _ => {}
        }
    }
    String::new()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub enum ModuleKind {
    Rtl,
    HlsModule,
    HlsPipeline,
}

impl ModuleKind {
    pub const fn is_hls(self) -> bool {
        matches!(self, Self::HlsModule | Self::HlsPipeline)
    }
}

/// Extensible scalar numeric representation for HLS values.
///
/// Designed as a tagged enum so Milestone 6 (`Float { exp_bits, mant_bits }`)
/// can be added without refactoring the analyzer or IR.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub enum HlsScalarType {
    Int {
        width: u32,
        signed: bool,
    },
    Fixed {
        int_bits: u32,
        frac_bits: u32,
        signed: bool,
    },
    Float {
        exp_bits: u8,
        mant_bits: u8,
    },
}

impl HlsScalarType {
    pub const FLOAT32: Self = Self::Float {
        exp_bits: 8,
        mant_bits: 23,
    };
    pub const FLOAT16: Self = Self::Float {
        exp_bits: 5,
        mant_bits: 10,
    };
    pub const BFLOAT16: Self = Self::Float {
        exp_bits: 8,
        mant_bits: 7,
    };

    pub const fn from_float_kind(kind: ast::FloatKind) -> Self {
        Self::Float {
            exp_bits: kind.exp_bits(),
            mant_bits: kind.mant_bits(),
        }
    }

    pub const fn total_bits(self) -> u32 {
        match self {
            Self::Int { width, .. } => width,
            Self::Fixed {
                int_bits,
                frac_bits,
                ..
            } => int_bits.saturating_add(frac_bits),
            Self::Float {
                exp_bits,
                mant_bits,
            } => 1 + (exp_bits as u32) + (mant_bits as u32),
        }
    }

    pub const fn is_signed(self) -> bool {
        match self {
            Self::Int { signed, .. } | Self::Fixed { signed, .. } => signed,
            Self::Float { .. } => true,
        }
    }

    pub const fn is_float(self) -> bool {
        matches!(self, Self::Float { .. })
    }

    pub const fn float_name(self) -> Option<&'static str> {
        match self {
            Self::Float {
                exp_bits: 8,
                mant_bits: 23,
            } => Some("float32"),
            Self::Float {
                exp_bits: 5,
                mant_bits: 10,
            } => Some("float16"),
            Self::Float {
                exp_bits: 8,
                mant_bits: 7,
            } => Some("bfloat16"),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub enum HlsPortKind {
    Standard,
    Stream,
    Mem,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct FixedWidthExpr {
    pub int_bits: String,
    pub frac_bits: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct HlsAttributes {
    pub backpressure: bool,
    pub target_ii: Option<u32>,
    pub target_freq_hz: Option<u64>,
    /// Clock routing margin stored in basis points (e.g. `0.25` -> `2500`).
    pub clock_margin_bps: Option<u32>,
    pub share: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct ParamSignature {
    pub name: String,
    pub default: Option<ExprInfo>,
    pub default_expr: Option<String>,
    pub test_only: bool,
    pub has_constraint: bool,
    pub constraint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct WidthExpr {
    pub struct_type: Option<Vec<String>>,
    pub dimensions: Vec<String>,
    pub fixed: Option<FixedWidthExpr>,
    pub float: Option<(u8, u8)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct PortSignature {
    pub name: String,
    pub direction: Direction,
    pub signed: bool,
    pub hls_kind: HlsPortKind,
    pub width: WidthExpr,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct ModuleSignature {
    pub name: String,
    pub kind: ModuleKind,
    pub hls_attrs: HlsAttributes,
    pub params: Vec<ParamSignature>,
    pub ports: Vec<PortSignature>,
}

enum AnyModuleAst {
    Rtl(ast::Module),
    Hls(ast::HlsModule),
}

impl AnyModuleAst {
    fn kind(&self) -> ModuleKind {
        match self {
            Self::Rtl(_) => ModuleKind::Rtl,
            Self::Hls(hls) => match hls.kind() {
                ast::HlsKind::Module => ModuleKind::HlsModule,
                ast::HlsKind::Pipeline => ModuleKind::HlsPipeline,
            },
        }
    }

    fn param_list(&self) -> Option<ast::ParamList> {
        match self {
            Self::Rtl(m) => m.param_list(),
            Self::Hls(m) => m.param_list(),
        }
    }

    fn port_list(&self) -> Option<ast::PortList> {
        match self {
            Self::Rtl(m) => m.port_list(),
            Self::Hls(m) => m.port_list(),
        }
    }
}

#[salsa::tracked]
pub fn module_signature<'db>(
    db: &'db dyn Db,
    project: Project,
    module: ModuleId<'db>,
) -> ModuleSignature {
    module_signature_with_sim(db, project, module, false).clone()
}

#[salsa::tracked]
pub fn module_signature_with_sim<'db>(
    db: &'db dyn Db,
    project: Project,
    module: ModuleId<'db>,
    simulation: bool,
) -> ModuleSignature {
    let file = module.file(db);
    let header = module_header(db, file, module.name(db).clone());
    let parsed = parse(&format!("{} {{ }}", header.as_str()));
    let Some(ast_module) = parsed.tree().items().find_map(|item| match item {
        ast::Item::Module(ast_module) => Some(AnyModuleAst::Rtl(ast_module)),
        ast::Item::HlsModule(ast_module) => Some(AnyModuleAst::Hls(ast_module)),
        ast::Item::Global(_) => None,
    }) else {
        return ModuleSignature {
            name: module.name(db).clone(),
            kind: ModuleKind::Rtl,
            hls_attrs: HlsAttributes::default(),
            params: Vec::new(),
            ports: Vec::new(),
        };
    };
    let index = project_index(db, project);
    let globals = project_global_scope(db, project, index, simulation);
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
            Some(AnyModuleAst::Rtl(ast_module))
        }
        ast::Item::HlsModule(ast_module)
            if ast_module
                .name()
                .is_some_and(|name| name.text() == *module.name(db)) =>
        {
            Some(AnyModuleAst::Hls(ast_module))
        }
        _ => None,
    }) else {
        return;
    };
    let index = project_index(db, project);
    let globals = project_global_scope(db, project, index, false);
    let _ = build_module_signature(db, file, module.name(db), &ast_module, &globals, true);
}

fn build_module_signature(
    db: &dyn Db,
    file: crate::db::SourceFile,
    module_name: &str,
    ast_module: &AnyModuleAst,
    globals: &GlobalScope,
    emit_diagnostics: bool,
) -> ModuleSignature {
    let kind = ast_module.kind();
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
                        "Parameter '{name_text}' must be SCREAMING_SNAKE_CASE (uppercase letters, digits, and underscores)."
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
                    format!(
                        "Duplicate parameter '{name_text}'. Rename or remove one of the parameter declarations."
                    ),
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
                            "Default value for parameter '{name_text}' does not satisfy its constraint '{}'. Update the default value or adjust the constraint.",
                            constraint.syntax().text()
                        ),
                        Vec::new(),
                    );
                }
            }
            let default_expr = param
                .default()
                .and_then(|default| default.expr())
                .map(|expression| expression.syntax().text().to_string());
            let constraint = param
                .constraint()
                .and_then(|constraint| constraint.expr())
                .map(|expression| expression.syntax().text().to_string());
            params.push(ParamSignature {
                name: name_text,
                default,
                default_expr,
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

    let hls_attrs = match ast_module {
        AnyModuleAst::Hls(hls) => {
            let scope = ModuleEvalScope {
                params: &param_values,
                globals,
            };
            parse_module_hls_attributes(
                db,
                file.id(db),
                kind,
                hls.attributes(),
                &scope,
                emit_diagnostics,
            )
        }
        AnyModuleAst::Rtl(_) => HlsAttributes::default(),
    };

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
                    format!(
                        "Port name '{name_text}' must start with a lowercase letter (snake_case)."
                    ),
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
                    format!(
                        "Duplicate port '{name_text}'. Rename or remove one of the port declarations."
                    ),
                    vec![Label {
                        file: file.id(db),
                        range: previous_range,
                        message: "previously declared here".to_owned(),
                    }],
                );
            }
            let hls_kind = if port.is_mem() {
                HlsPortKind::Mem
            } else if port.is_stream() {
                HlsPortKind::Stream
            } else {
                HlsPortKind::Standard
            };
            let direction = match port.direction().and_then(|direction| direction.token()) {
                Some(token) if token.kind() == lucid_syntax::SyntaxKind::OUTPUT_KW => {
                    Direction::Output
                }
                Some(token) if token.kind() == lucid_syntax::SyntaxKind::INOUT_KW => {
                    Direction::InOut
                }
                _ => Direction::Input,
            };
            let fixed = port.fixed_type().and_then(|ft| {
                Some(FixedWidthExpr {
                    int_bits: ft.int_bits()?.syntax().text().to_string(),
                    frac_bits: ft.frac_bits()?.syntax().text().to_string(),
                })
            });
            let float = port
                .float_type()
                .and_then(|ft| ft.kind())
                .map(|kind| (kind.exp_bits(), kind.mant_bits()));
            let mut width = port
                .width()
                .map(|width| width_expr(&width))
                .unwrap_or(WidthExpr {
                    struct_type: None,
                    dimensions: Vec::new(),
                    fixed: None,
                    float: None,
                });
            width.fixed = fixed;
            width.float = float;
            if emit_diagnostics && hls_kind == HlsPortKind::Mem {
                let has_element_type =
                    width.fixed.is_some() || width.float.is_some() || width.struct_type.is_some();
                let min_dims = if has_element_type { 1 } else { 2 };
                if width.dimensions.len() < min_dims {
                    emit_header_diagnostic(
                        db,
                        file.id(db),
                        range,
                        codes::HLS_INVALID_MEM_PORT,
                        if has_element_type {
                            format!(
                                "Memory port '{name_text}' must specify an entry count '[ENTRIES]' (e.g. 'mem {name_text}[256]')."
                            )
                        } else {
                            format!(
                                "Memory port '{name_text}' must specify both depth and element width '[ENTRIES][WIDTH]' (e.g. 'mem {name_text}[256][16]')."
                            )
                        },
                        Vec::new(),
                    );
                }
            }
            ports.push(PortSignature {
                name: name_text,
                direction,
                signed: port.is_signed() || float.is_some(),
                hls_kind,
                width,
            });
        }
    }
    ModuleSignature {
        name: module_name.to_owned(),
        kind,
        hls_attrs,
        params,
        ports,
    }
}

pub(crate) fn parse_module_hls_attributes(
    db: &dyn Db,
    file: alchitry_diagnostics::FileId,
    kind: ModuleKind,
    attrs: impl Iterator<Item = ast::Attribute>,
    scope: &dyn EvalScope,
    emit_diagnostics: bool,
) -> HlsAttributes {
    let mut parsed = HlsAttributes::default();
    for attr in attrs {
        let Some(name_node) = attr.name() else {
            continue;
        };
        let name = name_node.text();
        let range = attr.syntax().text_range();
        let args: Vec<_> = attr.args().collect();
        match name.as_str() {
            "backpressure" => {
                if emit_diagnostics && kind != ModuleKind::HlsPipeline {
                    emit_header_diagnostic(
                        db,
                        file,
                        range,
                        codes::HLS_INVALID_ATTRIBUTE,
                        "Attribute '#[backpressure]' is only valid on 'hls pipeline' modules. Remove it or change this declaration to 'hls pipeline'."
                            .to_owned(),
                        Vec::new(),
                    );
                }
                if emit_diagnostics && !args.is_empty() {
                    emit_header_diagnostic(
                        db,
                        file,
                        range,
                        codes::HLS_INVALID_ATTRIBUTE,
                        "Attribute '#[backpressure]' does not take arguments. Write '#[backpressure]' without parentheses."
                            .to_owned(),
                        Vec::new(),
                    );
                }
                parsed.backpressure = true;
            }
            "ii" => {
                if let Some(ii) =
                    parse_positive_int_attr(db, file, range, "ii", &args, scope, emit_diagnostics)
                {
                    parsed.target_ii = Some(ii);
                }
            }
            "pipeline" => {
                for arg in &args {
                    let key = arg.name().map(|n| n.text());
                    match key.as_deref() {
                        Some("ii") => {
                            if let Some(val) = arg.value()
                                && let Some(ii) = eval_positive_u32(&val, scope)
                            {
                                parsed.target_ii = Some(ii);
                            } else if emit_diagnostics {
                                emit_header_diagnostic(
                                    db,
                                    file,
                                    arg.syntax().text_range(),
                                    codes::HLS_INVALID_ATTRIBUTE,
                                    "Attribute argument 'ii' must be a positive constant integer >= 1 (e.g. 'ii = 1')."
                                        .to_owned(),
                                    Vec::new(),
                                );
                            }
                        }
                        Some("depth") => {
                            if let Some(val) = arg.value()
                                && eval_positive_u32(&val, scope).is_some()
                            {
                            } else if emit_diagnostics {
                                emit_header_diagnostic(
                                    db,
                                    file,
                                    arg.syntax().text_range(),
                                    codes::HLS_INVALID_ATTRIBUTE,
                                    "Attribute argument 'depth' must be a positive constant integer >= 1 (e.g. 'depth = 4')."
                                        .to_owned(),
                                    Vec::new(),
                                );
                            }
                        }
                        _ if emit_diagnostics => {
                            emit_header_diagnostic(
                                db,
                                file,
                                arg.syntax().text_range(),
                                codes::HLS_INVALID_ATTRIBUTE,
                                format!(
                                    "Unknown '#[pipeline(...)]' argument '{}'. Supported arguments are 'ii = <int>' and 'depth = <int>'.",
                                    key.as_deref().unwrap_or("<positional>")
                                ),
                                Vec::new(),
                            );
                        }
                        _ => {}
                    }
                }
            }
            "target_freq" => {
                if let Some(hz) =
                    parse_target_freq_attr(db, file, range, &args, scope, emit_diagnostics)
                {
                    parsed.target_freq_hz = Some(hz);
                }
            }
            "clock_margin" => {
                if let Some(bps) = parse_clock_margin_attr(db, file, range, &args, emit_diagnostics)
                {
                    parsed.clock_margin_bps = Some(bps);
                }
            }
            "share" => {
                if let Some(flag) =
                    parse_bool_attr(db, file, range, "share", &args, scope, emit_diagnostics)
                {
                    parsed.share = Some(flag);
                }
            }
            _ => {
                if emit_diagnostics {
                    emit_header_diagnostic(
                        db,
                        file,
                        range,
                        codes::HLS_INVALID_ATTRIBUTE,
                        format!(
                            "Unknown HLS attribute '#[{name}]'. Supported attributes are '#[backpressure]', '#[ii(...)]', '#[pipeline(...)]', '#[target_freq(...)]', '#[clock_margin(...)]', and '#[share(...)]'."
                        ),
                        Vec::new(),
                    );
                }
            }
        }
    }
    parsed
}

pub(crate) fn eval_positive_u32(expr: &ast::Expr, scope: &dyn EvalScope) -> Option<u32> {
    let mut diagnostics = Vec::new();
    let result = Evaluator::new(scope, &mut diagnostics).evaluate(expr);
    result
        .constness
        .is_known()
        .then(|| result.value.integer())
        .flatten()
        .and_then(|v| v.to_u32())
        .filter(|v| *v > 0)
}

pub(crate) fn parse_positive_int_attr(
    db: &dyn Db,
    file: alchitry_diagnostics::FileId,
    range: TextRange,
    name: &str,
    args: &[ast::AttrArg],
    scope: &dyn EvalScope,
    emit_diagnostics: bool,
) -> Option<u32> {
    if args.len() != 1 || args[0].name().is_some() {
        if emit_diagnostics {
            emit_header_diagnostic(
                db,
                file,
                range,
                codes::HLS_INVALID_ATTRIBUTE,
                format!(
                    "Attribute '#[{name}(...)]' expects a single positive integer argument >= 1 (e.g. '#[{name}(1)]')."
                ),
                Vec::new(),
            );
        }
        return None;
    }
    let value = args[0]
        .value()
        .and_then(|expr| eval_positive_u32(&expr, scope));
    if value.is_none() && emit_diagnostics {
        emit_header_diagnostic(
            db,
            file,
            range,
            codes::HLS_INVALID_ATTRIBUTE,
            format!("Attribute '#[{name}(...)]' value must be a positive constant integer >= 1."),
            Vec::new(),
        );
    }
    value
}

fn parse_target_freq_attr(
    db: &dyn Db,
    file: alchitry_diagnostics::FileId,
    range: TextRange,
    args: &[ast::AttrArg],
    scope: &dyn EvalScope,
    emit_diagnostics: bool,
) -> Option<u64> {
    if args.len() != 1 || args[0].name().is_some() {
        if emit_diagnostics {
            emit_header_diagnostic(
                db,
                file,
                range,
                codes::HLS_INVALID_ATTRIBUTE,
                "Attribute '#[target_freq(...)]' expects a frequency in Hz (e.g. 125_000_000) or string (e.g. \"125MHz\")".to_owned(),
                Vec::new(),
            );
        }
        return None;
    }
    let expr = args[0].value()?;
    if let ast::Expr::Literal(lit) = &expr
        && let Some(token) = lit.token()
        && token.kind() == lucid_syntax::SyntaxKind::STRING
    {
        let raw = token.text().trim_matches('"').trim();
        if let Some(hz) = parse_frequency_string(raw) {
            return Some(hz);
        }
        if emit_diagnostics {
            emit_header_diagnostic(
                db,
                file,
                range,
                codes::HLS_INVALID_ATTRIBUTE,
                format!(
                    "Invalid frequency '{raw}' in '#[target_freq(...)]'. Use a positive number with a unit such as \"100MHz\" or \"50kHz\", or an integer in Hz."
                ),
                Vec::new(),
            );
        }
        return None;
    }
    let mut diagnostics = Vec::new();
    let result = Evaluator::new(scope, &mut diagnostics).evaluate(&expr);
    let hz = result
        .constness
        .is_known()
        .then(|| result.value.integer())
        .flatten()
        .and_then(|v| v.to_u64())
        .filter(|v| *v > 0);
    if hz.is_none() && emit_diagnostics {
        emit_header_diagnostic(
            db,
            file,
            range,
            codes::HLS_INVALID_ATTRIBUTE,
            "Attribute '#[target_freq(...)]' must be a positive frequency (e.g. \"100MHz\" or 100_000_000)."
                .to_owned(),
            Vec::new(),
        );
    }
    hz
}

fn parse_frequency_string(raw: &str) -> Option<u64> {
    let lower = raw.to_ascii_lowercase();
    let (num_str, mult) = if let Some(prefix) = lower.strip_suffix("ghz") {
        (prefix.trim(), 1_000_000_000.0)
    } else if let Some(prefix) = lower.strip_suffix("mhz") {
        (prefix.trim(), 1_000_000.0)
    } else if let Some(prefix) = lower.strip_suffix("khz") {
        (prefix.trim(), 1_000.0)
    } else {
        let prefix = lower.strip_suffix("hz")?;
        (prefix.trim(), 1.0)
    };
    let val: f64 = num_str.replace('_', "").parse().ok()?;
    if !val.is_finite() || val <= 0.0 {
        return None;
    }
    let hz = (val * mult).round();
    (hz >= 1.0 && hz <= u64::MAX as f64).then_some(hz as u64)
}

fn parse_clock_margin_attr(
    db: &dyn Db,
    file: alchitry_diagnostics::FileId,
    range: TextRange,
    args: &[ast::AttrArg],
    emit_diagnostics: bool,
) -> Option<u32> {
    if args.len() != 1 || args[0].name().is_some() {
        if emit_diagnostics {
            emit_header_diagnostic(
                db,
                file,
                range,
                codes::HLS_INVALID_ATTRIBUTE,
                "Attribute '#[clock_margin(...)]' expects a fraction between 0.0 and 1.0 (e.g. 0.25)"
                    .to_owned(),
                Vec::new(),
            );
        }
        return None;
    }
    let raw = args[0].value()?.syntax().text().to_string();
    let val = raw.trim().parse::<f64>().ok();
    if let Some(margin) = val
        && margin > 0.0
        && margin < 1.0
    {
        return Some((margin * 10_000.0).round() as u32);
    }
    if emit_diagnostics {
        emit_header_diagnostic(
            db,
            file,
            range,
            codes::HLS_INVALID_ATTRIBUTE,
            "Attribute '#[clock_margin(...)]' must be a decimal fraction strictly between 0.0 and 1.0 (e.g. '#[clock_margin(0.25)]')."
                .to_owned(),
            Vec::new(),
        );
    }
    None
}

pub(crate) fn parse_bool_attr(
    db: &dyn Db,
    file: alchitry_diagnostics::FileId,
    range: TextRange,
    name: &str,
    args: &[ast::AttrArg],
    scope: &dyn EvalScope,
    emit_diagnostics: bool,
) -> Option<bool> {
    if args.len() != 1 || args[0].name().is_some() {
        if emit_diagnostics {
            emit_header_diagnostic(
                db,
                file,
                range,
                codes::HLS_INVALID_ATTRIBUTE,
                format!(
                    "Attribute '#[{name}(...)]' expects a single boolean argument ('true' or 'false')"
                ),
                Vec::new(),
            );
        }
        return None;
    }
    let expr = args[0].value()?;
    match expr.syntax().text().to_string().trim() {
        "true" => return Some(true),
        "false" => return Some(false),
        _ => {}
    }
    let mut diagnostics = Vec::new();
    let result = Evaluator::new(scope, &mut diagnostics).evaluate(&expr);
    if result.constness.is_known()
        && let Some(int) = result.value.integer()
    {
        if int.to_u32() == Some(0) {
            return Some(false);
        }
        if int.to_u32() == Some(1) {
            return Some(true);
        }
    }
    if emit_diagnostics {
        emit_header_diagnostic(
            db,
            file,
            range,
            codes::HLS_INVALID_ATTRIBUTE,
            format!("Attribute '#[{name}(...)]' expects 'true', 'false', 0, or 1"),
            Vec::new(),
        );
    }
    None
}

#[salsa::tracked]
pub fn default_env<'db>(db: &'db dyn Db, project: Project, module: ModuleId<'db>) -> ParamEnv<'db> {
    *default_env_with_sim(db, project, module, false)
}

#[salsa::tracked]
pub fn default_env_with_sim<'db>(
    db: &'db dyn Db,
    project: Project,
    module: ModuleId<'db>,
    simulation: bool,
) -> ParamEnv<'db> {
    let signature = module_signature_with_sim(db, project, module, simulation);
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
    module_interface_with_sim(db, project, module, env, false).clone()
}

#[salsa::tracked]
pub fn module_interface_with_sim<'db>(
    db: &'db dyn Db,
    project: Project,
    module: ModuleRef<'db>,
    env: ParamEnv<'db>,
    simulation: bool,
) -> ModuleInterface {
    let ModuleRef::Lucid(module) = module else {
        let ModuleRef::External(external) = module else {
            unreachable!()
        };
        return external.interface(db).clone();
    };
    let signature = module_signature_with_sim(db, project, module, simulation);
    let index = project_index(db, project);
    let globals = project_global_scope(db, project, index, simulation);
    let params = signature
        .params
        .iter()
        .map(|param| ParamInfo {
            name: param.name.clone(),
            has_default: param.default.is_some(),
            default: param.default.as_ref().map(|value| value.value.clone()),
            has_constraint: param.has_constraint,
        })
        .collect();
    let mut ports = Vec::new();
    if signature.kind.is_hls() {
        let mut declared_names: std::collections::HashSet<String> =
            signature.ports.iter().map(|p| p.name.clone()).collect();
        let mut push_ctrl = |name: &str, direction: Direction| {
            if declared_names.insert(name.to_owned()) {
                ports.push(PortInfo {
                    name: name.to_owned(),
                    direction,
                    signed: false,
                    width: Width::Bits(1),
                    sv_dims: None,
                    sv_unpacked_dims: Vec::new(),
                    sv_dims_default_only: false,
                });
            }
        };
        push_ctrl("clk", Direction::Input);
        push_ctrl("rst", Direction::Input);
        match signature.kind {
            ModuleKind::HlsModule => {
                push_ctrl("start", Direction::Input);
                push_ctrl("done", Direction::Output);
                push_ctrl("busy", Direction::Output);
            }
            ModuleKind::HlsPipeline => {
                push_ctrl("in_valid", Direction::Input);
                push_ctrl("out_valid", Direction::Output);
                if signature.hls_attrs.backpressure {
                    push_ctrl("in_ready", Direction::Output);
                    push_ctrl("out_ready", Direction::Input);
                }
            }
            ModuleKind::Rtl => {}
        }
    }
    for port in &signature.ports {
        if signature.kind.is_hls() && port.hls_kind == HlsPortKind::Mem {
            expand_mem_port(&mut ports, port, env.values(db), &globals);
            continue;
        }
        ports.push(PortInfo {
            name: port.name.clone(),
            direction: port.direction,
            signed: port.signed,
            width: resolve_width(&port.width, env.values(db), &globals),
            sv_dims: None,
            sv_unpacked_dims: Vec::new(),
            sv_dims_default_only: false,
        });
    }
    ModuleInterface {
        name: signature.name.clone(),
        params,
        ports,
    }
}

fn expand_mem_port(
    ports: &mut Vec<PortInfo>,
    port: &PortSignature,
    env: &[(String, ExprInfo)],
    globals: &GlobalScope,
) {
    let addr_width = port
        .width
        .dimensions
        .first()
        .and_then(|depth| resolve_dimension(depth, env, globals))
        .map(|entries| {
            let bits = if entries <= 1 {
                1
            } else {
                (u64::from(entries) - 1).ilog2() + 1
            };
            Width::Bits(bits)
        })
        .unwrap_or(Width::UnknownBits);

    let elem_width_expr = WidthExpr {
        struct_type: port.width.struct_type.clone(),
        dimensions: port.width.dimensions.get(1..).unwrap_or_default().to_vec(),
        fixed: port.width.fixed.clone(),
        float: port.width.float,
    };
    let elem_width = resolve_width(&elem_width_expr, env, globals);
    let base = &port.name;

    ports.push(PortInfo {
        name: format!("{base}_addr"),
        direction: Direction::Output,
        signed: false,
        width: addr_width,
        sv_dims: None,
        sv_unpacked_dims: Vec::new(),
        sv_dims_default_only: false,
    });
    ports.push(PortInfo {
        name: format!("{base}_rdata"),
        direction: Direction::Input,
        signed: port.signed,
        width: elem_width.clone(),
        sv_dims: None,
        sv_unpacked_dims: Vec::new(),
        sv_dims_default_only: false,
    });
    ports.push(PortInfo {
        name: format!("{base}_wdata"),
        direction: Direction::Output,
        signed: port.signed,
        width: elem_width,
        sv_dims: None,
        sv_unpacked_dims: Vec::new(),
        sv_dims_default_only: false,
    });
    ports.push(PortInfo {
        name: format!("{base}_we"),
        direction: Direction::Output,
        signed: false,
        width: Width::Bits(1),
        sv_dims: None,
        sv_unpacked_dims: Vec::new(),
        sv_dims_default_only: false,
    });
    ports.push(PortInfo {
        name: format!("{base}_ce"),
        direction: Direction::Output,
        signed: false,
        width: Width::Bits(1),
        sv_dims: None,
        sv_unpacked_dims: Vec::new(),
        sv_dims_default_only: false,
    });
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
        fixed: None,
        float: None,
    }
}

fn resolve_width(
    expression: &WidthExpr,
    env: &[(String, ExprInfo)],
    globals: &GlobalScope,
) -> Width {
    if let Some((exp_bits, mant_bits)) = expression.float {
        let mut width = Width::Bits(1 + u32::from(exp_bits) + u32::from(mant_bits));
        for dimension in expression.dimensions.iter().rev() {
            let size = resolve_dimension(dimension, env, globals);
            width = match size {
                Some(size) => Width::Array(size, Box::new(width)),
                None => Width::UnknownArray(Box::new(width)),
            };
        }
        return width;
    }
    if let Some(fixed) = &expression.fixed {
        let int_bits = resolve_nonneg_dimension(&fixed.int_bits, env, globals);
        let frac_bits = resolve_nonneg_dimension(&fixed.frac_bits, env, globals);
        let mut width = match (int_bits, frac_bits) {
            (Some(i), Some(f)) if i + f > 0 => Width::Bits(i + f),
            _ => Width::UnknownBits,
        };
        for dimension in expression.dimensions.iter().rev() {
            let size = resolve_dimension(dimension, env, globals);
            width = match size {
                Some(size) => Width::Array(size, Box::new(width)),
                None => Width::UnknownArray(Box::new(width)),
            };
        }
        return width;
    }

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

fn resolve_nonneg_dimension(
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

fn project_global_scope(
    db: &dyn Db,
    project: Project,
    index: &ProjectIndex<'_>,
    simulation: bool,
) -> GlobalScope {
    let mut scope = index
        .globals
        .first()
        .map(|(_, global)| global_scope_with_sim(db, project, *global, simulation).clone())
        .unwrap_or_default();
    scope.simulation = simulation;
    scope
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

    fn is_sim(&self) -> bool {
        self.globals.is_sim()
    }

    fn unresolved_signal(&self, path: &[String]) -> Option<(&'static str, String)> {
        let first = path.first()?;
        if path.len() > 1 {
            if self.globals.global_names.contains(first) {
                return Some((
                    codes::UNKNOWN_GLOBAL,
                    format!(
                        "Unknown member '{}' in global '{first}'. Check the spelling or declare it inside 'global {first}'.",
                        path[1]
                    ),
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
                    format!(
                        "Unknown global namespace '{first}'. Check the spelling or declare 'global {first}' in a source file."
                    ),
                ));
            }
        }
        Some((
            codes::UNKNOWN_SIGNAL,
            format!(
                "Unknown signal '{first}'. Check the spelling or declare '{first}' as a parameter or global constant."
            ),
        ))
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
