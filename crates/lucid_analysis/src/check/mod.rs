mod decls;
mod dff;
mod hls;
mod instances;
mod stmts;

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
};

use alchitry_diagnostics::{Diagnostic, Label, Origin, Severity};
use lucid_syntax::ast;
use num_traits::ToPrimitive;
use salsa::Accumulator as _;
use text_size::TextRange;

use crate::codes;
use crate::db::{Db, Diagnostics, Direction, ModuleId, ModuleRef, ParamEnv, Project, SourceFile};
use crate::eval::{EvalDiagnostic, EvalScope, Evaluator};
use crate::global::GlobalScope;
use crate::index::project_index;
use crate::scope::Scope;
use crate::signature::{
    HlsScalarType, ModuleKind, module_interface_with_sim, module_signature_with_sim,
};
use crate::syntax::parse_file;
use crate::value::{Constness, ExprInfo, StructType, Value, Width};

const INVALID_DIMENSIONS: &str = "L0201";
const INVALID_CONSTANT: &str = "L0202";
const WIDTH_TRUNCATION: &str = "L0205";
const DECLARATION_NAME_CASE: &str = "L0301";
const DUPLICATE_BODY_NAME: &str = "L0302";
const WRITE_READ_ONLY: &str = "L0303";
const INVALID_STATEMENT: &str = "L0304";

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct SignalAccess {
    pub name: String,
    pub start: u32,
    pub end: u32,
    pub source: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct ModuleFacts {
    pub reads: Vec<SignalAccess>,
    pub writes: Vec<SignalAccess>,
    pub instances: Vec<InstanceFact>,
    pub signals: Vec<SignalFact>,
    pub always: Vec<AlwaysFlow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct ExpressionType {
    pub start: u32,
    pub end: u32,
    pub info: ExprInfo,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct DeclarationType {
    pub name: String,
    pub kind: SignalKind,
    pub width: Width,
    pub signed: bool,
    pub start: u32,
    pub end: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct ModuleTypes {
    pub module: String,
    pub params: Vec<(String, ExprInfo)>,
    pub declarations: Vec<DeclarationType>,
    pub expressions: Vec<ExpressionType>,
    pub structs: Vec<StructType>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct AlwaysFlow {
    pub source: u32,
    pub start: u32,
    pub end: u32,
    pub latches: Vec<SignalAccess>,
    pub partial_driving: Vec<PartialDrive>,
    pub read_before_write: Vec<SignalAccess>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct PartialDrive {
    pub access: SignalAccess,
    pub mask: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub enum SignalKind {
    Input,
    Output,
    InOut,
    Sig,
    Var,
    Mem,
    Const,
    DffD,
    DffQ,
    Temporary,
    InstanceInput,
    InstanceOutput,
    InstanceInOut,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct SignalFact {
    pub name: String,
    pub kind: SignalKind,
    pub start: u32,
    pub end: u32,
    pub connected: bool,
    pub allow_unconnected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, salsa::SalsaValue)]
pub struct InstanceFact {
    pub module_name: String,
    pub instance_name: String,
    pub params: Vec<(String, ExprInfo)>,
    pub instance_params: Vec<Vec<(String, ExprInfo)>>,
    pub array_sizes: Vec<u32>,
    pub start: u32,
    pub end: u32,
}

#[derive(Clone, Copy)]
pub(crate) struct Declaration {
    pub(crate) range: TextRange,
}

#[derive(Clone, Debug)]
pub(crate) struct HlsInstanceInfo {
    pub(crate) module_name: String,
    pub(crate) input_widths: Vec<(String, Width, Option<HlsScalarType>)>,
    pub(crate) output_widths: Vec<(String, Width, bool, Option<HlsScalarType>)>,
}

pub(crate) struct CheckContext<'db> {
    pub(crate) db: &'db dyn Db,
    pub(crate) file: SourceFile,
    pub(crate) project: Project,
    pub(crate) scope: Scope,
    pub(crate) facts: ModuleFacts,
    pub(crate) widths: HashMap<String, Width>,
    pub(crate) signedness: HashMap<String, bool>,
    pub(crate) directions: HashMap<String, Direction>,
    pub(crate) declarations: HashMap<String, Declaration>,
    pub(crate) readonly: HashSet<String>,
    pub(crate) local_sigs: HashSet<String>,
    pub(crate) local_sig_widths: HashMap<u32, Width>,
    pub(crate) wired_instance_ports: HashSet<String>,
    pub(crate) hls_kind: ModuleKind,
    pub(crate) hls_scalar_types: HashMap<String, HlsScalarType>,
    pub(crate) hls_mems: HashSet<String>,
    pub(crate) hls_instances: HashMap<String, HlsInstanceInfo>,
    pub(crate) always_depth: usize,
    pub(crate) current_source: u32,
    pub(crate) next_source: u32,
    pub(crate) generic: bool,
    pub(crate) recorder: Option<RefCell<HashMap<TextRange, ExprInfo>>>,
}

#[salsa::tracked]
pub fn check_module<'db>(
    db: &'db dyn Db,
    project: Project,
    module: ModuleId<'db>,
    env: ParamEnv<'db>,
) -> ModuleFacts {
    check_module_with_sim(db, project, module, env, false).clone()
}

#[salsa::tracked]
pub fn check_module_with_sim<'db>(
    db: &'db dyn Db,
    project: Project,
    module: ModuleId<'db>,
    env: ParamEnv<'db>,
    simulation: bool,
) -> ModuleFacts {
    check_module_inner(db, project, module, env, false, false, simulation).0
}

#[salsa::tracked]
pub fn module_types<'db>(db: &'db dyn Db, project: Project, module: ModuleId<'db>) -> ModuleTypes {
    module_types_with_sim(db, project, module, false).clone()
}

#[salsa::tracked]
pub fn module_types_with_sim<'db>(
    db: &'db dyn Db,
    project: Project,
    module: ModuleId<'db>,
    simulation: bool,
) -> ModuleTypes {
    let signature = module_signature_with_sim(db, project, module, simulation);
    let values: Vec<(String, ExprInfo)> = signature
        .params
        .iter()
        .map(|param| {
            (
                param.name.clone(),
                ExprInfo::undefined(Width::Unknown, Constness::Fixed),
            )
        })
        .collect();
    let env = ParamEnv::new(db, values);
    check_module_inner(db, project, module, env, true, true, simulation).1
}

#[salsa::tracked]
pub fn module_types_in<'db>(
    db: &'db dyn Db,
    project: Project,
    module: ModuleId<'db>,
    env: ParamEnv<'db>,
) -> ModuleTypes {
    module_types_in_with_sim(db, project, module, env, false).clone()
}

#[salsa::tracked]
pub fn module_types_in_with_sim<'db>(
    db: &'db dyn Db,
    project: Project,
    module: ModuleId<'db>,
    env: ParamEnv<'db>,
    simulation: bool,
) -> ModuleTypes {
    check_module_inner(db, project, module, env, false, true, simulation).1
}

fn check_module_inner<'db>(
    db: &'db dyn Db,
    project: Project,
    module: ModuleId<'db>,
    env: ParamEnv<'db>,
    generic: bool,
    record_types: bool,
    simulation: bool,
) -> (ModuleFacts, ModuleTypes) {
    let file = module.file(db);
    if project.extern_files(db).contains(&file) {
        return (ModuleFacts::default(), ModuleTypes::default());
    }
    let parsed = parse_file(db, file);
    if let Some(hls_module) = parsed.tree().items().find_map(|item| match item {
        ast::Item::HlsModule(hls_module)
            if hls_module
                .name()
                .is_some_and(|name| name.text() == *module.name(db)) =>
        {
            Some(hls_module)
        }
        _ => None,
    }) {
        return hls::check_hls_module(
            db,
            project,
            module,
            &hls_module,
            env,
            generic,
            record_types,
            simulation,
        );
    }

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
        return (ModuleFacts::default(), ModuleTypes::default());
    };

    let index = project_index(db, project);
    let globals = project_global_scope(db, project, index, simulation);
    let interface =
        module_interface_with_sim(db, project, ModuleRef::Lucid(module), env, simulation).clone();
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
        wired_instance_ports: ast_module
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
            .collect(),
        hls_kind: ModuleKind::Rtl,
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
        context.declarations.insert(
            name.clone(),
            Declaration {
                range: ast_module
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
                    .unwrap_or_else(|| TextRange::empty(0.into())),
            },
        );
    }
    let ast_ports: Vec<_> = ast_module
        .port_list()
        .map(|ports| ports.ports().collect())
        .unwrap_or_default();
    for port in &interface.ports {
        let width = ast_ports
            .iter()
            .find(|ast_port| ast_port.name().is_some_and(|name| name.text() == port.name))
            .map(|ast_port| context.resolve_width(ast_port.width()))
            .unwrap_or_else(|| port.width.clone());
        context.scope.add_port(
            port.name.clone(),
            undefined_info(width.clone(), port.signed, Constness::Dynamic),
        );
        context.widths.insert(port.name.clone(), width);
        context.signedness.insert(port.name.clone(), port.signed);
        context.directions.insert(port.name.clone(), port.direction);
        if port.direction == Direction::Input {
            context.readonly.insert(port.name.clone());
        }
        context.record_signal(
            port.name.clone(),
            match port.direction {
                Direction::Input => SignalKind::Input,
                Direction::Output => SignalKind::Output,
                Direction::InOut => SignalKind::InOut,
            },
            ast_ports
                .iter()
                .find(|ast_port| ast_port.name().is_some_and(|name| name.text() == port.name))
                .and_then(|ast_port| ast_port.name())
                .map(|name| name.syntax().text_range())
                .unwrap_or_else(|| TextRange::empty(0.into())),
            true,
        );
        if let Some(name) = ast_module
            .port_list()
            .and_then(|ports| {
                ports.ports().find(|port_dec| {
                    port_dec
                        .name()
                        .is_some_and(|port_name| port_name.text() == port.name)
                })
            })
            .and_then(|port| port.name())
        {
            context.declarations.insert(
                port.name.clone(),
                Declaration {
                    range: name.syntax().text_range(),
                },
            );
        }
    }

    if let Some(body) = ast_module.body() {
        for stat in body.stats() {
            context.check_stat(stat);
        }
    }
    context.check_attributes(&ast_module);
    let module_types = if record_types {
        context.collect_module_types(module.name(db).clone(), env.values(db).clone(), &ast_module)
    } else {
        ModuleTypes::default()
    };
    (context.facts, module_types)
}

impl<'db> CheckContext<'db> {
    fn check_attributes(&self, ast_module: &ast::Module) {
        let mut valid_endpoints: HashSet<String> = HashSet::new();
        for signal in &self.facts.signals {
            match signal.kind {
                SignalKind::Input | SignalKind::Output | SignalKind::InOut => {
                    valid_endpoints.insert(signal.name.clone());
                }
                SignalKind::DffQ => {
                    if let Some(base) = signal.name.strip_suffix(".q") {
                        valid_endpoints.insert(base.to_owned());
                    }
                }
                _ => {}
            }
        }
        for inst in &self.facts.instances {
            valid_endpoints.insert(inst.instance_name.clone());
        }

        for attr in ast_module.attributes() {
            let range = attr.syntax().text_range();
            match attr.parse_timing() {
                Ok(ast::TimingAttribute::AsyncReg) => {
                    self.emit(
                        range,
                        Severity::Error,
                        codes::INVALID_ATTRIBUTE,
                        "'#[async_reg]' must be placed on a 'dff' or module instance, not on a 'module' declaration.",
                        Vec::new(),
                    );
                }
                Ok(
                    ast::TimingAttribute::CdcMaxDelay { from, to, .. }
                    | ast::TimingAttribute::FalsePath { from, to },
                ) => {
                    for endpoint in [&from, &to] {
                        if !valid_endpoints.contains(&endpoint.name) {
                            self.emit(
                                range,
                                Severity::Error,
                                codes::INVALID_ATTRIBUTE,
                                format!(
                                    "Unknown timing attribute endpoint '{}'. Use the name of a port, 'dff', or module instance declared in this module.",
                                    endpoint.name
                                ),
                                Vec::new(),
                            );
                        }
                    }
                }
                Err(ast::TimingAttributeError::UnknownAttribute(name)) => {
                    self.emit(
                        range,
                        Severity::Warning,
                        codes::INVALID_ATTRIBUTE,
                        format!(
                            "Unknown module attribute '#[{name}]'. Supported attributes are '#[cdc_max_delay(src -> dst)]' and '#[false_path(src -> dst)]'."
                        ),
                        Vec::new(),
                    );
                }
                Err(ast::TimingAttributeError::InvalidSyntax(message)) => {
                    self.emit(
                        range,
                        Severity::Error,
                        codes::INVALID_ATTRIBUTE,
                        message,
                        Vec::new(),
                    );
                }
            }
        }

        if let Some(body) = ast_module.body() {
            for node in body.syntax().descendants() {
                let (attrs, is_instance): (Vec<ast::Attribute>, bool) =
                    if let Some(dff) = ast::DffDec::cast(node.clone()) {
                        (dff.attributes().collect(), false)
                    } else if let Some(inst) = ast::ModuleInst::cast(node) {
                        (inst.attributes().collect(), true)
                    } else {
                        continue;
                    };
                for attr in attrs {
                    let range = attr.syntax().text_range();
                    match attr.parse_timing() {
                        Ok(ast::TimingAttribute::AsyncReg) => {}
                        Ok(
                            ast::TimingAttribute::CdcMaxDelay { .. }
                            | ast::TimingAttribute::FalsePath { .. },
                        ) => {
                            self.emit(
                                range,
                                Severity::Error,
                                codes::INVALID_ATTRIBUTE,
                                "CDC path attributes ('#[cdc_max_delay]' / '#[false_path]') must be placed on the 'module' declaration, not on a 'dff' or module instance.",
                                Vec::new(),
                            );
                        }
                        Err(ast::TimingAttributeError::UnknownAttribute(name)) => {
                            // Non-timing attributes on module instances (such as `#[allow(...)]`
                            // and unknown instance attributes) are validated by
                            // `parse_instance_allow_unconnected`.
                            if !is_instance {
                                self.emit(
                                    range,
                                    Severity::Warning,
                                    codes::INVALID_ATTRIBUTE,
                                    format!(
                                        "Unknown dff attribute '#[{name}]'. The only supported dff attribute is '#[async_reg]'."
                                    ),
                                    Vec::new(),
                                );
                            }
                        }
                        Err(ast::TimingAttributeError::InvalidSyntax(message)) => {
                            self.emit(
                                range,
                                Severity::Error,
                                codes::INVALID_ATTRIBUTE,
                                message,
                                Vec::new(),
                            );
                        }
                    }
                }
            }
        }
    }
    pub(crate) fn begin_driver_source(&mut self) -> u32 {
        let previous = self.current_source;
        self.current_source = self.next_source;
        self.next_source = self.next_source.saturating_add(1);
        previous
    }

    pub(crate) fn end_driver_source(&mut self, previous: u32) {
        self.current_source = previous;
    }
    pub(crate) fn emit(
        &self,
        range: TextRange,
        severity: Severity,
        code: &'static str,
        message: impl Into<String>,
        labels: Vec<Label>,
    ) {
        let text = self.file.text(self.db);
        let range_start = u32::from(range.start()) as usize;
        let range_end = u32::from(range.end()) as usize;
        let mut start = range_start.min(text.len());
        let end = range_end.min(text.len()).max(start);
        while let Some(character) = text
            .get(start..end)
            .and_then(|remaining| remaining.chars().next())
            && character.is_whitespace()
        {
            start += character.len_utf8();
        }
        let range = TextRange::new((start as u32).into(), (end as u32).into());
        Diagnostics(Diagnostic {
            severity,
            code,
            message: message.into(),
            file: self.file.id(self.db),
            range,
            labels,
            notes: Vec::new(),
            origin: Origin::LucidSemantic,
        })
        .accumulate(self.db);
    }

    pub(crate) fn missing_dff_suffix(&self, signal: &ast::Signal) -> Option<String> {
        let names: Vec<_> = signal.names().map(|name| name.text()).collect();
        let base = names.first()?;
        if !self.scope.is_dff(base) {
            return None;
        }
        if (1..=names.len()).any(|count| self.scope.resolve_signal(&names[..count]).is_some()) {
            return None;
        }
        if names.len() == 1 || self.scope.dff_has_struct_member(base, &names[1]) {
            Some(base.clone())
        } else {
            None
        }
    }

    pub(crate) fn evaluate(&self, expression: &ast::Expr) -> ExprInfo {
        let mut diagnostics = Vec::new();
        let mut evaluator = Evaluator::new(&self.scope, &mut diagnostics);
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

    fn collect_module_types(
        &self,
        module: String,
        params: Vec<(String, ExprInfo)>,
        ast_module: &ast::Module,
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
        for repeat in ast_module
            .syntax()
            .descendants()
            .filter_map(ast::RepeatStat::cast)
        {
            let Some(ast::Expr::Signal(signal)) = repeat.expressions().next() else {
                continue;
            };
            let Some(name) = signal.names().next() else {
                continue;
            };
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
        declarations.sort_by_key(|declaration| {
            (declaration.start, declaration.end, declaration.name.clone())
        });
        declarations.dedup_by(|left, right| {
            left.start == right.start && left.end == right.end && left.name == right.name
        });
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
        expressions.sort_by_key(|expression| (expression.start, expression.end));
        ModuleTypes {
            module,
            params,
            declarations,
            expressions,
            structs: self.scope.local_structs().to_vec(),
        }
    }

    pub(crate) fn emit_eval_diagnostic(&self, diagnostic: EvalDiagnostic) {
        self.emit(
            diagnostic.range,
            diagnostic.severity,
            diagnostic.code,
            diagnostic.message,
            Vec::new(),
        );
    }

    pub(crate) fn record_reads(&mut self, expression: &ast::Expr) {
        for signal in expression
            .syntax()
            .descendants()
            .filter_map(ast::Signal::cast)
        {
            let names: Vec<_> = signal.names().map(|name| name.text()).collect();
            let Some(base_name) = names.first() else {
                continue;
            };
            let name = (1..=names.len())
                .rev()
                .map(|length| names[..length].join("."))
                .find(|candidate| self.widths.contains_key(candidate))
                .unwrap_or_else(|| base_name.clone());
            if self.widths.contains_key(&name) {
                self.facts.reads.push(access_fact(
                    &name,
                    signal.syntax().text_range(),
                    self.current_source,
                ));
                self.mark_instance_port_connected(&name);
            }
        }
    }

    pub(crate) fn record_write(&mut self, name: &str, range: TextRange) {
        if self.local_sigs.contains(name) {
            return;
        }
        self.facts
            .writes
            .push(access_fact(name, range, self.current_source));
        self.mark_instance_port_connected(name);
    }

    fn mark_instance_port_connected(&mut self, name: &str) {
        if let Some(signal) = self
            .facts
            .signals
            .iter_mut()
            .find(|signal| signal.name == name)
            && matches!(
                signal.kind,
                SignalKind::InstanceInput | SignalKind::InstanceOutput | SignalKind::InstanceInOut
            )
        {
            signal.connected = true;
        }
    }

    pub(crate) fn record_signal(
        &mut self,
        name: String,
        kind: SignalKind,
        range: TextRange,
        connected: bool,
    ) {
        self.record_signal_with_allow(name, kind, range, connected, false);
    }

    pub(crate) fn record_signal_with_allow(
        &mut self,
        name: String,
        kind: SignalKind,
        range: TextRange,
        connected: bool,
        allow_unconnected: bool,
    ) {
        self.facts.signals.push(SignalFact {
            name,
            kind,
            start: u32::from(range.start()),
            end: u32::from(range.end()),
            connected,
            allow_unconnected,
        });
    }

    /// Checks that `value` fits `target`. `expression` is the assigned source (`None` for
    /// shorthand connections such as `.clk`, which name a signal directly); truncation is only
    /// reported for expression kinds where it is likely unintended, see [`warns_on_truncation`].
    pub(crate) fn check_width_assignment(
        &self,
        target: &Width,
        value: &ExprInfo,
        expression: Option<&ast::Expr>,
        range: TextRange,
        context: &str,
    ) {
        if value.is_poisoned() || target.is_unknown() || value.width().is_unknown() {
            return;
        }
        let source = value.width();
        let format_width =
            |w: &Width| w.format_with(&|id| self.scope.struct_type(id).map(|s| s.name));
        if !target.can_assign(&source) {
            self.emit(
                range,
                Severity::Error,
                INVALID_DIMENSIONS,
                format!(
                    "{context} width {} is incompatible with target width {}. Match the dimensions or use '$flatten()' / '$build()'.",
                    format_width(&source),
                    format_width(target),
                ),
                Vec::new(),
            );
        } else if expression.is_none_or(|expression| {
            warns_on_truncation(expression)
                && !(matches!(expression, ast::Expr::Signal(_)) && known_value_fits(value, target))
        }) && target.will_truncate(&source)
        {
            self.emit(
                range,
                Severity::Warning,
                WIDTH_TRUNCATION,
                format!(
                    "{context} value ({}) is wider than target ({}) and will be truncated. Slice the desired bits or widen the target.",
                    format_width(&source),
                    format_width(target),
                ),
                Vec::new(),
            );
        }
    }

    pub(crate) fn resolve_width(&mut self, width: Option<ast::SignalWidth>) -> Width {
        let Some(width) = width else {
            return Width::Bits(1);
        };
        let struct_path = width.struct_type();
        let dimensions: Vec<_> = width.array_sizes().collect();
        let is_struct = struct_path.is_some();
        let mut result = if let Some(struct_path) = &struct_path {
            let path: Vec<_> = struct_path.names().map(|name| name.text()).collect();
            match self.scope.resolve_struct(&path) {
                Some(struct_type) => Width::Struct(struct_type.id),
                None => {
                    self.emit(
                        struct_path.syntax().text_range(),
                        Severity::Error,
                        codes::UNKNOWN_STRUCT,
                        format!(
                            "Unknown struct type '{}'. Check the spelling or declare the struct in this module or a global block.",
                            path.join(".")
                        ),
                        Vec::new(),
                    );
                    Width::Unknown
                }
            }
        } else if let Some(packed_width) = dimensions.last() {
            self.resolve_dimension(packed_width)
                .map(Width::Bits)
                .unwrap_or(Width::UnknownBits)
        } else {
            Width::Bits(1)
        };
        let array_dimensions = if is_struct {
            dimensions.as_slice()
        } else if !dimensions.is_empty() {
            &dimensions[..dimensions.len() - 1]
        } else {
            dimensions.as_slice()
        };
        for size in array_dimensions.iter().rev() {
            result = self
                .resolve_dimension(size)
                .map(|size| Width::Array(size, Box::new(result.clone())))
                .unwrap_or_else(|| Width::UnknownArray(Box::new(result)));
        }
        result
    }

    pub(crate) fn resolve_dimension(&mut self, size: &ast::ArraySize) -> Option<u32> {
        let expression = size.expr()?;
        self.record_reads(&expression);
        let value = self.evaluate(&expression);
        if value.is_poisoned() || matches!(value.value, Value::Undefined(_)) {
            return None;
        }
        let count = value
            .constness
            .is_known()
            .then(|| value.value.integer())
            .flatten()
            .and_then(|value| value.to_u32());
        match count {
            Some(0) => {
                self.emit(
                    expression.syntax().text_range(),
                    Severity::Error,
                    INVALID_CONSTANT,
                    "Array size must be greater than zero. Specify a positive constant integer.",
                    Vec::new(),
                );
                None
            }
            Some(size) => Some(size),
            None => {
                self.emit(
                    expression.syntax().text_range(),
                    Severity::Error,
                    INVALID_CONSTANT,
                    "Array size must be a positive compile-time constant integer (a literal, const, or parameter).",
                    Vec::new(),
                );
                None
            }
        }
    }
}

/// Expression kinds whose truncation is reported, mirroring Alchitry Labs
/// (`BlockParser.exitAssignStat`): signals, struct constants, concatenations, duplications,
/// arrays and literals. Operators such as `a + 1` grow their width by design, so truncating
/// them back (e.g. `a = a + 1`) is intentional and not reported.
pub(crate) fn warns_on_truncation(expression: &ast::Expr) -> bool {
    matches!(
        expression,
        ast::Expr::Signal(_)
            | ast::Expr::StructConst(_)
            | ast::Expr::Concat(_)
            | ast::Expr::Dup(_)
            | ast::Expr::Array(_)
            | ast::Expr::Literal(_)
    )
}

/// Whether a signal with a value known during checking (a `repeat` variable, `const` or param)
/// actually fits `target`. Such signals are declared wider than their values (repeat variables
/// are 32 bits), so their declared width alone would report harmless truncations like `out = i`.
pub(crate) fn known_value_fits(value: &ExprInfo, target: &Width) -> bool {
    let Width::Bits(target_bits) = target else {
        return false;
    };
    value.constness.is_known()
        && value
            .value
            .integer()
            .is_some_and(|integer| crate::value::BitList::minimum_bits(&integer) <= *target_bits)
}

pub(crate) fn undefined_info(width: Width, signed: bool, constness: Constness) -> ExprInfo {
    let value = match width {
        Width::Bits(width) if width <= 1_048_576 => Value::Bits(crate::value::BitList::new(
            vec![crate::value::Bit::Bx; width as usize],
            signed,
        )),
        width => Value::Undefined(width),
    };
    ExprInfo::new(value, constness)
}

fn project_global_scope(
    db: &dyn Db,
    project: Project,
    index: &crate::index::ProjectIndex<'_>,
    simulation: bool,
) -> GlobalScope {
    let mut scope = index
        .globals
        .first()
        .map(|(_, global)| {
            crate::global::global_scope_with_sim(db, project, *global, simulation).clone()
        })
        .unwrap_or_default();
    scope.simulation = simulation;
    scope
}

fn access_fact(name: &str, range: TextRange, source: u32) -> SignalAccess {
    SignalAccess {
        name: name.to_owned(),
        start: u32::from(range.start()),
        end: u32::from(range.end()),
        source,
    }
}
