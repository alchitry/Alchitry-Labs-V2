use alchitry_diagnostics::{Diagnostic, Label, Origin, Severity};
use lucid_syntax::{ast, parse};
use num_bigint::BigInt;
use num_traits::ToPrimitive;
use salsa::Accumulator as _;
use std::collections::{HashMap, HashSet};
use text_size::TextRange;

use crate::codes;
use crate::db::{Db, Diagnostics, GlobalId, Project, SourceFile};
use crate::eval::{EvalDiagnostic, EvalScope, evaluate};
use crate::names::{is_constant_name, is_lowercase_name, is_type_name};
use crate::syntax::parse_file;
use crate::value::{BitList, Constness, ExprInfo, StructMember, StructType, Value, Width};

const DUPLICATE_GLOBAL_MEMBER: &str = "L0105";
const ENUM_WIDTH_RESERVED: &str = "L0106";

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct EnumInfo {
    pub global: String,
    pub name: String,
    pub width: u32,
    pub variants: Vec<(String, Value)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct GlobalScope {
    pub global_names: Vec<String>,
    pub constants: Vec<(Vec<String>, ExprInfo)>,
    pub enums: Vec<EnumInfo>,
    pub structs: Vec<StructType>,
    pub simulation: bool,
}

#[derive(Clone)]
struct StructMemberWidth {
    global: String,
    struct_id: u32,
    member: String,
    width: Option<StructMemberWidthExpr>,
}

#[derive(Clone)]
struct StructMemberWidthExpr {
    struct_type: Option<Vec<String>>,
    dimensions: Vec<String>,
    float: Option<crate::signature::HlsScalarType>,
    fixed: Option<(String, String)>,
    signed: bool,
}

#[derive(Clone)]
struct ConstantDefinition {
    global: String,
    name: String,
    file: SourceFile,
    expression: ast::Expr,
}

#[salsa::tracked]
pub fn global_scope<'db>(db: &'db dyn Db, project: Project, global: GlobalId<'db>) -> GlobalScope {
    global_scope_with_sim(db, project, global, false).clone()
}

#[salsa::tracked]
pub fn global_scope_with_sim<'db>(
    db: &'db dyn Db,
    project: Project,
    _global: GlobalId<'db>,
    simulation: bool,
) -> GlobalScope {
    let index = crate::index::project_index(db, project);
    let mut constants = Vec::new();
    let mut enums = Vec::new();
    let mut structs = Vec::new();
    let mut constant_definitions = Vec::new();
    let mut struct_member_widths = Vec::new();
    let global_names: Vec<_> = index.globals.iter().map(|(name, _)| name.clone()).collect();
    let mut seen_names =
        HashMap::<(String, String), (alchitry_diagnostics::FileId, TextRange)>::new();

    for (global_name, global_id) in &index.globals {
        let file = global_id.file(db);
        let parsed = parse_file(db, file);
        for item in parsed.tree().items() {
            let ast::Item::Global(global) = item else {
                continue;
            };
            if global.name().is_none_or(|name| name.text() != *global_name) {
                continue;
            }
            for stat in global.stats() {
                match stat {
                    ast::GlobalStat::Const(constant) => {
                        let Some(name) = constant.name() else {
                            continue;
                        };
                        let name_text = name.text();
                        let range = name.syntax().text_range();
                        if !is_constant_name(&name_text) {
                            emit_global_diag(
                                db,
                                file.id(db),
                                range,
                                codes::GLOBAL_NAME_CASE,
                                format!(
                                    "Global constant '{name_text}' must be SCREAMING_SNAKE_CASE (uppercase letters, digits, and underscores)."
                                ),
                                Vec::new(),
                            );
                        }
                        if let Some((previous_file, previous_range)) = seen_names.insert(
                            (global_name.clone(), name_text.clone()),
                            (file.id(db), range),
                        ) {
                            emit_global_diag(
                                db,
                                file.id(db),
                                range,
                                DUPLICATE_GLOBAL_MEMBER,
                                format!(
                                    "Duplicate member '{name_text}' in global '{global_name}'. Rename or remove one of the declarations."
                                ),
                                vec![Label {
                                    file: previous_file,
                                    range: previous_range,
                                    message: "previously declared here".to_owned(),
                                }],
                            );
                        }
                        if let Some(expression) = constant.value() {
                            constant_definitions.push(ConstantDefinition {
                                global: global_name.clone(),
                                name: name_text,
                                file,
                                expression,
                            });
                        }
                    }
                    ast::GlobalStat::Enum(enum_dec) => {
                        let Some(name) = enum_dec.name() else {
                            continue;
                        };
                        let enum_name = name.text();
                        if !is_type_name(&enum_name) {
                            emit_global_diag(
                                db,
                                file.id(db),
                                name.syntax().text_range(),
                                codes::GLOBAL_NAME_CASE,
                                format!(
                                    "Enum name '{enum_name}' must be PascalCase (start with an uppercase letter and contain at least one lowercase letter, e.g. 'State')."
                                ),
                                Vec::new(),
                            );
                        }
                        if seen_names
                            .insert(
                                (global_name.clone(), enum_name.clone()),
                                (file.id(db), name.syntax().text_range()),
                            )
                            .is_some()
                        {
                            emit_global_diag(
                                db,
                                file.id(db),
                                name.syntax().text_range(),
                                DUPLICATE_GLOBAL_MEMBER,
                                format!(
                                    "Duplicate member '{enum_name}' in global '{global_name}'. Rename or remove one of the declarations."
                                ),
                                Vec::new(),
                            );
                        }
                        let variants: Vec<_> = enum_dec.variants().collect();
                        let width = enum_width(variants.len());
                        let mut values = Vec::new();
                        let mut seen_variants = HashMap::new();
                        for (index, variant) in variants.iter().enumerate() {
                            let variant_name = variant.text();
                            let variant_range = variant.syntax().text_range();
                            if variant_name == "WIDTH" {
                                emit_global_diag(
                                    db,
                                    file.id(db),
                                    variant_range,
                                    ENUM_WIDTH_RESERVED,
                                    "'WIDTH' is a reserved built-in member on enums. Rename this enum member.".to_owned(),
                                    Vec::new(),
                                );
                            }
                            if !is_constant_name(&variant_name) {
                                emit_global_diag(
                                    db,
                                    file.id(db),
                                    variant_range,
                                    codes::GLOBAL_NAME_CASE,
                                    format!(
                                        "Enum member '{variant_name}' must be SCREAMING_SNAKE_CASE (uppercase letters, digits, and underscores)."
                                    ),
                                    Vec::new(),
                                );
                            }
                            if let Some(previous_range) =
                                seen_variants.insert(variant_name.clone(), variant_range)
                            {
                                emit_global_diag(
                                    db,
                                    file.id(db),
                                    variant_range,
                                    DUPLICATE_GLOBAL_MEMBER,
                                    format!(
                                        "Duplicate enum member '{variant_name}' in enum '{enum_name}'. Rename or remove the duplicate."
                                    ),
                                    vec![Label {
                                        file: file.id(db),
                                        range: previous_range,
                                        message: "previously declared here".to_owned(),
                                    }],
                                );
                            }
                            let value = Value::Bits(BitList::from_bigint(
                                &BigInt::from(index),
                                width,
                                false,
                            ));
                            values.push((variant_name.clone(), value.clone()));
                            constants.push((
                                vec![global_name.clone(), enum_name.clone(), variant_name],
                                ExprInfo::new(value, Constness::Constant),
                            ));
                        }
                        let width_value = Value::Bits(BitList::from_bigint(
                            &BigInt::from(width),
                            BitList::minimum_bits(&BigInt::from(width)),
                            false,
                        ));
                        constants.push((
                            vec![global_name.clone(), enum_name.clone(), "WIDTH".to_owned()],
                            ExprInfo::new(width_value, Constness::Constant),
                        ));
                        enums.push(EnumInfo {
                            global: global_name.clone(),
                            name: enum_name,
                            width,
                            variants: values,
                        });
                    }
                    ast::GlobalStat::Struct(struct_dec) => {
                        let Some(name) = struct_dec.name() else {
                            continue;
                        };
                        let struct_name = name.text();
                        if !is_lowercase_name(&struct_name) {
                            emit_global_diag(
                                db,
                                file.id(db),
                                name.syntax().text_range(),
                                codes::MODULE_NAME_CASE,
                                format!(
                                    "Struct name '{struct_name}' must start with a lowercase letter (snake_case)."
                                ),
                                Vec::new(),
                            );
                        }
                        let key = (global_name.clone(), struct_name.clone());
                        if let Some((previous_file, previous_range)) =
                            seen_names.insert(key, (file.id(db), name.syntax().text_range()))
                        {
                            emit_global_diag(
                                db,
                                file.id(db),
                                name.syntax().text_range(),
                                DUPLICATE_GLOBAL_MEMBER,
                                format!(
                                    "Duplicate member '{struct_name}' in global '{global_name}'. Rename or remove one of the declarations."
                                ),
                                vec![Label {
                                    file: previous_file,
                                    range: previous_range,
                                    message: "previously declared here".to_owned(),
                                }],
                            );
                        }
                        let id = u32::try_from(structs.len() + 1).unwrap_or(u32::MAX);
                        let mut members = Vec::new();
                        let mut seen_members = HashMap::new();
                        for member in struct_dec.members() {
                            let Some(member_name) = member.name() else {
                                continue;
                            };
                            let member_text = member_name.text();
                            let member_range = member_name.syntax().text_range();
                            if !is_lowercase_name(&member_text) {
                                emit_global_diag(
                                    db,
                                    file.id(db),
                                    member_range,
                                    codes::MODULE_NAME_CASE,
                                    format!(
                                        "Struct member '{member_text}' must start with a lowercase letter (snake_case)."
                                    ),
                                    Vec::new(),
                                );
                            }
                            if let Some(previous_range) =
                                seen_members.insert(member_text.clone(), member_range)
                            {
                                emit_global_diag(
                                    db,
                                    file.id(db),
                                    member_range,
                                    DUPLICATE_GLOBAL_MEMBER,
                                    format!(
                                        "Duplicate struct member '{member_text}' in struct '{struct_name}'. Rename or remove the duplicate."
                                    ),
                                    vec![Label {
                                        file: file.id(db),
                                        range: previous_range,
                                        message: "previously declared here".to_owned(),
                                    }],
                                );
                            }
                            let signed = member.is_signed() || member.float_type().is_some();
                            let float = member
                                .float_type()
                                .and_then(|ft| ft.kind())
                                .map(crate::signature::HlsScalarType::from_float_kind);
                            let fixed = member.fixed_type().and_then(|ft| {
                                Some((
                                    ft.int_bits()?.syntax().text().to_string(),
                                    ft.frac_bits()?.syntax().text().to_string(),
                                ))
                            });
                            let initial_width = float
                                .map(|s| Width::Bits(s.total_bits()))
                                .unwrap_or(Width::Bits(1));
                            members.push(StructMember {
                                name: member_text.clone(),
                                width: initial_width,
                                signed,
                                scalar: float,
                            });
                            struct_member_widths.push(StructMemberWidth {
                                global: global_name.clone(),
                                struct_id: id,
                                member: member_text,
                                width: Some(StructMemberWidthExpr {
                                    struct_type: member.width().and_then(|w| {
                                        w.struct_type()
                                            .map(|ty| ty.names().map(|name| name.text()).collect())
                                    }),
                                    dimensions: member
                                        .width()
                                        .map(|w| {
                                            w.array_sizes()
                                                .filter_map(|size| size.expr())
                                                .map(|expression| {
                                                    expression.syntax().text().to_string()
                                                })
                                                .collect()
                                        })
                                        .unwrap_or_default(),
                                    float,
                                    fixed,
                                    signed,
                                }),
                            });
                        }
                        structs.push(StructType {
                            id,
                            name: format!("{global_name}.{struct_name}"),
                            members,
                        });
                    }
                }
            }
        }
    }

    let mut result = GlobalScope {
        global_names,
        constants,
        enums,
        structs,
        simulation,
    };
    let mut unresolved_members: Vec<_> = struct_member_widths
        .into_iter()
        .filter(|member| member.width.is_some())
        .collect();
    let mut unresolved: Vec<_> = constant_definitions;
    let max_iterations = unresolved.len() + unresolved_members.len() + 1;
    for _ in 0..max_iterations {
        let mut changed = false;

        // Resolve struct member widths whose dimensions are already known so struct constants
        // evaluate against real member widths instead of placeholder 1-bit widths.
        let mut next_members = Vec::new();
        for member_width in unresolved_members {
            let Some(width_expr) = member_width.width.as_ref() else {
                continue;
            };
            let scope = GlobalEvalScope {
                global: &member_width.global,
                values: &result,
            };
            let has_explicit_base = width_expr.struct_type.is_some()
                || width_expr.float.is_some()
                || width_expr.fixed.is_some();
            let mut complete = true;
            let (mut width, scalar) = if let Some(path) = &width_expr.struct_type {
                match scope.resolve_struct(path) {
                    Some(struct_type) => (Width::Struct(struct_type.id), None),
                    None => {
                        complete = false;
                        (Width::Unknown, None)
                    }
                }
            } else if let Some(float_scalar) = width_expr.float {
                (Width::Bits(float_scalar.total_bits()), Some(float_scalar))
            } else if let Some((int_src, frac_src)) = &width_expr.fixed {
                match (
                    evaluate_global_nonneg(int_src, &scope),
                    evaluate_global_nonneg(frac_src, &scope),
                ) {
                    (Some(i), Some(f)) if i.saturating_add(f) > 0 => (
                        Width::Bits(i + f),
                        Some(crate::signature::HlsScalarType::Fixed {
                            int_bits: i,
                            frac_bits: f,
                            signed: width_expr.signed,
                        }),
                    ),
                    _ => {
                        complete = false;
                        (Width::UnknownBits, None)
                    }
                }
            } else {
                match width_expr.dimensions.last() {
                    Some(packed_width) => match evaluate_global_dimension(packed_width, &scope) {
                        Some(size) => (
                            Width::Bits(size),
                            Some(crate::signature::HlsScalarType::Int {
                                width: size,
                                signed: width_expr.signed,
                            }),
                        ),
                        None => {
                            complete = false;
                            (Width::UnknownBits, None)
                        }
                    },
                    None => (
                        Width::Bits(1),
                        Some(crate::signature::HlsScalarType::Int {
                            width: 1,
                            signed: width_expr.signed,
                        }),
                    ),
                }
            };
            let array_dimensions = if has_explicit_base {
                width_expr.dimensions.as_slice()
            } else {
                &width_expr.dimensions[..width_expr.dimensions.len().saturating_sub(1)]
            };
            for dimension in array_dimensions.iter().rev() {
                width = match evaluate_global_dimension(dimension, &scope) {
                    Some(size) => Width::Array(size, Box::new(width)),
                    None => {
                        complete = false;
                        Width::UnknownArray(Box::new(width))
                    }
                };
            }
            if let Some(struct_type) = result
                .structs
                .iter_mut()
                .find(|struct_type| struct_type.id == member_width.struct_id)
                && let Some(member) = struct_type
                    .members
                    .iter_mut()
                    .find(|member| member.name == member_width.member)
                && (member.width != width || member.scalar != scalar)
            {
                member.width = width;
                member.scalar = scalar;
                changed = true;
            }
            if !complete {
                next_members.push(member_width);
            }
        }
        unresolved_members = next_members;

        let pending_struct_ids: HashSet<u32> = unresolved_members
            .iter()
            .map(|member| member.struct_id)
            .collect();
        let mut next = Vec::new();
        for definition in unresolved {
            // Defer struct constants whose target struct still has unresolved member widths.
            if matches!(definition.expression, ast::Expr::StructConst(_))
                && !pending_struct_ids.is_empty()
            {
                next.push(definition);
                continue;
            }
            let scope = GlobalEvalScope {
                global: &definition.global,
                values: &result,
            };
            let mut diagnostics = Vec::new();
            let value = evaluate(&definition.expression, &scope, &mut diagnostics);
            if value.constness.is_known() && !value.is_poisoned() {
                for diagnostic in diagnostics {
                    emit_eval_diagnostic(db, definition.file.id(db), diagnostic);
                }
                let path = vec![definition.global.clone(), definition.name.clone()];
                result.constants.push((path, value.clone()));
                changed = true;
            } else {
                next.push(definition);
            }
        }
        unresolved = next;
        if !changed || (unresolved.is_empty() && unresolved_members.is_empty()) {
            break;
        }
    }
    // Emit diagnostics once for any constants that remained unresolved after fixed-point iteration.
    for definition in unresolved {
        let scope = GlobalEvalScope {
            global: &definition.global,
            values: &result,
        };
        let mut diagnostics = Vec::new();
        let value = evaluate(&definition.expression, &scope, &mut diagnostics);
        for diagnostic in diagnostics {
            emit_eval_diagnostic(db, definition.file.id(db), diagnostic);
        }
        if value.constness.is_known() && !value.is_poisoned() {
            let path = vec![definition.global.clone(), definition.name.clone()];
            result.constants.push((path, value));
        }
    }
    result
}

fn evaluate_global_dimension(source: &str, scope: &GlobalEvalScope<'_>) -> Option<u32> {
    evaluate_global_nonneg(source, scope).filter(|size| *size > 0)
}

fn evaluate_global_nonneg(source: &str, scope: &GlobalEvalScope<'_>) -> Option<u32> {
    let expression = parse_global_expression(source)?;
    let mut diagnostics = Vec::new();
    let value = evaluate(&expression, scope, &mut diagnostics);
    value
        .constness
        .is_known()
        .then(|| value.value.integer())
        .flatten()
        .and_then(|value| value.to_u32())
}

impl EvalScope for GlobalScope {
    fn resolve_signal(&self, path: &[String]) -> Option<ExprInfo> {
        self.constants
            .iter()
            .find_map(|(candidate, value)| (candidate == path).then(|| value.clone()))
    }

    fn resolve_struct(&self, path: &[String]) -> Option<StructType> {
        let joined = path.join(".");
        self.structs.iter().find(|ty| ty.name == joined).cloned()
    }

    fn struct_type(&self, id: u32) -> Option<StructType> {
        self.structs.iter().find(|ty| ty.id == id).cloned()
    }

    fn is_sim(&self) -> bool {
        self.simulation
    }
}

struct GlobalEvalScope<'a> {
    global: &'a str,
    values: &'a GlobalScope,
}

impl EvalScope for GlobalEvalScope<'_> {
    fn resolve_signal(&self, path: &[String]) -> Option<ExprInfo> {
        if path
            .first()
            .is_some_and(|head| self.values.global_names.contains(head))
        {
            return self.values.resolve_signal(path);
        }
        let mut qualified = vec![self.global.to_owned()];
        qualified.extend(path.iter().cloned());
        self.values.resolve_signal(&qualified)
    }

    fn resolve_struct(&self, path: &[String]) -> Option<StructType> {
        if path
            .first()
            .is_some_and(|head| self.values.global_names.contains(head))
        {
            return self.values.resolve_struct(path);
        }
        let mut qualified = vec![self.global.to_owned()];
        qualified.extend(path.iter().cloned());
        self.values.resolve_struct(&qualified)
    }

    fn struct_type(&self, id: u32) -> Option<StructType> {
        self.values.struct_type(id)
    }

    fn is_sim(&self) -> bool {
        self.values.is_sim()
    }
}

fn enum_width(variants: usize) -> u32 {
    let maximum = variants.saturating_sub(1);
    usize::BITS.saturating_sub(maximum.leading_zeros()).max(1)
}

fn parse_global_expression(source: &str) -> Option<ast::Expr> {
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

fn emit_global_diag(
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

fn emit_eval_diagnostic(
    db: &dyn Db,
    file: alchitry_diagnostics::FileId,
    diagnostic: EvalDiagnostic,
) {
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
