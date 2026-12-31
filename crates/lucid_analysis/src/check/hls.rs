use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
};

use alchitry_diagnostics::{Label, Severity};
use lucid_syntax::{SyntaxKind, SyntaxNode, ast, parse};
use num_bigint::BigInt;
use num_traits::ToPrimitive;
use text_size::TextRange;

use crate::codes;
use crate::db::{Db, Direction, ModuleId, ModuleRef, ParamEnv, Project};
use crate::eval::{EvalScope, Evaluator};
use crate::index::project_index;
use crate::scope::Scope;
use crate::signature::{
    HlsPortKind, HlsScalarType, ModuleKind, eval_positive_u32, module_interface_with_sim,
    module_signature_with_sim, parse_bool_attr, parse_positive_int_attr,
};
use crate::value::{BitList, Constness, ExprInfo, Value, Width};

use super::{
    CheckContext, Declaration, DeclarationType, ExpressionType, HlsInstanceInfo, INVALID_CONSTANT,
    INVALID_DIMENSIONS, INVALID_STATEMENT, InstanceFact, ModuleFacts, ModuleTypes, SignalKind,
    WRITE_READ_ONLY, project_global_scope, undefined_info,
};

struct HlsEvalScope<'a> {
    base: &'a Scope,
    instances: &'a HashMap<String, HlsInstanceInfo>,
}

impl EvalScope for HlsEvalScope<'_> {
    fn resolve_signal(&self, path: &[String]) -> Option<ExprInfo> {
        self.base.resolve_signal(path)
    }

    fn resolve_struct(&self, path: &[String]) -> Option<crate::value::StructType> {
        self.base.resolve_struct(path)
    }

    fn unresolved_signal(&self, path: &[String]) -> Option<(&'static str, String)> {
        self.base.unresolved_signal(path)
    }

    fn has_function(&self, name: &str) -> bool {
        self.base.has_function(name)
    }

    fn struct_type(&self, id: u32) -> Option<crate::value::StructType> {
        self.base.struct_type(id)
    }

    fn resolve_call(&self, name: &str) -> Option<ExprInfo> {
        let info = self.instances.get(name)?;
        if info.output_widths.len() == 1 {
            let (_, width, signed, _) = &info.output_widths[0];
            Some(undefined_info(width.clone(), *signed, Constness::Dynamic))
        } else {
            None
        }
    }

    fn is_hls(&self) -> bool {
        true
    }

    fn is_sim(&self) -> bool {
        self.base.is_sim()
    }
}

#[derive(Clone)]
struct HlsScopeSnapshot {
    scope: Scope,
    widths: HashMap<String, Width>,
    signedness: HashMap<String, bool>,
    declarations: HashMap<String, Declaration>,
    readonly: HashSet<String>,
    hls_scalar_types: HashMap<String, HlsScalarType>,
    hls_mems: HashSet<String>,
    hls_instances: HashMap<String, HlsInstanceInfo>,
}

#[derive(Default)]
struct ParBranchAccess {
    reads: HashMap<String, TextRange>,
    writes: HashMap<String, TextRange>,
    mem_accesses: HashMap<String, TextRange>,
    calls: HashMap<String, TextRange>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn check_hls_module<'db>(
    db: &'db dyn Db,
    project: Project,
    module: ModuleId<'db>,
    hls_module: &ast::HlsModule,
    env: ParamEnv<'db>,
    generic: bool,
    record_types: bool,
    simulation: bool,
) -> (ModuleFacts, ModuleTypes) {
    let file = module.file(db);
    let index = project_index(db, project);
    let globals = project_global_scope(db, project, index, simulation);
    let hls_kind = match hls_module.kind() {
        ast::HlsKind::Module => ModuleKind::HlsModule,
        ast::HlsKind::Pipeline => ModuleKind::HlsPipeline,
    };

    let mut context = CheckContext {
        db,
        file,
        project,
        scope: Scope::new(globals),
        facts: ModuleFacts::default(),
        widths: HashMap::new(),
        signedness: HashMap::new(),
        directions: HashMap::new(),
        declarations: HashMap::new(),
        readonly: HashSet::new(),
        local_sigs: HashSet::new(),
        local_sig_widths: HashMap::new(),
        wired_instance_ports: HashSet::new(),
        hls_kind,
        hls_scalar_types: HashMap::new(),
        hls_mems: HashSet::new(),
        hls_instances: HashMap::new(),
        always_depth: 0,
        current_source: 0,
        next_source: 1,
        generic,
        recorder: record_types.then(|| RefCell::new(HashMap::new())),
    };

    for (name, value) in env.values(db) {
        context.scope.add_param(name.clone(), value.clone());
        context.readonly.insert(name.clone());
        let range = hls_module
            .param_list()
            .and_then(|params| {
                params.params().find(|param| {
                    param
                        .name()
                        .is_some_and(|param_name| param_name.text() == *name)
                })
            })
            .and_then(|param| param.name())
            .map(|name| name.syntax().text_range())
            .unwrap_or_else(|| TextRange::empty(0.into()));
        context
            .declarations
            .insert(name.clone(), Declaration { range });
    }

    if let Some(port_list) = hls_module.port_list() {
        for ast_port in port_list.ports() {
            let Some(name_node) = ast_port.name() else {
                continue;
            };
            let name = name_node.text();
            let range = name_node.syntax().text_range();
            let signed = ast_port.is_signed() || ast_port.float_type().is_some();
            let (width, scalar_type) = context.resolve_numeric_and_width(
                ast_port.fixed_type(),
                ast_port.float_type(),
                ast_port.width(),
                signed,
            );

            if let Some(scalar) = scalar_type {
                context.hls_scalar_types.insert(name.clone(), scalar);
            }
            context.widths.insert(name.clone(), width.clone());
            context.signedness.insert(name.clone(), signed);
            context
                .declarations
                .insert(name.clone(), Declaration { range });
            context.scope.add_port(
                name.clone(),
                undefined_info(width, signed, Constness::Dynamic),
            );

            if ast_port.is_mem() {
                context.hls_mems.insert(name.clone());
                context.record_signal(name, SignalKind::Mem, range, true);
            } else {
                let direction = match ast_port.direction().and_then(|d| d.token()) {
                    Some(token) if token.kind() == SyntaxKind::OUTPUT_KW => Direction::Output,
                    Some(token) if token.kind() == SyntaxKind::INOUT_KW => Direction::InOut,
                    _ => Direction::Input,
                };
                context.directions.insert(name.clone(), direction);
                if direction == Direction::Input {
                    context.readonly.insert(name.clone());
                }
                context.record_signal(
                    name,
                    match direction {
                        Direction::Input => SignalKind::Input,
                        Direction::Output => SignalKind::Output,
                        Direction::InOut => SignalKind::InOut,
                    },
                    range,
                    true,
                );
            }
        }
    }

    if let Some(body) = hls_module.body() {
        for stat in body.stats() {
            context.check_hls_stat(stat);
        }
    }

    let module_types = if record_types {
        context.collect_hls_module_types(
            module.name(db).clone(),
            env.values(db).clone(),
            hls_module,
        )
    } else {
        ModuleTypes::default()
    };

    (context.facts, module_types)
}

impl CheckContext<'_> {
    pub(crate) fn resolve_numeric_and_width(
        &mut self,
        fixed: Option<ast::FixedType>,
        float: Option<ast::FloatType>,
        width: Option<ast::SignalWidth>,
        signed: bool,
    ) -> (Width, Option<HlsScalarType>) {
        if let Some(ft) = float {
            let ft_range = ft.syntax().text_range();
            let scalar = ft.kind().map(HlsScalarType::from_float_kind);
            let mut result = scalar
                .map(|s| Width::Bits(s.total_bits()))
                .unwrap_or(Width::UnknownBits);
            if fixed.is_some() {
                self.emit(
                    ft_range,
                    Severity::Error,
                    codes::HLS_INVALID_FIXED_TYPE,
                    "Cannot combine floating-point and fixed-point qualifiers",
                    Vec::new(),
                );
            }
            if let Some(signal_width) = width {
                if let Some(struct_path) = signal_width.struct_type() {
                    self.emit(
                        struct_path.syntax().text_range(),
                        Severity::Error,
                        codes::HLS_INVALID_FIXED_TYPE,
                        "Cannot combine a floating-point type with a struct type",
                        Vec::new(),
                    );
                }
                let dims: Vec<_> = signal_width.array_sizes().collect();
                for dim in dims.iter().rev() {
                    result = self
                        .resolve_dimension(dim)
                        .map(|size| Width::Array(size, Box::new(result.clone())))
                        .unwrap_or_else(|| Width::UnknownArray(Box::new(result)));
                }
            }
            return (result, scalar);
        }
        if let Some(ft) = fixed {
            let ft_range = ft.syntax().text_range();
            let int_bits = ft
                .int_bits()
                .and_then(|expr| self.resolve_nonneg_constant(&expr, "Fixed-point integer bits"));
            let frac_bits = ft.frac_bits().and_then(|expr| {
                self.resolve_nonneg_constant(&expr, "Fixed-point fractional bits")
            });
            let (mut result, scalar) = match (int_bits, frac_bits) {
                (Some(i), Some(f)) => match i.checked_add(f) {
                    Some(total) if total > 0 => (
                        Width::Bits(total),
                        Some(HlsScalarType::Fixed {
                            int_bits: i,
                            frac_bits: f,
                            signed,
                        }),
                    ),
                    _ => {
                        self.emit(
                            ft_range,
                            Severity::Error,
                            codes::HLS_INVALID_FIXED_TYPE,
                            "Fixed-point type total width (INT + FRAC) must be greater than zero",
                            Vec::new(),
                        );
                        (Width::UnknownBits, None)
                    }
                },
                _ => (Width::UnknownBits, None),
            };
            if let Some(signal_width) = width {
                if let Some(struct_path) = signal_width.struct_type() {
                    self.emit(
                        struct_path.syntax().text_range(),
                        Severity::Error,
                        codes::HLS_INVALID_FIXED_TYPE,
                        "Cannot combine fixed<INT, FRAC> with a struct type",
                        Vec::new(),
                    );
                }
                let dims: Vec<_> = signal_width.array_sizes().collect();
                for dim in dims.iter().rev() {
                    result = self
                        .resolve_dimension(dim)
                        .map(|size| Width::Array(size, Box::new(result.clone())))
                        .unwrap_or_else(|| Width::UnknownArray(Box::new(result)));
                }
            }
            (result, scalar)
        } else {
            let w = self.resolve_width(width);
            let scalar = match &w {
                Width::Bits(bits) => Some(HlsScalarType::Int {
                    width: *bits,
                    signed,
                }),
                _ => None,
            };
            (w, scalar)
        }
    }

    fn resolve_nonneg_constant(&mut self, expression: &ast::Expr, label: &str) -> Option<u32> {
        self.record_reads(expression);
        let value = self.evaluate_hls(expression);
        if value.is_poisoned() || matches!(value.value, Value::Undefined(_)) {
            return None;
        }
        let count = value
            .constness
            .is_known()
            .then(|| value.value.integer())
            .flatten()
            .and_then(|v| v.to_u32());
        if count.is_none() {
            self.emit(
                expression.syntax().text_range(),
                Severity::Error,
                codes::HLS_INVALID_FIXED_TYPE,
                format!("{label} must be a non-negative constant integer"),
                Vec::new(),
            );
        }
        count
    }

    fn evaluate_hls(&self, expression: &ast::Expr) -> ExprInfo {
        let eval_scope = HlsEvalScope {
            base: &self.scope,
            instances: &self.hls_instances,
        };
        let mut diagnostics = Vec::new();
        let mut evaluator = Evaluator::new(&eval_scope, &mut diagnostics);
        let result = evaluator.evaluate(expression);
        if let Some(recorder) = &self.recorder {
            let mut recorder = recorder.borrow_mut();
            for (syntax, info) in evaluator.into_cache() {
                recorder.insert(syntax.text_range(), info);
            }
        }
        for diagnostic in diagnostics {
            self.emit_eval_diagnostic(diagnostic);
        }
        result
    }

    fn snapshot_hls_scope(&self) -> HlsScopeSnapshot {
        HlsScopeSnapshot {
            scope: self.scope.clone(),
            widths: self.widths.clone(),
            signedness: self.signedness.clone(),
            declarations: self.declarations.clone(),
            readonly: self.readonly.clone(),
            hls_scalar_types: self.hls_scalar_types.clone(),
            hls_mems: self.hls_mems.clone(),
            hls_instances: self.hls_instances.clone(),
        }
    }

    fn restore_hls_scope(&mut self, snapshot: HlsScopeSnapshot) {
        self.scope = snapshot.scope;
        self.widths = snapshot.widths;
        self.signedness = snapshot.signedness;
        self.declarations = snapshot.declarations;
        self.readonly = snapshot.readonly;
        self.hls_scalar_types = snapshot.hls_scalar_types;
        self.hls_mems = snapshot.hls_mems;
        self.hls_instances = snapshot.hls_instances;
    }

    fn check_hls_stat(&mut self, stat: ast::HlsStat) {
        match stat {
            ast::HlsStat::Const(constant) => self.check_const(constant),
            ast::HlsStat::Enum(enum_dec) => self.check_enum(enum_dec),
            ast::HlsStat::Struct(struct_dec) => self.check_struct(struct_dec),
            ast::HlsStat::Sig(signal) => self.check_hls_sig(signal),
            ast::HlsStat::Var(var_dec) => self.check_hls_var(var_dec),
            ast::HlsStat::Mem(mem_dec) => self.check_hls_mem(mem_dec),
            ast::HlsStat::ModuleInst(inst) => self.check_hls_module_inst(inst),
            ast::HlsStat::Assign(assign) => self.check_hls_assign(assign),
            ast::HlsStat::Call(call_stat) => {
                if let Some(call) = call_stat.call() {
                    self.check_hls_call(&call, false);
                }
            }
            ast::HlsStat::Function(function) => {
                if let Some(call) = function.call() {
                    let expr = ast::Expr::FunctionCall(call);
                    let _ = self.evaluate_hls(&expr);
                    self.check_top_level_calls(&expr);
                    self.record_reads(&expr);
                    let _ = self.check_hls_numeric_expr(&expr);
                }
            }
            ast::HlsStat::If(if_stat) => self.check_hls_if(if_stat),
            ast::HlsStat::Case(case_stat) => self.check_hls_case(case_stat),
            ast::HlsStat::Repeat(repeat) => self.check_hls_repeat(repeat),
            ast::HlsStat::While(while_stat) => self.check_hls_while(while_stat),
            ast::HlsStat::For(for_stat) => self.check_hls_for(for_stat),
            ast::HlsStat::Par(par_stat) => self.check_hls_par(par_stat),
            ast::HlsStat::Block(block) => self.check_hls_block(block),
        }
    }

    fn check_hls_block(&mut self, block: ast::Block) {
        let has_local_decl = block.hls_statements().any(|s| {
            matches!(
                s,
                ast::HlsStat::Sig(_)
                    | ast::HlsStat::Var(_)
                    | ast::HlsStat::Mem(_)
                    | ast::HlsStat::Const(_)
                    | ast::HlsStat::Enum(_)
                    | ast::HlsStat::Struct(_)
                    | ast::HlsStat::ModuleInst(_)
            )
        });
        if !has_local_decl {
            for stat in block.hls_statements() {
                self.check_hls_stat(stat);
            }
            return;
        }
        let snapshot = self.snapshot_hls_scope();
        for stat in block.hls_statements() {
            self.check_hls_stat(stat);
        }
        self.restore_hls_scope(snapshot);
    }

    fn check_hls_case_block(&mut self, block: ast::CaseBlock) {
        let has_local_decl = block.hls_statements().any(|s| {
            matches!(
                s,
                ast::HlsStat::Sig(_)
                    | ast::HlsStat::Var(_)
                    | ast::HlsStat::Mem(_)
                    | ast::HlsStat::Const(_)
                    | ast::HlsStat::Enum(_)
                    | ast::HlsStat::Struct(_)
                    | ast::HlsStat::ModuleInst(_)
            )
        });
        if !has_local_decl {
            for stat in block.hls_statements() {
                self.check_hls_stat(stat);
            }
            return;
        }
        let snapshot = self.snapshot_hls_scope();
        for stat in block.hls_statements() {
            self.check_hls_stat(stat);
        }
        self.restore_hls_scope(snapshot);
    }

    fn check_hls_sig(&mut self, signal: ast::SigDec) {
        let Some(name) = signal.name() else {
            return;
        };
        let name_text = name.text();
        let range = name.syntax().text_range();
        self.check_declaration_name(&name_text, range, false);
        self.declare(&name_text, range, false);
        self.record_signal(name_text.clone(), SignalKind::Sig, range, true);
        let signed = signal.is_signed() || signal.float_type().is_some();
        let (width, scalar) = self.resolve_numeric_and_width(
            signal.fixed_type(),
            signal.float_type(),
            signal.width(),
            signed,
        );
        if let Some(scalar) = scalar {
            self.hls_scalar_types.insert(name_text.clone(), scalar);
        }
        self.signedness.insert(name_text.clone(), signed);
        if let Some(initializer) = signal.init() {
            let value = self.evaluate_hls(&initializer);
            self.check_top_level_calls(&initializer);
            self.record_reads(&initializer);
            self.check_hls_typed_assign(&width, scalar, &value, &initializer, "Signal initializer");
            self.record_write(&name_text, range);
        }
        self.widths.insert(name_text.clone(), width.clone());
        self.scope.add_local(
            vec![name_text],
            undefined_info(width, signed, Constness::Dynamic),
        );
    }

    fn check_hls_var(&mut self, var_dec: ast::VarDec) {
        let Some(name) = var_dec.name() else {
            return;
        };
        let name_text = name.text();
        let range = name.syntax().text_range();
        self.check_declaration_name(&name_text, range, false);
        self.declare(&name_text, range, false);
        self.record_signal(name_text.clone(), SignalKind::Var, range, true);
        let signed = var_dec.is_signed() || var_dec.float_type().is_some();
        let (width, scalar) = self.resolve_numeric_and_width(
            var_dec.fixed_type(),
            var_dec.float_type(),
            var_dec.width(),
            signed,
        );
        if let Some(scalar) = scalar {
            self.hls_scalar_types.insert(name_text.clone(), scalar);
        }
        self.signedness.insert(name_text.clone(), signed);
        if let Some(initializer) = var_dec.init() {
            let value = self.evaluate_hls(&initializer);
            self.check_top_level_calls(&initializer);
            self.record_reads(&initializer);
            self.check_hls_typed_assign(
                &width,
                scalar,
                &value,
                &initializer,
                "Variable initializer",
            );
            self.record_write(&name_text, range);
        }
        self.widths.insert(name_text.clone(), width.clone());
        self.scope.add_local(
            vec![name_text],
            undefined_info(width, signed, Constness::Dynamic),
        );
    }

    fn check_hls_mem(&mut self, mem_dec: ast::MemDec) {
        let Some(name) = mem_dec.name() else {
            return;
        };
        let name_text = name.text();
        let range = name.syntax().text_range();
        self.check_declaration_name(&name_text, range, false);
        self.declare(&name_text, range, false);
        self.record_signal(name_text.clone(), SignalKind::Mem, range, true);
        self.hls_mems.insert(name_text.clone());

        let has_element_type = mem_dec.fixed_type().is_some()
            || mem_dec.float_type().is_some()
            || mem_dec.width().and_then(|w| w.struct_type()).is_some();
        let dim_count = mem_dec.width().map_or(0, |w| w.array_sizes().count());
        let min_dims = if has_element_type { 1 } else { 2 };
        if dim_count < min_dims {
            self.emit(
                range,
                Severity::Error,
                codes::HLS_INVALID_MEM_PORT,
                if has_element_type {
                    format!("Memory '{name_text}' must specify an entry count '[ENTRIES]'")
                } else {
                    format!(
                        "Memory '{name_text}' must specify both depth and element width '[ENTRIES][WIDTH]'"
                    )
                },
                Vec::new(),
            );
        }

        let signed = mem_dec.is_signed() || mem_dec.float_type().is_some();
        let (width, scalar) = self.resolve_numeric_and_width(
            mem_dec.fixed_type(),
            mem_dec.float_type(),
            mem_dec.width(),
            signed,
        );
        if let Some(scalar) = scalar {
            self.hls_scalar_types.insert(name_text.clone(), scalar);
        }
        self.signedness.insert(name_text.clone(), signed);
        if let Some(initializer) = mem_dec.init() {
            let value = self.evaluate_hls(&initializer);
            self.check_top_level_calls(&initializer);
            self.record_reads(&initializer);
            self.check_hls_typed_assign(&width, scalar, &value, &initializer, "Memory initializer");
            self.record_write(&name_text, range);
        }
        self.widths.insert(name_text.clone(), width.clone());
        self.scope.add_local(
            vec![name_text],
            undefined_info(width, signed, Constness::Dynamic),
        );
    }

    fn check_hls_module_inst(&mut self, instance: ast::ModuleInst) {
        let Some(module_name_node) = instance.module_name() else {
            return;
        };
        let Some(instance_name_node) = instance.name() else {
            return;
        };
        let module_name = module_name_node.text();
        let instance_name = instance_name_node.text();
        let instance_range = instance_name_node.syntax().text_range();

        self.check_declaration_name(&instance_name, instance_range, false);
        self.declare(&instance_name, instance_range, false);

        let index = project_index(self.db, self.project);
        let Some(module_ref) = index.module(&module_name) else {
            self.emit(
                module_name_node.syntax().text_range(),
                Severity::Error,
                codes::UNKNOWN_MODULE,
                format!(
                    "Unknown module '{module_name}'. Check the spelling or add the file defining '{module_name}' to the project."
                ),
                Vec::new(),
            );
            return;
        };

        let ModuleRef::Lucid(callee_id) = module_ref else {
            self.emit(
                module_name_node.syntax().text_range(),
                Severity::Error,
                codes::HLS_RTL_INSTANCE_FORBIDDEN,
                format!(
                    "Cannot instantiate external RTL module '{module_name}' inside an HLS module"
                ),
                Vec::new(),
            );
            return;
        };

        let callee_sig =
            module_signature_with_sim(self.db, self.project, callee_id, self.scope.is_sim());
        if !callee_sig.kind.is_hls() {
            self.emit(
                module_name_node.syntax().text_range(),
                Severity::Error,
                codes::HLS_RTL_INSTANCE_FORBIDDEN,
                format!(
                    "Cannot instantiate RTL module '{module_name}' inside an HLS module; only HLS modules or pipelines can be instantiated here"
                ),
                Vec::new(),
            );
            return;
        }

        let mut param_connections = HashMap::<String, (Option<ast::Expr>, TextRange)>::new();
        if let Some(inst_cons) = instance.inst_cons() {
            for conn in inst_cons.connections() {
                match conn {
                    ast::Connection::Param(param_con) => {
                        if let Some(name) = param_con.name() {
                            let pname = name.text();
                            let range = param_con.syntax().text_range();
                            if !callee_sig.params.iter().any(|p| p.name == pname) {
                                self.emit(
                                    range,
                                    Severity::Error,
                                    codes::UNKNOWN_PARAMETER,
                                    format!(
                                        "Unknown parameter '{pname}' on module '{module_name}'"
                                    ),
                                    Vec::new(),
                                );
                            }
                            param_connections.insert(pname, (param_con.value(), range));
                        }
                    }
                    ast::Connection::Sig(sig_con) => {
                        self.emit(
                            sig_con.syntax().text_range(),
                            Severity::Error,
                            codes::HLS_INVALID_CALL,
                            "Port connections are not allowed on sub-HLS instances; pass inputs via call syntax instead",
                            Vec::new(),
                        );
                    }
                }
            }
        }

        let mut param_values = Vec::new();
        let mut explicit_ranges = HashMap::new();
        for param in &callee_sig.params {
            let value = if let Some((expr, range)) = param_connections.get(&param.name) {
                explicit_ranges.insert(param.name.clone(), *range);
                if let Some(expr) = expr {
                    self.record_reads(expr);
                    self.evaluate_hls(expr)
                } else {
                    ExprInfo::poison()
                }
            } else if let Some(default) = &param.default {
                if param.test_only {
                    self.emit(
                        instance_range,
                        Severity::Error,
                        codes::MISSING_PARAMETER,
                        format!(
                            "Missing required parameter '{}' on module '{module_name}'. Pass '#{}(...)' on the instance.",
                            param.name, param.name
                        ),
                        Vec::new(),
                    );
                }
                default.clone()
            } else {
                self.emit(
                    instance_range,
                    Severity::Error,
                    codes::MISSING_PARAMETER,
                    format!(
                        "Missing required parameter '{}' on module '{module_name}'",
                        param.name
                    ),
                    Vec::new(),
                );
                ExprInfo::undefined(Width::Unknown, Constness::Fixed)
            };
            param_values.push((param.name.clone(), value));
        }

        for param in &callee_sig.params {
            let Some(constraint) = &param.constraint else {
                continue;
            };
            let Some(expr) = parse_constraint_expr(constraint) else {
                continue;
            };
            let mut constraint_scope = Scope::new(self.scope.globals().clone());
            for (pname, pval) in &param_values {
                constraint_scope.add_param(pname.clone(), pval.clone());
            }
            let mut diagnostics = Vec::new();
            let result = crate::eval::evaluate(&expr, &constraint_scope, &mut diagnostics);
            for d in diagnostics {
                self.emit_eval_diagnostic(d);
            }
            if !result.is_poisoned()
                && result.constness.is_known()
                && result.value.logical_truth() == crate::value::Bit::B0
            {
                let range = explicit_ranges
                    .get(&param.name)
                    .copied()
                    .unwrap_or(instance_range);
                self.emit(
                    range,
                    Severity::Error,
                    codes::PARAMETER_CONSTRAINT,
                    format!(
                    "Parameter '{}' does not satisfy its constraint '{constraint}'. Pass a value that satisfies '{constraint}'.",
                    param.name
                ),
                    Vec::new(),
                );
            }
        }

        let callee_env = ParamEnv::new(self.db, param_values.clone());
        let callee_iface = module_interface_with_sim(
            self.db,
            self.project,
            module_ref,
            callee_env,
            self.scope.is_sim(),
        );

        let mut input_widths = Vec::new();
        let mut output_widths = Vec::new();
        for port in &callee_sig.ports {
            let port_scalar = if let Some((exp_bits, mant_bits)) = port.width.float {
                Some(HlsScalarType::Float {
                    exp_bits,
                    mant_bits,
                })
            } else if port.width.fixed.is_some() {
                Some(HlsScalarType::Fixed {
                    int_bits: 1,
                    frac_bits: 0,
                    signed: port.signed,
                })
            } else {
                None
            };
            if port.hls_kind == HlsPortKind::Mem {
                input_widths.push((port.name.clone(), Width::Unknown, port_scalar));
                continue;
            }
            let resolved_port = callee_iface.ports.iter().find(|p| p.name == port.name);
            let width = resolved_port
                .map(|p| p.width.clone())
                .unwrap_or(Width::Unknown);
            let signed = resolved_port.is_some_and(|p| p.signed);
            let port_scalar = port_scalar.or_else(|| {
                let mut leaf = &width;
                while let Width::Array(_, elem) | Width::UnknownArray(elem) = leaf {
                    leaf = elem;
                }
                match leaf {
                    Width::Bits(w) => Some(HlsScalarType::Int { width: *w, signed }),
                    _ => None,
                }
            });
            match port.direction {
                Direction::Input => input_widths.push((port.name.clone(), width, port_scalar)),
                Direction::Output => {
                    output_widths.push((port.name.clone(), width, signed, port_scalar))
                }
                Direction::InOut => input_widths.push((port.name.clone(), width, port_scalar)),
            }
        }

        self.hls_instances.insert(
            instance_name.clone(),
            HlsInstanceInfo {
                module_name: module_name.clone(),
                input_widths,
                output_widths,
            },
        );

        let inst_range = instance.syntax().text_range();
        self.facts.instances.push(InstanceFact {
            module_name,
            instance_name,
            params: param_values.clone(),
            instance_params: vec![param_values],
            array_sizes: Vec::new(),
            start: u32::from(inst_range.start()),
            end: u32::from(inst_range.end()),
        });
    }

    fn check_hls_assign(&mut self, assignment: ast::AssignStat) {
        let (Some(target), Some(value_expr)) = (assignment.target(), assignment.value()) else {
            return;
        };
        let target_path: Vec<_> = target.names().map(|name| name.text()).collect();
        let Some(base_name) = target_path.first() else {
            return;
        };
        let full_name = target_path.join(".");
        let write_name = (1..=target_path.len())
            .rev()
            .map(|length| target_path[..length].join("."))
            .find(|name| self.widths.contains_key(name))
            .unwrap_or_else(|| base_name.clone());
        let target_range = target.syntax().text_range();

        let target_value = self.evaluate_hls(&ast::Expr::Signal(target.clone()));
        for expr in crate::eval::select::signal_selection_exprs(&target) {
            self.check_top_level_calls(&expr);
            self.record_reads(&expr);
            let idx_domain = self.check_hls_numeric_expr(&expr);
            if matches!(
                idx_domain,
                HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
            ) {
                self.emit(
                    expr.syntax().text_range(),
                    Severity::Error,
                    codes::HLS_FLOAT_TYPE_MISMATCH,
                    "Cannot index a signal or memory with a floating-point expression",
                    Vec::new(),
                );
            }
        }

        if self.readonly.contains(&full_name)
            || self.readonly.contains(&write_name)
            || self.readonly.contains(base_name)
            || (!target_value.is_poisoned() && target_value.constness.is_known())
        {
            self.emit(
                target_range,
                Severity::Error,
                WRITE_READ_ONLY,
                format!(
                    "Cannot assign to read-only signal '{full_name}'. Only output ports, local 'var's, and memories can be written."
                ),
                Vec::new(),
            );
        }

        let value = self.evaluate_hls(&value_expr);
        self.check_top_level_calls(&value_expr);
        self.record_reads(&value_expr);

        let target_leaf_scalar = self
            .resolve_signal_type(&target)
            .and_then(|(_, scalar)| scalar);

        let target_width = if target_path.len() > 1
            && self.declarations.contains_key(base_name)
            && target_value.width().is_array()
            && value.width().is_simple()
        {
            target_value
                .width()
                .bit_count()
                .and_then(|width| u32::try_from(width).ok())
                .map(Width::Bits)
                .unwrap_or(Width::UnknownBits)
        } else {
            target_value.width()
        };

        self.check_hls_typed_assign(
            &target_width,
            target_leaf_scalar,
            &value,
            &value_expr,
            "Assignment",
        );
        self.record_write(&write_name, target_range);
    }

    /// Validates all top-level `CallExpr` nodes inside `expr`. Nested calls
    /// inside a call's arguments are validated when `check_hls_call` checks
    /// those arguments, avoiding duplicate diagnostics.
    fn check_top_level_calls(&mut self, expr: &ast::Expr) {
        if let ast::Expr::Call(call) = expr {
            self.check_hls_call(call, true);
            return;
        }
        fn collect_calls(node: &SyntaxNode, out: &mut Vec<ast::CallExpr>) {
            for child in node.children() {
                if let Some(call) = ast::CallExpr::cast(child.clone()) {
                    out.push(call);
                } else {
                    collect_calls(&child, out);
                }
            }
        }
        let mut calls = Vec::new();
        collect_calls(expr.syntax(), &mut calls);
        for call in calls {
            self.check_hls_call(&call, true);
        }
    }

    fn check_hls_call(&mut self, call: &ast::CallExpr, require_output: bool) {
        let Some(name_node) = call.name() else {
            return;
        };
        let callee_name = name_node.text();
        let call_range = call.syntax().text_range();
        let args: Vec<_> = call.args().collect();

        let Some(info) = self.hls_instances.get(&callee_name).cloned() else {
            self.emit(
                name_node.syntax().text_range(),
                Severity::Error,
                codes::HLS_INVALID_CALL,
                format!("Unknown HLS instance '{callee_name}'"),
                Vec::new(),
            );
            for arg in &args {
                let _ = self.evaluate_hls(arg);
                self.check_top_level_calls(arg);
                self.record_reads(arg);
            }
            return;
        };

        if require_output {
            if info.output_widths.is_empty() {
                self.emit(
                    call_range,
                    Severity::Error,
                    codes::HLS_INVALID_CALL,
                    format!(
                        "HLS instance '{callee_name}' (module '{}') has no output port and cannot be used as an expression",
                        info.module_name
                    ),
                    Vec::new(),
                );
            } else if info.output_widths.len() > 1 {
                self.emit(
                    call_range,
                    Severity::Error,
                    codes::HLS_INVALID_CALL,
                    format!(
                        "HLS instance '{callee_name}' (module '{}') has {} output ports; expression calls require exactly 1 output port",
                        info.module_name,
                        info.output_widths.len()
                    ),
                    Vec::new(),
                );
            }
        }

        if args.len() != info.input_widths.len() {
            self.emit(
                call_range,
                Severity::Error,
                codes::HLS_INVALID_CALL,
                format!(
                    "HLS call '{callee_name}(...)' expected {} argument(s) for module '{}', got {}",
                    info.input_widths.len(),
                    info.module_name,
                    args.len()
                ),
                Vec::new(),
            );
        }

        for (index, arg) in args.iter().enumerate() {
            let value = self.evaluate_hls(arg);
            self.check_top_level_calls(arg);
            self.record_reads(arg);
            if let Some((port_name, expected_width, expected_scalar)) = info.input_widths.get(index)
            {
                self.check_hls_typed_assign(
                    expected_width,
                    *expected_scalar,
                    &value,
                    arg,
                    &format!("Call argument for '{port_name}'"),
                );
            }
        }
    }

    fn check_hls_if(&mut self, if_stat: ast::IfStat) {
        if let Some(condition) = if_stat.condition() {
            let value = self.evaluate_hls(&condition);
            self.check_top_level_calls(&condition);
            self.record_reads(&condition);
            let cond_domain = self.check_hls_numeric_expr(&condition);
            if matches!(
                cond_domain,
                HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
            ) {
                self.emit(
                    condition.syntax().text_range(),
                    Severity::Error,
                    codes::HLS_FLOAT_TYPE_MISMATCH,
                    "Floating-point value cannot be used directly as an `if` condition; use an explicit comparison such as `x != 0.0`",
                    Vec::new(),
                );
            }
            if !value.is_poisoned() && !value.width().is_simple() {
                self.emit(
                    condition.syntax().text_range(),
                    Severity::Error,
                    INVALID_DIMENSIONS,
                    "If condition must be a single-dimensional bit value, not a multi-dimensional array or struct.",
                    Vec::new(),
                );
            }
        }
        if let Some(block) = if_stat.then_block() {
            self.check_hls_block(block);
        }
        if let Some(else_stat) = if_stat.else_stat() {
            if let Some(block) = else_stat.block() {
                self.check_hls_block(block);
            } else if let Some(nested_if) = else_stat.if_stat() {
                self.check_hls_if(nested_if);
            }
        }
    }

    fn check_hls_case(&mut self, case_stat: ast::CaseStat) {
        let Some(expression) = case_stat.expr() else {
            return;
        };
        let selector = self.evaluate_hls(&expression);
        self.check_top_level_calls(&expression);
        self.record_reads(&expression);
        let sel_domain = self.check_hls_numeric_expr(&expression);
        if matches!(
            sel_domain,
            HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
        ) {
            self.emit(
                expression.syntax().text_range(),
                Severity::Error,
                codes::HLS_INVALID_FLOAT_OP,
                "Floating-point value cannot be used as a `case` selector",
                Vec::new(),
            );
        }
        if !selector.is_poisoned() && !selector.width().is_simple() {
            self.emit(
                expression.syntax().text_range(),
                Severity::Error,
                INVALID_DIMENSIONS,
                "Case selector must be a single-dimensional bit value, not a multi-dimensional array or struct.",
                Vec::new(),
            );
        }
        let mut values = HashSet::new();
        let mut seen_default = false;
        for element in case_stat.elements() {
            if element.is_default() {
                if seen_default {
                    self.emit(
                        element.syntax().text_range(),
                        Severity::Error,
                        codes::DUPLICATE_CASE_VALUE,
                        "Duplicate 'default:' branch in case statement. Remove the extra 'default:' branch.",
                        Vec::new(),
                    );
                }
                seen_default = true;
            } else if let Some(value_expr) = element.expr() {
                let value = self.evaluate_hls(&value_expr);
                self.record_reads(&value_expr);
                let arm_d = self.check_hls_numeric_expr(&value_expr);
                if matches!(
                    arm_d,
                    HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
                ) {
                    self.emit(
                        value_expr.syntax().text_range(),
                        Severity::Error,
                        codes::HLS_INVALID_FLOAT_OP,
                        "Floating-point value cannot be used as a `case` pattern",
                        Vec::new(),
                    );
                }
                if !value.is_poisoned() && !value.constness.is_known() {
                    self.emit(
                        value_expr.syntax().text_range(),
                        Severity::Error,
                        INVALID_CONSTANT,
                        "Case branch label must be a compile-time constant (literal, const, enum variant, or parameter).",
                        Vec::new(),
                    );
                }
                if !value.is_poisoned() && !value.width().is_unknown() && !value.width().is_simple()
                {
                    self.emit(
                        value_expr.syntax().text_range(),
                        Severity::Error,
                        INVALID_DIMENSIONS,
                        "Case branch label must be a single-dimensional bit value, not an array or struct.",
                        Vec::new(),
                    );
                }
                if value.constness.is_known() && value.width().is_simple() {
                    if let Some(number) = value.value.integer()
                        && !values.insert(number)
                    {
                        self.emit(
                            value_expr.syntax().text_range(),
                            Severity::Error,
                            codes::DUPLICATE_CASE_VALUE,
                            "Duplicate case branch value. Each branch in a case statement must match a unique constant.",
                            Vec::new(),
                        );
                    }
                    if let (Width::Bits(selector_width), Width::Bits(value_width)) =
                        (selector.width(), value.width())
                        && value_width > selector_width
                    {
                        self.emit(
                            value_expr.syntax().text_range(),
                            Severity::Error,
                            INVALID_DIMENSIONS,
                            format!(
                                "Case branch value ({value_width} bits) is wider than the case selector ({selector_width} bits) and can never match. Narrow the case value or widen the selector."
                            ),
                            Vec::new(),
                        );
                    }
                }
            }
            if let Some(case_block) = element.block() {
                if case_block.junk().is_some() {
                    self.emit(
                        case_block.syntax().text_range(),
                        Severity::Error,
                        codes::CASE_JUNK,
                        "Unexpected content inside case branch. Place only valid statements after ':'.",
                        Vec::new(),
                    );
                }
                self.check_hls_case_block(case_block);
            }
        }
    }

    fn check_hls_repeat(&mut self, repeat: ast::RepeatStat) {
        let expressions: Vec<_> = repeat.expressions().collect();
        if !(1..=4).contains(&expressions.len()) {
            self.emit(
                repeat.syntax().text_range(),
                Severity::Error,
                INVALID_STATEMENT,
                "Repeat statement requires 1 to 4 arguments: 'repeat (count)' or 'repeat (var, count [, start [, step]])'.",
                Vec::new(),
            );
            if let Some(block) = repeat.block() {
                self.check_hls_block(block);
            }
            return;
        }
        let count_index = usize::from(expressions.len() > 1);
        let count_expr = &expressions[count_index];
        let count_info = self.evaluate_hls(count_expr);
        self.record_reads(count_expr);
        if matches!(
            self.check_hls_numeric_expr(count_expr),
            HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
        ) {
            self.emit(
                count_expr.syntax().text_range(),
                Severity::Error,
                codes::HLS_FLOAT_TYPE_MISMATCH,
                "Repeat count must be an integer constant, not a floating-point value",
                Vec::new(),
            );
        }
        let count = self.hls_const_i64(
            &count_info,
            count_expr.syntax().text_range(),
            "Repeat count",
            INVALID_CONSTANT,
        );
        if count.is_some_and(|c| c < 0) {
            self.emit(
                count_expr.syntax().text_range(),
                Severity::Error,
                INVALID_CONSTANT,
                "Repeat count must be greater than or equal to zero",
                Vec::new(),
            );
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
        if expressions.len() > 1 && loop_name.is_none() {
            self.emit(
                expressions[0].syntax().text_range(),
                Severity::Error,
                codes::INVALID_REPEAT_VARIABLE,
                "Repeat loop variable must be a simple identifier name (e.g. 'repeat (i, 8)').",
                Vec::new(),
            );
        }
        let start = if expressions.len() >= 3 {
            let start_expr = &expressions[2];
            let info = self.evaluate_hls(start_expr);
            self.record_reads(start_expr);
            if matches!(
                self.check_hls_numeric_expr(start_expr),
                HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
            ) {
                self.emit(
                    start_expr.syntax().text_range(),
                    Severity::Error,
                    codes::HLS_FLOAT_TYPE_MISMATCH,
                    "Repeat start must be an integer constant, not a floating-point value",
                    Vec::new(),
                );
            }
            self.hls_const_i64(
                &info,
                start_expr.syntax().text_range(),
                "Repeat start",
                INVALID_CONSTANT,
            )
        } else {
            Some(0)
        };
        let step = if expressions.len() == 4 {
            let step_expr = &expressions[3];
            let step_info = self.evaluate_hls(step_expr);
            self.record_reads(step_expr);
            if matches!(
                self.check_hls_numeric_expr(step_expr),
                HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
            ) {
                self.emit(
                    step_expr.syntax().text_range(),
                    Severity::Error,
                    codes::HLS_FLOAT_TYPE_MISMATCH,
                    "Repeat step must be an integer constant, not a floating-point value",
                    Vec::new(),
                );
            }
            let step = self.hls_const_i64(
                &step_info,
                step_expr.syntax().text_range(),
                "Repeat step",
                INVALID_CONSTANT,
            );
            if step == Some(0) {
                self.emit(
                    step_expr.syntax().text_range(),
                    Severity::Error,
                    INVALID_CONSTANT,
                    "Repeat step cannot be 0 (would loop infinitely). Use a non-zero constant integer.",
                    Vec::new(),
                );
            }
            step
        } else {
            Some(1)
        };
        if count == Some(0) {
            return;
        }

        let Some(block) = repeat.block() else {
            return;
        };
        if let Some(name) = loop_name {
            let snapshot = self.snapshot_hls_scope();
            let key = vec![name.clone()];
            self.widths.insert(name.clone(), Width::Bits(32));
            self.readonly.insert(name.clone());
            if self.generic {
                self.scope
                    .add_local(key, ExprInfo::undefined(Width::Bits(32), Constness::Fixed));
                self.check_hls_block(block);
            } else if let (Some(count), Some(start), Some(step)) = (count, start, step)
                && count <= 1024
            {
                for iteration in 0..count {
                    let Some(value) = step
                        .checked_mul(iteration)
                        .and_then(|offset| start.checked_add(offset))
                    else {
                        break;
                    };
                    self.scope.add_local(
                        key.clone(),
                        ExprInfo::new(
                            Value::Bits(BitList::from_bigint(&BigInt::from(value), 32, false)),
                            Constness::Known,
                        ),
                    );
                    self.check_hls_block(block.clone());
                }
            } else {
                self.scope
                    .add_local(key, ExprInfo::undefined(Width::Bits(32), Constness::Fixed));
                self.check_hls_block(block);
            }
            self.restore_hls_scope(snapshot);
        } else {
            self.check_hls_block(block);
        }
    }

    fn check_hls_while(&mut self, while_stat: ast::WhileStat) {
        if self.hls_kind == ModuleKind::HlsPipeline {
            self.emit(
                while_stat.syntax().text_range(),
                Severity::Error,
                codes::HLS_INVALID_FOR_LOOP,
                "`while` loops are not allowed inside an `hls pipeline` (pipelines require statically bounded loops)",
                Vec::new(),
            );
        }
        self.check_loop_attributes(while_stat.attributes());
        if let Some(condition) = while_stat.condition() {
            let value = self.evaluate_hls(&condition);
            self.check_top_level_calls(&condition);
            self.record_reads(&condition);
            let cond_domain = self.check_hls_numeric_expr(&condition);
            if matches!(
                cond_domain,
                HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
            ) {
                self.emit(
                    condition.syntax().text_range(),
                    Severity::Error,
                    codes::HLS_FLOAT_TYPE_MISMATCH,
                    "Floating-point value cannot be used directly as a `while` condition; use an explicit comparison such as `x != 0.0`",
                    Vec::new(),
                );
            }
            if !value.is_poisoned() && !value.width().is_simple() {
                self.emit(
                    condition.syntax().text_range(),
                    Severity::Error,
                    INVALID_DIMENSIONS,
                    "While condition must be a single-dimensional bit value, not a multi-dimensional array or struct.",
                    Vec::new(),
                );
            }
        }
        if let Some(block) = while_stat.block() {
            self.check_hls_block(block);
        }
    }

    fn check_hls_for(&mut self, for_stat: ast::ForStat) {
        self.check_loop_attributes(for_stat.attributes());
        let expressions: Vec<_> = for_stat.expressions().collect();
        if !(1..=4).contains(&expressions.len()) {
            self.emit(
                for_stat.syntax().text_range(),
                Severity::Error,
                codes::HLS_INVALID_FOR_LOOP,
                "For loop requires 1 to 4 arguments: for (count) or for (var, count [, start [, step]])",
                Vec::new(),
            );
            if let Some(block) = for_stat.block() {
                self.check_hls_block(block);
            }
            return;
        }

        let has_var = expressions.len() > 1;
        let loop_var = if has_var {
            match &expressions[0] {
                ast::Expr::Signal(signal)
                    if signal.names().count() == 1 && signal.bit_selection().is_none() =>
                {
                    signal.name().map(|n| (n.text(), n.syntax().text_range()))
                }
                _ => None,
            }
        } else {
            None
        };
        if has_var && loop_var.is_none() {
            self.emit(
                expressions[0].syntax().text_range(),
                Severity::Error,
                codes::HLS_INVALID_FOR_LOOP,
                "For loop variable must be a simple identifier",
                Vec::new(),
            );
        }
        if let Some((ref name, range)) = loop_var {
            self.check_declaration_name(name, range, false);
        }

        let count_expr = &expressions[usize::from(has_var)];
        let count_info = self.evaluate_hls(count_expr);
        self.check_top_level_calls(count_expr);
        self.record_reads(count_expr);
        if matches!(
            self.check_hls_numeric_expr(count_expr),
            HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
        ) {
            self.emit(
                count_expr.syntax().text_range(),
                Severity::Error,
                codes::HLS_FLOAT_TYPE_MISMATCH,
                "For loop count must be an integer value, not a floating-point value",
                Vec::new(),
            );
        }
        if !count_info.is_poisoned()
            && !count_info.width().is_unknown()
            && !count_info.width().is_simple()
        {
            self.emit(
                count_expr.syntax().text_range(),
                Severity::Error,
                INVALID_DIMENSIONS,
                "For loop count must be a single-dimensional integer value, not an array or struct.",
                Vec::new(),
            );
        }
        if self.hls_kind == ModuleKind::HlsPipeline
            && !self.generic
            && !count_info.is_poisoned()
            && !count_info.constness.is_known()
        {
            self.emit(
                count_expr.syntax().text_range(),
                Severity::Error,
                codes::HLS_INVALID_FOR_LOOP,
                "For loop bound inside an `hls pipeline` must be a compile-time constant",
                Vec::new(),
            );
        }
        if count_info.constness.is_known()
            && let Some(int_val) = count_info.value.integer()
            && int_val.to_i64().is_some_and(|v| v <= 0)
        {
            self.emit(
                count_expr.syntax().text_range(),
                Severity::Error,
                codes::HLS_INVALID_FOR_LOOP,
                "For loop count must be greater than zero",
                Vec::new(),
            );
        }

        if let Some(start_expr) = expressions.get(2) {
            let start_info = self.evaluate_hls(start_expr);
            self.check_top_level_calls(start_expr);
            self.record_reads(start_expr);
            if matches!(
                self.check_hls_numeric_expr(start_expr),
                HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
            ) {
                self.emit(
                    start_expr.syntax().text_range(),
                    Severity::Error,
                    codes::HLS_FLOAT_TYPE_MISMATCH,
                    "For loop start must be an integer value, not a floating-point value",
                    Vec::new(),
                );
            }
            if !start_info.is_poisoned()
                && !start_info.width().is_unknown()
                && !start_info.width().is_simple()
            {
                self.emit(
                    start_expr.syntax().text_range(),
                    Severity::Error,
                    INVALID_DIMENSIONS,
                    "For loop start must be a single-dimensional integer value, not an array or struct.",
                    Vec::new(),
                );
            }
        }

        if let Some(step_expr) = expressions.get(3) {
            let step_info = self.evaluate_hls(step_expr);
            self.check_top_level_calls(step_expr);
            self.record_reads(step_expr);
            if matches!(
                self.check_hls_numeric_expr(step_expr),
                HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
            ) {
                self.emit(
                    step_expr.syntax().text_range(),
                    Severity::Error,
                    codes::HLS_FLOAT_TYPE_MISMATCH,
                    "For loop step must be an integer value, not a floating-point value",
                    Vec::new(),
                );
            }
            if step_info.constness.is_known()
                && let Some(int_val) = step_info.value.integer()
                && int_val.to_i64() == Some(0)
            {
                self.emit(
                    step_expr.syntax().text_range(),
                    Severity::Error,
                    codes::HLS_INVALID_FOR_LOOP,
                    "For loop step cannot be 0 (would loop infinitely). Use a non-zero value.",
                    Vec::new(),
                );
            }
        }

        let Some(block) = for_stat.block() else {
            return;
        };
        if let Some((name, range)) = loop_var {
            let snapshot = self.snapshot_hls_scope();
            self.widths.insert(name.clone(), Width::Bits(32));
            self.signedness.insert(name.clone(), false);
            self.readonly.insert(name.clone());
            self.declarations
                .insert(name.clone(), Declaration { range });
            self.scope.add_local(
                vec![name],
                undefined_info(Width::Bits(32), false, Constness::Dynamic),
            );
            self.check_hls_block(block);
            self.restore_hls_scope(snapshot);
        } else {
            self.check_hls_block(block);
        }
    }

    fn check_loop_attributes(&self, attrs: impl Iterator<Item = ast::Attribute>) {
        let file_id = self.file.id(self.db);
        for attr in attrs {
            let Some(name_node) = attr.name() else {
                continue;
            };
            let name = name_node.text();
            let range = attr.syntax().text_range();
            let args: Vec<_> = attr.args().collect();
            match name.as_str() {
                "ii" => {
                    let _ = parse_positive_int_attr(
                        self.db,
                        file_id,
                        range,
                        "ii",
                        &args,
                        &self.scope,
                        true,
                    );
                }
                "pipeline" => {
                    for arg in &args {
                        let key = arg.name().map(|n| n.text());
                        match key.as_deref() {
                            Some("ii") => {
                                if arg
                                    .value()
                                    .and_then(|val| eval_positive_u32(&val, &self.scope))
                                    .is_none()
                                {
                                    self.emit(
                                        arg.syntax().text_range(),
                                        Severity::Error,
                                        codes::HLS_INVALID_ATTRIBUTE,
                                        "Attribute argument 'ii' must be a positive integer >= 1",
                                        Vec::new(),
                                    );
                                }
                            }
                            Some("depth") => {
                                if arg
                                    .value()
                                    .and_then(|val| eval_positive_u32(&val, &self.scope))
                                    .is_none()
                                {
                                    self.emit(
                                        arg.syntax().text_range(),
                                        Severity::Error,
                                        codes::HLS_INVALID_ATTRIBUTE,
                                        "Attribute argument 'depth' must be a positive integer >= 1",
                                        Vec::new(),
                                    );
                                }
                            }
                            _ => {
                                self.emit(
                                    arg.syntax().text_range(),
                                    Severity::Error,
                                    codes::HLS_INVALID_ATTRIBUTE,
                                    format!(
                                        "Unknown '#[pipeline(...)]' argument '{}'",
                                        key.as_deref().unwrap_or("<positional>")
                                    ),
                                    Vec::new(),
                                );
                            }
                        }
                    }
                }
                "share" => {
                    let _ =
                        parse_bool_attr(self.db, file_id, range, "share", &args, &self.scope, true);
                }
                "backpressure" | "target_freq" | "clock_margin" => {
                    self.emit(
                        range,
                        Severity::Error,
                        codes::HLS_INVALID_ATTRIBUTE,
                        format!(
                            "Attribute '#[{name}]' is only valid on an `hls module` or `hls pipeline`, not on a loop"
                        ),
                        Vec::new(),
                    );
                }
                _ => {
                    self.emit(
                        range,
                        Severity::Error,
                        codes::HLS_INVALID_ATTRIBUTE,
                        format!("Unknown HLS loop attribute '#[{name}]'"),
                        Vec::new(),
                    );
                }
            }
        }
    }

    fn check_hls_par(&mut self, par_stat: ast::ParStat) {
        let Some(block) = par_stat.block() else {
            return;
        };
        let branches: Vec<_> = block.hls_statements().collect();
        let mut branch_accesses = Vec::with_capacity(branches.len());

        for branch in &branches {
            let snapshot = self.snapshot_hls_scope();
            self.check_hls_stat(branch.clone());
            self.restore_hls_scope(snapshot);

            let mut access = ParBranchAccess::default();
            let mut local_decls = HashSet::new();
            self.collect_par_branch_access(branch, &mut local_decls, &mut access);
            branch_accesses.push(access);
        }

        let mut reported = HashSet::<(TextRange, &'static str, String)>::new();
        for i in 0..branch_accesses.len() {
            for j in (i + 1)..branch_accesses.len() {
                let left = &branch_accesses[i];
                let right = &branch_accesses[j];

                // 1. Single-port memory conflicts (any combination of read/write)
                for (mem_name, &right_range) in &right.mem_accesses {
                    if let Some(&left_range) = left.mem_accesses.get(mem_name)
                        && reported.insert((
                            right_range,
                            codes::HLS_PAR_MEM_CONFLICT,
                            mem_name.clone(),
                        ))
                    {
                        self.emit(
                            right_range,
                            Severity::Error,
                            codes::HLS_PAR_MEM_CONFLICT,
                            format!(
                                "Parallel `par` branches cannot both access single-port memory '{mem_name}'"
                            ),
                            vec![Label {
                                file: self.file.id(self.db),
                                range: left_range,
                                message: format!("memory '{mem_name}' also accessed here"),
                            }],
                        );
                    }
                }

                // 2. Variable / output / signal write-write and read-write hazards
                for (name, &right_range) in &right.writes {
                    if self.hls_mems.contains(name) {
                        continue;
                    }
                    if let Some(&left_range) = left.writes.get(name) {
                        if reported.insert((
                            right_range,
                            codes::HLS_PAR_WRITE_CONFLICT,
                            name.clone(),
                        )) {
                            self.emit(
                                right_range,
                                Severity::Error,
                                codes::HLS_PAR_WRITE_CONFLICT,
                                format!("Parallel `par` branches cannot both write to '{name}'"),
                                vec![Label {
                                    file: self.file.id(self.db),
                                    range: left_range,
                                    message: format!("'{name}' also written here"),
                                }],
                            );
                        }
                    } else if let Some(&left_range) = left.reads.get(name)
                        && reported.insert((
                            right_range,
                            codes::HLS_PAR_WRITE_CONFLICT,
                            name.clone(),
                        ))
                    {
                        self.emit(
                            right_range,
                            Severity::Error,
                            codes::HLS_PAR_WRITE_CONFLICT,
                            format!(
                                "Parallel `par` branch writes '{name}' while another branch reads it"
                            ),
                            vec![Label {
                                file: self.file.id(self.db),
                                range: left_range,
                                message: format!("'{name}' read in parallel branch here"),
                            }],
                        );
                    }
                }
                for (name, &right_range) in &right.reads {
                    if self.hls_mems.contains(name) {
                        continue;
                    }
                    if let Some(&left_range) = left.writes.get(name)
                        && reported.insert((
                            right_range,
                            codes::HLS_PAR_WRITE_CONFLICT,
                            name.clone(),
                        ))
                    {
                        self.emit(
                            right_range,
                            Severity::Error,
                            codes::HLS_PAR_WRITE_CONFLICT,
                            format!(
                                "Parallel `par` branch reads '{name}' while another branch writes it"
                            ),
                            vec![Label {
                                file: self.file.id(self.db),
                                range: left_range,
                                message: format!("'{name}' written in parallel branch here"),
                            }],
                        );
                    }
                }

                // 3. Concurrent calls to the same sub-HLS instance
                for (callee, &right_range) in &right.calls {
                    if let Some(&left_range) = left.calls.get(callee)
                        && reported.insert((
                            right_range,
                            codes::HLS_PAR_CALL_CONFLICT,
                            callee.clone(),
                        ))
                    {
                        self.emit(
                            right_range,
                            Severity::Error,
                            codes::HLS_PAR_CALL_CONFLICT,
                            format!(
                                "Parallel `par` branches cannot concurrently call HLS instance '{callee}'"
                            ),
                            vec![Label {
                                file: self.file.id(self.db),
                                range: left_range,
                                message: format!("'{callee}' also called here"),
                            }],
                        );
                    }
                }
            }
        }
    }

    fn collect_par_branch_access(
        &self,
        stat: &ast::HlsStat,
        local_decls: &mut HashSet<String>,
        access: &mut ParBranchAccess,
    ) {
        match stat {
            ast::HlsStat::Const(c) => {
                if let Some(expr) = c.value() {
                    self.collect_expr_access(&expr, local_decls, access);
                }
                if let Some(name) = c.name() {
                    local_decls.insert(name.text());
                }
            }
            ast::HlsStat::Sig(s) => {
                if let Some(expr) = s.init() {
                    self.collect_expr_access(&expr, local_decls, access);
                }
                if let Some(name) = s.name() {
                    local_decls.insert(name.text());
                }
            }
            ast::HlsStat::Var(v) => {
                if let Some(expr) = v.init() {
                    self.collect_expr_access(&expr, local_decls, access);
                }
                if let Some(name) = v.name() {
                    local_decls.insert(name.text());
                }
            }
            ast::HlsStat::Mem(m) => {
                if let Some(expr) = m.init() {
                    self.collect_expr_access(&expr, local_decls, access);
                }
                if let Some(name) = m.name() {
                    local_decls.insert(name.text());
                }
            }
            ast::HlsStat::ModuleInst(inst) => {
                if let Some(name) = inst.name() {
                    local_decls.insert(name.text());
                }
            }
            ast::HlsStat::Enum(_) | ast::HlsStat::Struct(_) => {}
            ast::HlsStat::Assign(assign) => {
                if let Some(rhs) = assign.value() {
                    self.collect_expr_access(&rhs, local_decls, access);
                }
                if let Some(target) = assign.target() {
                    for idx_expr in crate::eval::select::signal_selection_exprs(&target) {
                        self.collect_expr_access(&idx_expr, local_decls, access);
                    }
                    if let Some(base) = target.name() {
                        let base_name = base.text();
                        if !local_decls.contains(&base_name) {
                            let range = target.syntax().text_range();
                            if self.hls_mems.contains(&base_name) {
                                access
                                    .mem_accesses
                                    .entry(base_name.clone())
                                    .or_insert(range);
                            }
                            access.writes.entry(base_name).or_insert(range);
                        }
                    }
                }
            }
            ast::HlsStat::Call(call_stat) => {
                if let Some(call) = call_stat.call() {
                    self.collect_call_access(&call, local_decls, access);
                }
            }
            ast::HlsStat::Function(func) => {
                if let Some(call) = func.call() {
                    self.collect_expr_access(&ast::Expr::FunctionCall(call), local_decls, access);
                }
            }
            ast::HlsStat::If(if_stat) => {
                if let Some(cond) = if_stat.condition() {
                    self.collect_expr_access(&cond, local_decls, access);
                }
                if let Some(block) = if_stat.then_block() {
                    let mut inner = local_decls.clone();
                    for s in block.hls_statements() {
                        self.collect_par_branch_access(&s, &mut inner, access);
                    }
                }
                if let Some(else_stat) = if_stat.else_stat() {
                    if let Some(block) = else_stat.block() {
                        let mut inner = local_decls.clone();
                        for s in block.hls_statements() {
                            self.collect_par_branch_access(&s, &mut inner, access);
                        }
                    } else if let Some(nested) = else_stat.if_stat() {
                        self.collect_par_branch_access(
                            &ast::HlsStat::If(nested),
                            local_decls,
                            access,
                        );
                    }
                }
            }
            ast::HlsStat::Case(case_stat) => {
                if let Some(expr) = case_stat.expr() {
                    self.collect_expr_access(&expr, local_decls, access);
                }
                for elem in case_stat.elements() {
                    if let Some(expr) = elem.expr() {
                        self.collect_expr_access(&expr, local_decls, access);
                    }
                    if let Some(block) = elem.block() {
                        let mut inner = local_decls.clone();
                        for s in block.hls_statements() {
                            self.collect_par_branch_access(&s, &mut inner, access);
                        }
                    }
                }
            }
            ast::HlsStat::While(while_stat) => {
                if let Some(cond) = while_stat.condition() {
                    self.collect_expr_access(&cond, local_decls, access);
                }
                if let Some(block) = while_stat.block() {
                    let mut inner = local_decls.clone();
                    for s in block.hls_statements() {
                        self.collect_par_branch_access(&s, &mut inner, access);
                    }
                }
            }
            ast::HlsStat::For(for_stat) => {
                let exprs: Vec<_> = for_stat.expressions().collect();
                let mut inner = local_decls.clone();
                let start_idx = if exprs.len() > 1 {
                    if let ast::Expr::Signal(sig) = &exprs[0]
                        && let Some(name) = sig.name()
                    {
                        inner.insert(name.text());
                    }
                    1
                } else {
                    0
                };
                for expr in &exprs[start_idx..] {
                    self.collect_expr_access(expr, local_decls, access);
                }
                if let Some(block) = for_stat.block() {
                    for s in block.hls_statements() {
                        self.collect_par_branch_access(&s, &mut inner, access);
                    }
                }
            }
            ast::HlsStat::Repeat(repeat) => {
                let exprs: Vec<_> = repeat.expressions().collect();
                let mut inner = local_decls.clone();
                let start_idx = if exprs.len() > 1 {
                    if let ast::Expr::Signal(sig) = &exprs[0]
                        && let Some(name) = sig.name()
                    {
                        inner.insert(name.text());
                    }
                    1
                } else {
                    0
                };
                for expr in &exprs[start_idx..] {
                    self.collect_expr_access(expr, local_decls, access);
                }
                if let Some(block) = repeat.block() {
                    for s in block.hls_statements() {
                        self.collect_par_branch_access(&s, &mut inner, access);
                    }
                }
            }
            ast::HlsStat::Par(par_stat) => {
                if let Some(block) = par_stat.block() {
                    for s in block.hls_statements() {
                        let mut inner = local_decls.clone();
                        self.collect_par_branch_access(&s, &mut inner, access);
                    }
                }
            }
            ast::HlsStat::Block(block) => {
                let mut inner = local_decls.clone();
                for s in block.hls_statements() {
                    self.collect_par_branch_access(&s, &mut inner, access);
                }
            }
        }
    }

    fn collect_call_access(
        &self,
        call: &ast::CallExpr,
        local_decls: &HashSet<String>,
        access: &mut ParBranchAccess,
    ) {
        if let Some(name) = call.name() {
            let callee = name.text();
            if !local_decls.contains(&callee) && self.hls_instances.contains_key(&callee) {
                access
                    .calls
                    .entry(callee)
                    .or_insert_with(|| call.syntax().text_range());
            }
        }
        for arg in call.args() {
            self.collect_expr_access(&arg, local_decls, access);
        }
    }

    fn collect_expr_access(
        &self,
        expr: &ast::Expr,
        local_decls: &HashSet<String>,
        access: &mut ParBranchAccess,
    ) {
        for call in expr.syntax().descendants().filter_map(ast::CallExpr::cast) {
            if let Some(name) = call.name() {
                let callee = name.text();
                if !local_decls.contains(&callee) && self.hls_instances.contains_key(&callee) {
                    access
                        .calls
                        .entry(callee)
                        .or_insert_with(|| call.syntax().text_range());
                }
            }
        }
        for signal in expr.syntax().descendants().filter_map(ast::Signal::cast) {
            let Some(base) = signal.name() else {
                continue;
            };
            let base_name = base.text();
            if local_decls.contains(&base_name) {
                continue;
            }
            let range = signal.syntax().text_range();
            if self.hls_mems.contains(&base_name) {
                access
                    .mem_accesses
                    .entry(base_name.clone())
                    .or_insert(range);
            }
            if self.widths.contains_key(&base_name) {
                access.reads.entry(base_name).or_insert(range);
            }
        }
    }

    fn hls_const_i64(
        &self,
        info: &ExprInfo,
        range: TextRange,
        label: &str,
        code: &'static str,
    ) -> Option<i64> {
        if info.is_poisoned() || matches!(info.value, Value::Undefined(_)) {
            return None;
        }
        if !info.constness.is_known() {
            self.emit(
                range,
                Severity::Error,
                code,
                format!("{label} must be constant"),
                Vec::new(),
            );
            return None;
        }
        let result = info.value.integer().as_ref().and_then(ToPrimitive::to_i64);
        if result.is_none() {
            self.emit(
                range,
                Severity::Error,
                code,
                format!("{label} must fit in an integer"),
                Vec::new(),
            );
        }
        result
    }

    fn collect_hls_module_types(
        &self,
        module: String,
        params: Vec<(String, ExprInfo)>,
        hls_module: &ast::HlsModule,
    ) -> ModuleTypes {
        let mut declarations = self
            .facts
            .signals
            .iter()
            .map(|signal| DeclarationType {
                name: signal.name.clone(),
                kind: signal.kind,
                width: self
                    .widths
                    .get(&signal.name)
                    .cloned()
                    .unwrap_or(Width::Unknown),
                signed: self.signedness.get(&signal.name).copied().unwrap_or(false),
                start: signal.start,
                end: signal.end,
            })
            .collect::<Vec<_>>();

        for repeat in hls_module
            .syntax()
            .descendants()
            .filter_map(ast::RepeatStat::cast)
        {
            let exprs: Vec<_> = repeat.expressions().collect();
            if exprs.len() > 1
                && let ast::Expr::Signal(signal) = &exprs[0]
                && let Some(name) = signal.names().next()
            {
                let range = name.syntax().text_range();
                declarations.push(DeclarationType {
                    name: name.text(),
                    kind: SignalKind::Temporary,
                    width: Width::Bits(32),
                    signed: false,
                    start: u32::from(range.start()),
                    end: u32::from(range.end()),
                });
            }
        }

        for for_stat in hls_module
            .syntax()
            .descendants()
            .filter_map(ast::ForStat::cast)
        {
            let exprs: Vec<_> = for_stat.expressions().collect();
            if exprs.len() > 1
                && let ast::Expr::Signal(signal) = &exprs[0]
                && let Some(name) = signal.names().next()
            {
                let range = name.syntax().text_range();
                declarations.push(DeclarationType {
                    name: name.text(),
                    kind: SignalKind::Temporary,
                    width: Width::Bits(32),
                    signed: false,
                    start: u32::from(range.start()),
                    end: u32::from(range.end()),
                });
            }
        }

        declarations.sort_by_key(|d| (d.start, d.end, d.name.clone()));
        declarations.dedup_by(|a, b| a.start == b.start && a.end == b.end && a.name == b.name);

        let mut expressions = self
            .recorder
            .as_ref()
            .map(|recorder| {
                recorder
                    .borrow()
                    .iter()
                    .map(|(range, info)| ExpressionType {
                        start: u32::from(range.start()),
                        end: u32::from(range.end()),
                        info: info.clone(),
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        expressions.sort_by_key(|e| (e.start, e.end));

        ModuleTypes {
            module,
            params,
            declarations,
            expressions,
            structs: self.scope.local_structs().to_vec(),
        }
    }

    fn resolve_signal_type(&self, signal: &ast::Signal) -> Option<(Width, Option<HlsScalarType>)> {
        enum Part {
            Name(String),
            Selection(ast::BitSelection),
        }
        let parts: Vec<Part> = signal
            .syntax()
            .children()
            .filter_map(|child| {
                if let Some(name) = ast::Name::cast(child.clone()) {
                    Some(Part::Name(name.text()))
                } else {
                    ast::BitSelection::cast(child).map(Part::Selection)
                }
            })
            .collect();
        let names: Vec<String> = parts
            .iter()
            .filter_map(|part| match part {
                Part::Name(n) => Some(n.clone()),
                Part::Selection(_) => None,
            })
            .collect();
        if names.is_empty() {
            return None;
        }
        let (mut resolved_names, mut current_width, mut current_scalar) =
            (1..=names.len()).rev().find_map(|count| {
                let candidate = names[..count].join(".");
                if let Some(w) = self.widths.get(&candidate) {
                    let s = self.hls_scalar_types.get(&candidate).copied();
                    return Some((count, w.clone(), s));
                }
                self.scope
                    .resolve_signal(&names[..count])
                    .map(|info| (count, info.width(), None))
            })?;

        for part in parts {
            match part {
                Part::Name(_) if resolved_names > 0 => resolved_names -= 1,
                Part::Name(member_name) => {
                    let Width::Struct(struct_id) = current_width else {
                        return None;
                    };
                    let struct_type = self.scope.struct_type(struct_id)?;
                    let member = struct_type.members.iter().find(|m| m.name == member_name)?;
                    current_width = member.width.clone();
                    current_scalar = member.scalar;
                }
                Part::Selection(sel) => {
                    if sel.const_selectors().count() > 0 || sel.fixed_width_selectors().count() > 0
                    {
                        for _ in sel.array_indices() {
                            match current_width {
                                Width::Array(_, elem) | Width::UnknownArray(elem) => {
                                    current_width = *elem;
                                }
                                _ => {
                                    current_width = Width::UnknownBits;
                                    break;
                                }
                            }
                        }
                        if matches!(current_width, Width::Bits(_) | Width::UnknownBits) {
                            current_scalar = None;
                            current_width = Width::UnknownBits;
                        } else if let Width::Array(_, elem) | Width::UnknownArray(elem) =
                            &current_width
                        {
                            current_width = Width::UnknownArray(elem.clone());
                        }
                        continue;
                    }
                    for _ in sel.array_indices() {
                        match current_width {
                            Width::Array(_, elem) | Width::UnknownArray(elem) => {
                                current_width = *elem;
                            }
                            Width::Bits(_) | Width::UnknownBits => {
                                current_width = Width::Bits(1);
                                current_scalar = None;
                            }
                            _ => return None,
                        }
                    }
                }
            }
        }
        Some((current_width, current_scalar))
    }

    fn check_leaf_scalar_compat(
        &self,
        target_leaf: Option<HlsScalarType>,
        rhs_leaf: Option<HlsScalarType>,
        range: TextRange,
    ) {
        match (target_leaf, rhs_leaf) {
            (
                Some(HlsScalarType::Float {
                    exp_bits: te,
                    mant_bits: tm,
                }),
                Some(HlsScalarType::Float {
                    exp_bits: re,
                    mant_bits: rm,
                }),
            ) => {
                if (te, tm) != (re, rm) {
                    self.emit(
                        range,
                        Severity::Error,
                        codes::HLS_FLOAT_TYPE_MISMATCH,
                        format!(
                            "Cannot assign '{}' container to '{}' target",
                            float_fmt_name(re, rm),
                            float_fmt_name(te, tm),
                        ),
                        Vec::new(),
                    );
                }
            }
            (
                Some(HlsScalarType::Float {
                    exp_bits: te,
                    mant_bits: tm,
                }),
                Some(HlsScalarType::Int { .. } | HlsScalarType::Fixed { .. }) | None,
            ) => {
                self.emit(
                    range,
                    Severity::Error,
                    codes::HLS_FLOAT_TYPE_MISMATCH,
                    format!(
                        "Cannot assign integer/fixed-point container to '{}' target",
                        float_fmt_name(te, tm),
                    ),
                    Vec::new(),
                );
            }
            (
                Some(HlsScalarType::Int { .. } | HlsScalarType::Fixed { .. }) | None,
                Some(HlsScalarType::Float {
                    exp_bits: re,
                    mant_bits: rm,
                }),
            ) => {
                self.emit(
                    range,
                    Severity::Error,
                    codes::HLS_FLOAT_TYPE_MISMATCH,
                    format!(
                        "Cannot assign '{}' container to integer/fixed-point target",
                        float_fmt_name(re, rm),
                    ),
                    Vec::new(),
                );
            }
            _ => {}
        }
    }

    fn check_hls_typed_assign(
        &self,
        target_width: &Width,
        target_leaf_scalar: Option<HlsScalarType>,
        rhs_value: &ExprInfo,
        rhs_expr: &ast::Expr,
        context: &str,
    ) {
        let range = rhs_expr.syntax().text_range();
        if target_width.is_unknown()
            && let ast::Expr::Signal(sig) = rhs_expr
            && let Some((rhs_w, rhs_leaf)) = self.resolve_signal_type(sig)
            && matches!(rhs_w, Width::Array(..) | Width::UnknownArray(..))
        {
            let _ = self.check_hls_numeric_expr(rhs_expr);
            self.check_leaf_scalar_compat(target_leaf_scalar, rhs_leaf, range);
            return;
        }

        match target_width {
            Width::Array(expected_len, elem_width) => {
                if let ast::Expr::Array(array) = rhs_expr {
                    let elems: Vec<_> = array.elements().collect();
                    if elems.len() != *expected_len as usize {
                        if rhs_value.is_poisoned() {
                            self.emit(
                                range,
                                Severity::Error,
                                INVALID_DIMENSIONS,
                                format!("{context} width is incompatible with the target"),
                                Vec::new(),
                            );
                        } else {
                            self.check_width_assignment(
                                target_width,
                                rhs_value,
                                Some(rhs_expr),
                                range,
                                context,
                            );
                        }
                    } else if !rhs_value.is_poisoned()
                        && !target_leaf_scalar.is_some_and(HlsScalarType::is_float)
                    {
                        self.check_width_assignment(
                            target_width,
                            rhs_value,
                            Some(rhs_expr),
                            range,
                            context,
                        );
                    }
                    let poisoned = ExprInfo::poison();
                    for elem in &elems {
                        self.check_hls_typed_assign(
                            elem_width,
                            target_leaf_scalar,
                            &poisoned,
                            elem,
                            context,
                        );
                    }
                } else {
                    let rhs_d = self.check_hls_numeric_expr(rhs_expr);
                    if matches!(
                        rhs_d,
                        HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
                    ) {
                        self.emit(
                            range,
                            Severity::Error,
                            INVALID_DIMENSIONS,
                            format!("{context} width is incompatible with the target"),
                            Vec::new(),
                        );
                    } else {
                        if let ast::Expr::Signal(sig) = rhs_expr
                            && let Some((_, rhs_leaf)) = self.resolve_signal_type(sig)
                        {
                            self.check_leaf_scalar_compat(target_leaf_scalar, rhs_leaf, range);
                        }
                        self.check_width_assignment(
                            target_width,
                            rhs_value,
                            Some(rhs_expr),
                            range,
                            context,
                        );
                    }
                }
            }
            Width::UnknownArray(elem_width) => {
                if let ast::Expr::Array(array) = rhs_expr {
                    let poisoned = ExprInfo::poison();
                    for elem in array.elements() {
                        self.check_hls_typed_assign(
                            elem_width,
                            target_leaf_scalar,
                            &poisoned,
                            &elem,
                            context,
                        );
                    }
                } else {
                    let _ = self.check_hls_numeric_expr(rhs_expr);
                }
            }
            Width::Struct(_) => {
                let rhs_d = self.check_hls_numeric_expr(rhs_expr);
                if matches!(
                    rhs_d,
                    HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
                ) {
                    self.emit(
                        range,
                        Severity::Error,
                        INVALID_DIMENSIONS,
                        format!("{context} width is incompatible with the target"),
                        Vec::new(),
                    );
                } else {
                    self.check_width_assignment(
                        target_width,
                        rhs_value,
                        Some(rhs_expr),
                        range,
                        context,
                    );
                }
            }
            Width::Bits(_) | Width::UnknownBits | Width::Unknown => {
                if !rhs_value.is_poisoned()
                    && matches!(
                        rhs_value.width(),
                        Width::Array(..) | Width::UnknownArray(..) | Width::Struct(_)
                    )
                {
                    let _ = self.check_hls_numeric_expr(rhs_expr);
                    self.check_width_assignment(
                        target_width,
                        rhs_value,
                        Some(rhs_expr),
                        range,
                        context,
                    );
                    return;
                }
                if matches!(rhs_expr, ast::Expr::Array(_) | ast::Expr::StructConst(_)) {
                    let _ = self.check_hls_numeric_expr(rhs_expr);
                    if !target_width.is_unknown() {
                        self.emit(
                            range,
                            Severity::Error,
                            INVALID_DIMENSIONS,
                            format!("{context} width is incompatible with the target"),
                            Vec::new(),
                        );
                    }
                    return;
                }
                self.check_hls_numeric_assign(target_leaf_scalar, rhs_expr);
                if !target_leaf_scalar.is_some_and(HlsScalarType::is_float) {
                    self.check_width_assignment(
                        target_width,
                        rhs_value,
                        Some(rhs_expr),
                        range,
                        context,
                    );
                }
            }
        }
    }

    fn check_hls_numeric_assign(&self, target_scalar: Option<HlsScalarType>, rhs: &ast::Expr) {
        let rhs_domain = self.check_hls_numeric_expr(rhs);
        let range = rhs.syntax().text_range();
        match (target_scalar, rhs_domain) {
            (
                Some(HlsScalarType::Float {
                    exp_bits: te,
                    mant_bits: tm,
                }),
                HlsNumericDomain::Float(re, rm),
            ) => {
                if (te, tm) != (re, rm) {
                    self.emit(
                        range,
                        Severity::Error,
                        codes::HLS_FLOAT_TYPE_MISMATCH,
                        format!(
                            "Cannot assign '{}' value to '{}' target without an explicit cast ($to_float, $to_float16, or $to_bfloat)",
                            float_fmt_name(re, rm),
                            float_fmt_name(te, tm),
                        ),
                        Vec::new(),
                    );
                }
            }
            (Some(HlsScalarType::Float { .. }), HlsNumericDomain::RealLiteral)
            | (_, HlsNumericDomain::Unknown) => {}
            (
                Some(HlsScalarType::Float {
                    exp_bits: te,
                    mant_bits: tm,
                }),
                HlsNumericDomain::NonFloat,
            ) => {
                self.emit(
                    range,
                    Severity::Error,
                    codes::HLS_FLOAT_TYPE_MISMATCH,
                    format!(
                        "Cannot assign integer/fixed-point value to '{}' target without an explicit cast ($to_float, $to_float16, or $to_bfloat)",
                        float_fmt_name(te, tm),
                    ),
                    Vec::new(),
                );
            }
            (
                Some(HlsScalarType::Int { .. } | HlsScalarType::Fixed { .. }) | None,
                HlsNumericDomain::Float(re, rm),
            ) => {
                self.emit(
                    range,
                    Severity::Error,
                    codes::HLS_FLOAT_TYPE_MISMATCH,
                    format!(
                        "Cannot assign '{}' value to integer/fixed-point target without an explicit cast ($to_int, $to_signed, or $to_fixed)",
                        float_fmt_name(re, rm),
                    ),
                    Vec::new(),
                );
            }
            (Some(HlsScalarType::Int { .. }) | None, HlsNumericDomain::RealLiteral) => {
                self.emit(
                    range,
                    Severity::Error,
                    codes::HLS_FLOAT_TYPE_MISMATCH,
                    "Cannot assign real literal to integer target without an explicit cast",
                    Vec::new(),
                );
            }
            (
                Some(HlsScalarType::Int { .. } | HlsScalarType::Fixed { .. }) | None,
                HlsNumericDomain::NonFloat,
            )
            | (Some(HlsScalarType::Fixed { .. }), HlsNumericDomain::RealLiteral) => {}
        }
    }

    fn check_hls_numeric_expr(&self, expr: &ast::Expr) -> HlsNumericDomain {
        match expr {
            ast::Expr::Literal(lit) => {
                if lit
                    .token()
                    .is_some_and(|tok| tok.kind() == SyntaxKind::REAL)
                {
                    HlsNumericDomain::RealLiteral
                } else {
                    HlsNumericDomain::NonFloat
                }
            }
            ast::Expr::Signal(sig) => {
                for idx in crate::eval::select::signal_selection_exprs(sig) {
                    let idx_d = self.check_hls_numeric_expr(&idx);
                    if matches!(
                        idx_d,
                        HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
                    ) {
                        self.emit(
                            idx.syntax().text_range(),
                            Severity::Error,
                            codes::HLS_FLOAT_TYPE_MISMATCH,
                            "Cannot index a signal or memory with a floating-point expression",
                            Vec::new(),
                        );
                    }
                }
                if let Some((width, scalar)) = self.resolve_signal_type(sig)
                    && matches!(width, Width::Bits(_))
                    && let Some(HlsScalarType::Float {
                        exp_bits,
                        mant_bits,
                    }) = scalar
                {
                    return HlsNumericDomain::Float(exp_bits, mant_bits);
                }
                HlsNumericDomain::NonFloat
            }
            ast::Expr::Group(group) => group.expr().map_or(HlsNumericDomain::Unknown, |inner| {
                self.check_hls_numeric_expr(&inner)
            }),
            ast::Expr::Call(call) => {
                let Some(name_node) = call.name() else {
                    return HlsNumericDomain::Unknown;
                };
                let Some(info) = self.hls_instances.get(&name_node.text()) else {
                    return HlsNumericDomain::Unknown;
                };
                if info.output_widths.len() == 1
                    && matches!(info.output_widths[0].1, Width::Bits(_))
                    && let Some(HlsScalarType::Float {
                        exp_bits,
                        mant_bits,
                    }) = info.output_widths[0].3
                {
                    HlsNumericDomain::Float(exp_bits, mant_bits)
                } else {
                    HlsNumericDomain::NonFloat
                }
            }
            ast::Expr::FunctionCall(call) => {
                let Some(token) = call.function_id() else {
                    return HlsNumericDomain::Unknown;
                };
                let name = token.text();
                let args: Vec<_> = call.args().collect();
                let arg_domains: Vec<_> = args
                    .iter()
                    .map(|arg| self.check_hls_numeric_expr(arg))
                    .collect();
                let range = call.syntax().text_range();
                match name {
                    "$to_float" => HlsNumericDomain::Float(8, 23),
                    "$to_float16" => HlsNumericDomain::Float(5, 10),
                    "$to_bfloat" => HlsNumericDomain::Float(8, 7),
                    "$to_int" | "$to_signed" | "$to_fixed" => {
                        if let Some(HlsNumericDomain::NonFloat) = arg_domains.first() {
                            self.emit(
                                args[0].syntax().text_range(),
                                Severity::Error,
                                codes::HLS_INVALID_FLOAT_OP,
                                format!("'{name}(...)' requires a floating-point operand"),
                                Vec::new(),
                            );
                        }
                        for (idx_arg, domain) in args.iter().zip(arg_domains.iter()).skip(1) {
                            if matches!(
                                domain,
                                HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
                            ) {
                                self.emit(
                                    idx_arg.syntax().text_range(),
                                    Severity::Error,
                                    codes::HLS_INVALID_FLOAT_OP,
                                    format!(
                                        "'{name}(...)' width arguments must be integer constants"
                                    ),
                                    Vec::new(),
                                );
                            }
                        }
                        HlsNumericDomain::NonFloat
                    }
                    "$sqrt" => match arg_domains.first().copied() {
                        Some(HlsNumericDomain::Float(e, m)) => HlsNumericDomain::Float(e, m),
                        Some(HlsNumericDomain::RealLiteral) => HlsNumericDomain::RealLiteral,
                        Some(HlsNumericDomain::NonFloat) => {
                            self.emit(
                                args[0].syntax().text_range(),
                                Severity::Error,
                                codes::HLS_INVALID_FLOAT_OP,
                                "'$sqrt(...)' requires a floating-point operand",
                                Vec::new(),
                            );
                            HlsNumericDomain::Unknown
                        }
                        _ => HlsNumericDomain::Unknown,
                    },
                    "$fixed_point" | "$c_fixed_point" | "$f_fixed_point" => {
                        for (idx, (arg, domain)) in args.iter().zip(arg_domains.iter()).enumerate()
                        {
                            if matches!(domain, HlsNumericDomain::Float(_, _))
                                || (idx > 0 && matches!(domain, HlsNumericDomain::RealLiteral))
                            {
                                self.emit(
                                    arg.syntax().text_range(),
                                    Severity::Error,
                                    codes::HLS_INVALID_FLOAT_OP,
                                    format!(
                                        "Built-in function '{name}' requires constant real/integer arguments"
                                    ),
                                    Vec::new(),
                                );
                            }
                        }
                        HlsNumericDomain::NonFloat
                    }
                    "$width" => {
                        for (arg, domain) in args.iter().zip(arg_domains.iter()) {
                            if matches!(domain, HlsNumericDomain::RealLiteral) {
                                self.emit(
                                    arg.syntax().text_range(),
                                    Severity::Error,
                                    codes::HLS_INVALID_FLOAT_OP,
                                    "Built-in function '$width' cannot be applied to an untyped real literal",
                                    Vec::new(),
                                );
                            }
                        }
                        HlsNumericDomain::NonFloat
                    }
                    _ => {
                        for (arg, domain) in args.iter().zip(arg_domains.iter()) {
                            if matches!(
                                domain,
                                HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
                            ) {
                                self.emit(
                                    range,
                                    Severity::Error,
                                    codes::HLS_INVALID_FLOAT_OP,
                                    format!(
                                        "Built-in function '{name}' cannot be applied to floating-point operand '{}'",
                                        arg.syntax().text()
                                    ),
                                    Vec::new(),
                                );
                            }
                        }
                        HlsNumericDomain::NonFloat
                    }
                }
            }
            ast::Expr::Prefix(prefix) => {
                let Some(inner) = prefix.expr() else {
                    return HlsNumericDomain::Unknown;
                };
                let inner_d = self.check_hls_numeric_expr(&inner);
                match prefix.op() {
                    Some(ast::PrefixOp::Negate) => inner_d,
                    Some(_) => {
                        if matches!(
                            inner_d,
                            HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
                        ) {
                            self.emit(
                                prefix.syntax().text_range(),
                                Severity::Error,
                                codes::HLS_INVALID_FLOAT_OP,
                                "Bitwise, logical, and reduction unary operators are not supported on floating-point values",
                                Vec::new(),
                            );
                            HlsNumericDomain::Unknown
                        } else {
                            HlsNumericDomain::NonFloat
                        }
                    }
                    None => HlsNumericDomain::Unknown,
                }
            }
            ast::Expr::Bin(bin) => {
                let mut exprs = bin.exprs();
                let (Some(lhs), Some(rhs)) = (exprs.next(), exprs.next()) else {
                    return HlsNumericDomain::Unknown;
                };
                let lhs_d = self.check_hls_numeric_expr(&lhs);
                let rhs_d = self.check_hls_numeric_expr(&rhs);
                let range = bin.syntax().text_range();
                let Some(op) = bin.op() else {
                    return HlsNumericDomain::Unknown;
                };

                let any_float_or_real = matches!(
                    lhs_d,
                    HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
                ) || matches!(
                    rhs_d,
                    HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
                );
                if any_float_or_real
                    && !matches!(
                        op,
                        ast::BinOp::Add
                            | ast::BinOp::Subtract
                            | ast::BinOp::Multiply
                            | ast::BinOp::Divide
                            | ast::BinOp::Equal
                            | ast::BinOp::NotEqual
                            | ast::BinOp::LessThan
                            | ast::BinOp::LessEqual
                            | ast::BinOp::GreaterThan
                            | ast::BinOp::GreaterEqual
                    )
                {
                    self.emit(
                        range,
                        Severity::Error,
                        codes::HLS_INVALID_FLOAT_OP,
                        "Operator is not supported on floating-point values (supported: +, -, *, /, ==, !=, <, <=, >, >=)",
                        Vec::new(),
                    );
                    return HlsNumericDomain::Unknown;
                }

                let unified_float = match (lhs_d, rhs_d) {
                    (HlsNumericDomain::NonFloat, HlsNumericDomain::NonFloat)
                    | (HlsNumericDomain::Unknown, HlsNumericDomain::NonFloat)
                    | (HlsNumericDomain::NonFloat, HlsNumericDomain::Unknown) => {
                        return HlsNumericDomain::NonFloat;
                    }
                    (HlsNumericDomain::NonFloat, HlsNumericDomain::RealLiteral)
                    | (HlsNumericDomain::RealLiteral, HlsNumericDomain::NonFloat) => {
                        self.emit(
                            range,
                            Severity::Error,
                            codes::HLS_FLOAT_TYPE_MISMATCH,
                            "Cannot mix real literal and integer/fixed-point operand without an explicit cast ($to_float, $to_float16, $to_bfloat, or $fixed_point)",
                            Vec::new(),
                        );
                        return HlsNumericDomain::Unknown;
                    }
                    (HlsNumericDomain::Unknown, _) | (_, HlsNumericDomain::Unknown) => {
                        return HlsNumericDomain::Unknown;
                    }
                    (HlsNumericDomain::Float(e1, m1), HlsNumericDomain::Float(e2, m2)) => {
                        if (e1, m1) != (e2, m2) {
                            self.emit(
                                range,
                                Severity::Error,
                                codes::HLS_FLOAT_TYPE_MISMATCH,
                                format!(
                                    "Cannot mix '{}' and '{}' operands without an explicit cast ($to_float, $to_float16, or $to_bfloat)",
                                    float_fmt_name(e1, m1),
                                    float_fmt_name(e2, m2),
                                ),
                                Vec::new(),
                            );
                            return HlsNumericDomain::Unknown;
                        }
                        HlsNumericDomain::Float(e1, m1)
                    }
                    (HlsNumericDomain::Float(e, m), HlsNumericDomain::RealLiteral)
                    | (HlsNumericDomain::RealLiteral, HlsNumericDomain::Float(e, m)) => {
                        HlsNumericDomain::Float(e, m)
                    }
                    (HlsNumericDomain::Float(e, m), HlsNumericDomain::NonFloat)
                    | (HlsNumericDomain::NonFloat, HlsNumericDomain::Float(e, m)) => {
                        self.emit(
                            range,
                            Severity::Error,
                            codes::HLS_FLOAT_TYPE_MISMATCH,
                            format!(
                                "Cannot mix '{}' and integer/fixed-point operands without an explicit cast ($to_float, $to_float16, $to_bfloat, $to_int, $to_signed, or $to_fixed)",
                                float_fmt_name(e, m),
                            ),
                            Vec::new(),
                        );
                        return HlsNumericDomain::Unknown;
                    }
                    (HlsNumericDomain::RealLiteral, HlsNumericDomain::RealLiteral) => {
                        HlsNumericDomain::RealLiteral
                    }
                };

                match op {
                    ast::BinOp::Add
                    | ast::BinOp::Subtract
                    | ast::BinOp::Multiply
                    | ast::BinOp::Divide => unified_float,
                    ast::BinOp::Equal
                    | ast::BinOp::NotEqual
                    | ast::BinOp::LessThan
                    | ast::BinOp::LessEqual
                    | ast::BinOp::GreaterThan
                    | ast::BinOp::GreaterEqual => HlsNumericDomain::NonFloat,
                    _ => {
                        self.emit(
                            range,
                            Severity::Error,
                            codes::HLS_INVALID_FLOAT_OP,
                            "Operator is not supported on floating-point values (supported: +, -, *, /, ==, !=, <, <=, >, >=)",
                            Vec::new(),
                        );
                        HlsNumericDomain::Unknown
                    }
                }
            }
            ast::Expr::Ternary(ternary) => {
                if let Some(cond) = ternary.condition() {
                    let cond_d = self.check_hls_numeric_expr(&cond);
                    if matches!(
                        cond_d,
                        HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
                    ) {
                        self.emit(
                            cond.syntax().text_range(),
                            Severity::Error,
                            codes::HLS_FLOAT_TYPE_MISMATCH,
                            "Floating-point value cannot be used directly as a ternary condition; use an explicit comparison such as `x != 0.0`",
                            Vec::new(),
                        );
                    }
                }
                let then_d = ternary.then_expr().map_or(HlsNumericDomain::Unknown, |e| {
                    self.check_hls_numeric_expr(&e)
                });
                let else_d = ternary.else_expr().map_or(HlsNumericDomain::Unknown, |e| {
                    self.check_hls_numeric_expr(&e)
                });
                match (then_d, else_d) {
                    (HlsNumericDomain::Float(e1, m1), HlsNumericDomain::Float(e2, m2)) => {
                        if (e1, m1) == (e2, m2) {
                            HlsNumericDomain::Float(e1, m1)
                        } else {
                            self.emit(
                                ternary.syntax().text_range(),
                                Severity::Error,
                                codes::HLS_FLOAT_TYPE_MISMATCH,
                                format!(
                                    "Ternary branches cannot mix '{}' and '{}' without an explicit cast",
                                    float_fmt_name(e1, m1),
                                    float_fmt_name(e2, m2),
                                ),
                                Vec::new(),
                            );
                            HlsNumericDomain::Unknown
                        }
                    }
                    (HlsNumericDomain::Float(e, m), HlsNumericDomain::RealLiteral)
                    | (HlsNumericDomain::RealLiteral, HlsNumericDomain::Float(e, m)) => {
                        HlsNumericDomain::Float(e, m)
                    }
                    (HlsNumericDomain::Float(e, m), HlsNumericDomain::NonFloat)
                    | (HlsNumericDomain::NonFloat, HlsNumericDomain::Float(e, m)) => {
                        self.emit(
                            ternary.syntax().text_range(),
                            Severity::Error,
                            codes::HLS_FLOAT_TYPE_MISMATCH,
                            format!(
                                "Ternary branches cannot mix '{}' and integer/fixed-point values without an explicit cast",
                                float_fmt_name(e, m),
                            ),
                            Vec::new(),
                        );
                        HlsNumericDomain::Unknown
                    }
                    (HlsNumericDomain::RealLiteral, HlsNumericDomain::NonFloat)
                    | (HlsNumericDomain::NonFloat, HlsNumericDomain::RealLiteral) => {
                        self.emit(
                            ternary.syntax().text_range(),
                            Severity::Error,
                            codes::HLS_FLOAT_TYPE_MISMATCH,
                            "Ternary branches cannot mix real literal and integer/fixed-point values without an explicit cast",
                            Vec::new(),
                        );
                        HlsNumericDomain::Unknown
                    }
                    (HlsNumericDomain::RealLiteral, HlsNumericDomain::RealLiteral) => {
                        HlsNumericDomain::RealLiteral
                    }
                    (HlsNumericDomain::Unknown, _) | (_, HlsNumericDomain::Unknown) => {
                        HlsNumericDomain::Unknown
                    }
                    _ => HlsNumericDomain::NonFloat,
                }
            }
            ast::Expr::Concat(concat) => {
                for elem in concat.elements() {
                    let d = self.check_hls_numeric_expr(&elem);
                    if matches!(
                        d,
                        HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
                    ) {
                        self.emit(
                            elem.syntax().text_range(),
                            Severity::Error,
                            codes::HLS_INVALID_FLOAT_OP,
                            "Bit concatenation `c{...}` cannot contain floating-point operands",
                            Vec::new(),
                        );
                    }
                }
                HlsNumericDomain::NonFloat
            }
            ast::Expr::Dup(dup) => {
                if let Some(lhs) = dup.lhs() {
                    let d = self.check_hls_numeric_expr(&lhs);
                    if matches!(
                        d,
                        HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
                    ) {
                        self.emit(
                            lhs.syntax().text_range(),
                            Severity::Error,
                            codes::HLS_INVALID_FLOAT_OP,
                            "Bit duplication count cannot be a floating-point value",
                            Vec::new(),
                        );
                    }
                }
                if let Some(rhs) = dup.rhs() {
                    let d = self.check_hls_numeric_expr(&rhs);
                    if matches!(
                        d,
                        HlsNumericDomain::Float(_, _) | HlsNumericDomain::RealLiteral
                    ) {
                        self.emit(
                            rhs.syntax().text_range(),
                            Severity::Error,
                            codes::HLS_INVALID_FLOAT_OP,
                            "Bit duplication `Nx{...}` cannot duplicate floating-point operands",
                            Vec::new(),
                        );
                    }
                }
                HlsNumericDomain::NonFloat
            }
            ast::Expr::Array(array) => {
                for elem in array.elements() {
                    let _ = self.check_hls_numeric_expr(&elem);
                }
                HlsNumericDomain::NonFloat
            }
            ast::Expr::StructConst(sc) => {
                let struct_def = sc.struct_type().and_then(|st| {
                    let path: Vec<_> = st.names().map(|n| n.text()).collect();
                    self.scope.resolve_struct(&path)
                });
                let poisoned = ExprInfo::poison();
                for member in sc.members() {
                    if let Some(val) = member.value() {
                        if let Some(ref st) = struct_def
                            && let Some(mname) = member.name().map(|n| n.text())
                            && let Some(mdef) = st.members.iter().find(|m| m.name == mname)
                        {
                            self.check_hls_typed_assign(
                                &mdef.width,
                                mdef.scalar,
                                &poisoned,
                                &val,
                                &format!("Struct member '{mname}'"),
                            );
                        } else {
                            let _ = self.check_hls_numeric_expr(&val);
                        }
                    }
                }
                HlsNumericDomain::NonFloat
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HlsNumericDomain {
    NonFloat,
    Float(u8, u8),
    RealLiteral,
    Unknown,
}

fn float_fmt_name(exp_bits: u8, mant_bits: u8) -> &'static str {
    match (exp_bits, mant_bits) {
        (8, 23) => "float32",
        (5, 10) => "float16",
        (8, 7) => "bfloat16",
        _ => "float",
    }
}

fn parse_constraint_expr(source: &str) -> Option<ast::Expr> {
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
