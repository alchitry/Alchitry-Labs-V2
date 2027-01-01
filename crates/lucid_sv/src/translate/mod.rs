pub(crate) mod expr;
mod globals;
mod hls;
mod instances;
mod module;
mod stmt;
mod types;
mod wrapper;

use std::collections::{BTreeMap, HashMap, HashSet};

use alchitry_diagnostics::{Diagnostic, Origin, Severity};
use lucid_analysis::{
    Db, ModuleRef, ModuleTypes, ParamEnv, Project, SourceFile, global_scope_with_sim,
    module_types_in_with_sim, module_types_with_sim, parse_file, project_index,
    value::{StructType, Value, Width},
};
use lucid_syntax::ast;
use text_size::TextRange;

use crate::{
    ModuleName, PreviewModule, PreviewTranslation, SignalName, SvFile, TranslateOptions,
    Translation,
    monomorphize::{self, ModuleTranslationKind, MonomorphizationPlan},
    names::{legal_name, module_name, parameter_name},
};

use self::{
    expr::LiteralRadix,
    module::{SequentialDff, instance_port_types, module_signals},
};

pub(super) const UNSUPPORTED: &str = "T0001";

pub fn translate(db: &dyn Db, project: Project) -> Translation {
    translate_with(db, project, &TranslateOptions::default())
}

pub fn translate_with(db: &dyn Db, project: Project, options: &TranslateOptions) -> Translation {
    let plan = monomorphize::build_plan(db, project, options);
    translate_with_plan(db, project, options, &plan)
}

/// Synthetic SystemVerilog declarations generated from Lucid globals and modules
/// so `astli` can statically type-check SystemVerilog code that imports
/// `lucid_globals` or instantiates Lucid modules.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SynthesizedSvStubs {
    /// Synthetic `lucid_globals.sv` package, if the project declares any Lucid `global` blocks.
    pub globals_sv: Option<String>,
    /// Synthetic SV module headers for Lucid modules not listed in `exclude_modules`.
    pub modules_sv: Option<String>,
    /// Lucid module names (SV-mangled) whose headers had syntax errors and could not be stubbed.
    pub fallback_known_modules: Vec<String>,
}

/// Generates synthetic SystemVerilog stubs for Lucid `global` blocks and Lucid modules
/// (skipping any module name in `exclude_modules`, e.g. modules already declared in SV).
pub fn synthesize_sv_stubs(
    db: &dyn Db,
    project: Project,
    exclude_modules: &HashSet<String>,
) -> SynthesizedSvStubs {
    let index = project_index(db, project);
    if index.globals.is_empty()
        && !index
            .modules
            .iter()
            .any(|(_, module)| matches!(module, ModuleRef::Lucid(_)))
    {
        return SynthesizedSvStubs::default();
    }

    let options = TranslateOptions::default();
    let global_names: HashSet<String> =
        index.globals.iter().map(|(name, _)| name.clone()).collect();
    let mut struct_layouts = HashMap::new();
    for (_, global) in &index.globals {
        for structure in &global_scope_with_sim(db, project, *global, options.simulation).structs {
            struct_layouts.insert(structure.id, structure.clone());
        }
    }
    let globals = globals::translate_globals(db, project, &index.globals, &global_names, &options);
    let globals_sv = globals.file.map(|file| file.text);

    let module_names: HashMap<String, String> = index
        .modules
        .iter()
        .filter_map(|(name, module)| match module {
            ModuleRef::Lucid(_) => Some((name.clone(), module_name(name))),
            ModuleRef::External(_) => None,
        })
        .collect();
    let module_kinds = HashMap::new();
    let ctx = ProjectContext {
        db,
        project,
        modules: &index.modules,
        module_names,
        module_kinds: &module_kinds,
        global_names,
        struct_layouts,
        global_struct_types: globals.struct_types,
        global_enum_widths: globals.enum_widths,
        global_const_radices: globals.const_radices,
        options,
    };

    let mut lucid_modules: Vec<(&String, lucid_analysis::ModuleId<'_>)> = index
        .modules
        .iter()
        .filter_map(|(name, module)| match *module {
            ModuleRef::Lucid(id) => Some((name, id)),
            ModuleRef::External(_) => None,
        })
        .collect();
    lucid_modules.sort_by_key(|(left, _)| *left);

    let mut modules_text = String::new();
    let mut fallback_known_modules = Vec::new();
    let mut emitted_sv_names = HashSet::new();
    for (lucid_name, module_id) in lucid_modules {
        let sv_name = module_name(lucid_name);
        if exclude_modules.contains(lucid_name)
            || exclude_modules.contains(&sv_name)
            || !emitted_sv_names.insert(sv_name.clone())
        {
            continue;
        }
        match wrapper::emit_sv_stub(&ctx, module_id, lucid_name) {
            Some(stub) => {
                if !modules_text.is_empty() {
                    modules_text.push('\n');
                }
                modules_text.push_str(&stub);
            }
            None => {
                fallback_known_modules.push(sv_name);
            }
        }
    }

    SynthesizedSvStubs {
        globals_sv,
        modules_sv: (!modules_text.is_empty()).then_some(modules_text),
        fallback_known_modules,
    }
}

/// Translates the Lucid modules declared in `file` as a detached standalone
/// unit independent of `project.top` and errors in unrelated project files.
pub fn translate_file_detached(
    db: &dyn Db,
    project: Project,
    file: SourceFile,
    options: &TranslateOptions,
) -> Translation {
    let preview =
        monomorphize::build_preview_plan(db, project, file, &HashMap::new(), options.simulation);
    translate_with_plan(db, project, options, &preview.plan)
}

/// Translates the Lucid modules (and globals) declared in `file` as a detached
/// live preview independent of `project.top` and external SV callers, applying
/// any user-supplied parameter overrides for monomorphized modules.
pub fn translate_file_preview(
    db: &dyn Db,
    project: Project,
    file: SourceFile,
    param_overrides: &HashMap<String, Vec<(String, String)>>,
    options: &TranslateOptions,
) -> PreviewTranslation {
    let preview =
        monomorphize::build_preview_plan(db, project, file, param_overrides, options.simulation);

    // Collect semantic errors from `check_module` on concrete preview specializations
    // (including transitive child specializations) so parameter overrides that trigger
    // negative slice widths, division by zero, or child constraint failures are reported
    // instead of silently emitting invalid SystemVerilog.
    let mut spec_errors: Vec<Vec<Diagnostic>> =
        Vec::with_capacity(preview.plan.specializations.len());
    for spec in &preview.plan.specializations {
        let diags: Vec<Diagnostic> = lucid_analysis::module_diagnostics_in_with_sim(
            db,
            project,
            spec.module_id,
            spec.env,
            options.simulation,
        )
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
        spec_errors.push(diags);
    }

    let spec_index_by_sv_name: HashMap<&str, usize> = preview
        .plan
        .specializations
        .iter()
        .enumerate()
        .map(|(i, s)| (s.sv_name.as_str(), i))
        .collect();

    let collect_tree_errors = |root_idx: usize| -> Vec<Diagnostic> {
        let mut visited = HashSet::new();
        let mut stack = vec![root_idx];
        let mut out = Vec::new();
        while let Some(idx) = stack.pop() {
            if !visited.insert(idx) {
                continue;
            }
            out.extend(spec_errors[idx].iter().cloned());
            for child_sv in preview.plan.specializations[idx].child_specs.values() {
                if let Some(&child_idx) = spec_index_by_sv_name.get(child_sv.as_str()) {
                    stack.push(child_idx);
                }
            }
        }
        out
    };

    let translation = translate_with_plan(db, project, options, &preview.plan);
    let mut all_diagnostics = translation.diagnostics;
    for diags in &spec_errors {
        for d in diags {
            if !all_diagnostics.iter().any(|existing| {
                existing.file == d.file
                    && existing.range == d.range
                    && existing.message == d.message
            }) {
                all_diagnostics.push(d.clone());
            }
        }
    }

    let sv_files_by_name: HashMap<&str, &str> = translation
        .files
        .iter()
        .map(|sv_file| (sv_file.name.as_str(), sv_file.text.as_str()))
        .collect();

    let mut modules = Vec::with_capacity(preview.entries.len() + usize::from(preview.has_globals));
    for entry in preview.entries {
        if let Some(spec_idx) = entry.root_spec_idx {
            let spec = &preview.plan.specializations[spec_idx];
            let has_user_override = param_overrides
                .get(&entry.lucid_name)
                .is_some_and(|pairs| !pairs.is_empty());
            let tree_errs = collect_tree_errors(spec_idx);
            if has_user_override && !tree_errs.is_empty() {
                let mut param_errors: Vec<String> = Vec::new();
                for err in tree_errs {
                    if !param_errors.contains(&err.message) {
                        param_errors.push(err.message);
                    }
                }
                let sv_file_name = format!("{}.sv", spec.sv_name);
                modules.push(PreviewModule {
                    lucid_name: entry.lucid_name,
                    sv_name: spec.sv_name.clone(),
                    sv_file_name,
                    text: String::new(),
                    monomorphized: entry.monomorphized,
                    inlined_params: entry.inlined_params,
                    param_errors,
                });
            } else {
                let sv_file_name = format!("{}.sv", spec.sv_name);
                let text = sv_files_by_name
                    .get(sv_file_name.as_str())
                    .copied()
                    .unwrap_or_default()
                    .to_owned();
                modules.push(PreviewModule {
                    lucid_name: entry.lucid_name,
                    sv_name: spec.sv_name.clone(),
                    sv_file_name,
                    text,
                    monomorphized: entry.monomorphized,
                    inlined_params: entry.inlined_params,
                    param_errors: Vec::new(),
                });
            }
        } else {
            let sv_name = module_name(&entry.lucid_name);
            let sv_file_name = format!("{sv_name}.sv");
            modules.push(PreviewModule {
                lucid_name: entry.lucid_name,
                sv_name,
                sv_file_name,
                text: String::new(),
                monomorphized: entry.monomorphized,
                inlined_params: entry.inlined_params,
                param_errors: entry.param_errors,
            });
        }
    }

    if preview.has_globals
        && let Some(text) = sv_files_by_name.get("lucid_globals.sv")
    {
        modules.push(PreviewModule {
            lucid_name: "lucid_globals".to_owned(),
            sv_name: "lucid_globals".to_owned(),
            sv_file_name: "lucid_globals.sv".to_owned(),
            text: (*text).to_owned(),
            monomorphized: false,
            inlined_params: Vec::new(),
            param_errors: Vec::new(),
        });
    }

    PreviewTranslation {
        modules,
        diagnostics: all_diagnostics,
    }
}

fn translate_with_plan(
    db: &dyn Db,
    project: Project,
    options: &TranslateOptions,
    plan: &MonomorphizationPlan<'_>,
) -> Translation {
    let index = project_index(db, project);
    let module_names = index
        .modules
        .iter()
        .filter_map(|(name, module)| match module {
            ModuleRef::Lucid(_) => Some((name.clone(), module_name(name))),
            ModuleRef::External(_) => None,
        })
        .collect::<HashMap<_, _>>();
    let global_names = index
        .globals
        .iter()
        .map(|(name, _)| name.clone())
        .collect::<HashSet<_>>();
    let mut struct_layouts = HashMap::new();
    for (_, global) in &index.globals {
        for structure in &global_scope_with_sim(db, project, *global, options.simulation).structs {
            struct_layouts.insert(structure.id, structure.clone());
        }
    }
    let mut result = Translation::default();
    let globals = globals::translate_globals(db, project, &index.globals, &global_names, options);
    if let Some(global_file) = globals.file {
        result.files.push(global_file);
    }
    result.diagnostics.extend(globals.diagnostics);

    let ctx = ProjectContext {
        db,
        project,
        modules: &index.modules,
        module_names,
        module_kinds: &plan.kinds,
        global_names,
        struct_layouts,
        global_struct_types: globals.struct_types,
        global_enum_widths: globals.enum_widths,
        global_const_radices: globals.const_radices,
        options: options.clone(),
    };

    let mut hls_ir_modules = Vec::new();
    let mut hls_meta: BTreeMap<
        String,
        (
            String,
            String,
            alchitry_diagnostics::FileId,
            TextRange,
            &ModuleTypes,
        ),
    > = BTreeMap::new();

    for spec in &plan.specializations {
        let source = spec.module_id.file(db);
        let Some(ast_module) = find_ast_module(db, source, &spec.lucid_name) else {
            if let Some(ast_hls) = find_ast_hls_module(db, source, &spec.lucid_name) {
                let facts = module_types_in_with_sim(
                    db,
                    project,
                    spec.module_id,
                    spec.env,
                    options.simulation,
                );
                let (ir, diags) = hls::lower_hls_specialization(&ctx, spec, &ast_hls, facts);
                result.diagnostics.extend(diags);
                if let Some(ir) = ir {
                    hls_meta.insert(
                        spec.sv_name.clone(),
                        (
                            spec.lucid_name.clone(),
                            source.path(db).display().to_string(),
                            source.id(db),
                            ast_hls.syntax().text_range(),
                            facts,
                        ),
                    );
                    hls_ir_modules.push(ir);
                }
            }
            continue;
        };
        let facts = if spec.monomorphized {
            module_types_in_with_sim(db, project, spec.module_id, spec.env, options.simulation)
        } else {
            module_types_with_sim(db, project, spec.module_id, options.simulation)
        };
        let file_id = source.id(db);
        let param_names: HashSet<String> = ast_module
            .param_list()
            .map(|parameters| {
                parameters
                    .params()
                    .filter_map(|parameter| parameter.name().map(|name| name.text()))
                    .collect()
            })
            .unwrap_or_default();
        let param_map = param_names
            .iter()
            .map(|name| (name.clone(), parameter_name(name)))
            .collect();
        let mut struct_types = ctx.global_struct_types.clone();
        let mut enum_widths = ctx.global_enum_widths.clone();
        enum_widths.extend(
            ast_module
                .body()
                .map(|body| {
                    body.stats()
                        .filter_map(|stat| match stat {
                            ast::Stat::Enum(enum_dec) => {
                                let name = enum_dec.name()?.text();
                                Some((name, enum_bit_width(enum_dec.variants().count())))
                            }
                            _ => None,
                        })
                        .collect::<HashMap<_, _>>()
                })
                .unwrap_or_default(),
        );
        struct_types.extend(
            ast_module
                .body()
                .map(|body| body.stats().collect::<Vec<_>>())
                .into_iter()
                .flatten()
                .filter_map(|stat| match stat {
                    ast::Stat::Struct(structure) => {
                        let name = structure.name()?.text();
                        Some((name.clone(), format!("T_{name}")))
                    }
                    _ => None,
                })
                .collect::<HashMap<_, _>>(),
        );
        let instance_types = instance_port_types(
            db,
            &ast_module,
            ctx.modules,
            &struct_types,
            &ctx.global_names,
        );
        let mut state = ModuleState::new(file_id, spec.sv_name.clone(), facts);
        state.monomorphized = spec.monomorphized;
        state.param_names = param_names;
        state.param_map = param_map;
        state.param_values = spec.param_values.iter().cloned().collect();
        state.child_specs = spec.child_specs.clone();
        state.child_envs = spec.child_envs.clone();
        state.external_sv_params = spec.external_sv_params.clone();
        state.struct_types = struct_types;
        state.enum_widths = enum_widths;
        state.instance_types = instance_types;
        let mut translator = Translator { ctx: &ctx, state };
        let text = translator.module(&ast_module);
        result.diagnostics.extend(translator.state.diagnostics);
        let mut all_structs: HashMap<u32, &StructType> =
            ctx.struct_layouts.iter().map(|(&id, s)| (id, s)).collect();
        for structure in &facts.structs {
            all_structs.insert(structure.id, structure);
        }
        let sv_name = format!("{}.sv", spec.sv_name);
        let file_name = source.path(db).display().to_string();
        result.name_map.modules.push(ModuleName {
            lucid_module: spec.lucid_name.clone(),
            lucid_file: file_name,
            sv_module: spec.sv_name.clone(),
            sv_file: sv_name.clone(),
            signals: module_signals(facts, &translator.state.signal_widths, &all_structs),
            instances: module::module_instances(&ast_module, &ctx.module_names),
            timing_constraints: module::module_timing_constraints(&ast_module),
        });
        result.files.push(SvFile {
            name: sv_name,
            text,
        });
    }

    if !hls_ir_modules.is_empty() {
        let compile_opts = lucid_calyx::CompileOptions {
            target: options.target_family,
            clock_period_ns: options.clock_period_ns,
            optimize: true,
            disable_sharing: false,
        };
        let program = lucid_calyx::hir::HlsProgram {
            modules: hls_ir_modules,
        };
        match lucid_calyx::compile_hls_program(&program, &compile_opts) {
            Ok(compiled) => {
                if !compiled.primitives_sv.is_empty() {
                    result.files.push(SvFile {
                        name: "alchitry_hls_primitives.sv".to_owned(),
                        text: compiled.primitives_sv,
                    });
                }
                for compiled_mod in compiled.modules {
                    let sv_file = format!("{}.sv", compiled_mod.name);
                    if let Some((lucid_module, lucid_file, _, _, facts)) =
                        hls_meta.get(&compiled_mod.name)
                    {
                        let signals = compiled
                            .signal_maps
                            .get(&compiled_mod.name)
                            .map(|entries| {
                                entries
                                    .iter()
                                    .map(|(lucid_name, sv_name, kind)| {
                                        let decl = facts
                                            .declarations
                                            .iter()
                                            .find(|d| d.name == *lucid_name);
                                        SignalName {
                                            lucid_name: lucid_name.clone(),
                                            sv_name: sv_name.clone(),
                                            kind: kind.clone(),
                                            start: decl.map_or(0, |d| d.start),
                                            end: decl.map_or(0, |d| d.end),
                                            shape: None,
                                            dims: Vec::new(),
                                            signed: decl.is_some_and(|d| d.signed),
                                        }
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        result.name_map.modules.push(ModuleName {
                            lucid_module: lucid_module.clone(),
                            lucid_file: lucid_file.clone(),
                            sv_module: compiled_mod.name.clone(),
                            sv_file: sv_file.clone(),
                            signals,
                            instances: Vec::new(),
                            timing_constraints: Vec::new(),
                        });
                    }
                    result.files.push(SvFile {
                        name: sv_file,
                        text: compiled_mod.sv,
                    });
                }
                result.hls_reports = compiled.reports;
            }
            Err(err) => {
                let (file, range) = hls_meta
                    .values()
                    .next()
                    .map(|(_, _, file, range, _)| (*file, *range))
                    .unwrap_or_else(|| {
                        (alchitry_diagnostics::FileId(0), TextRange::empty(0.into()))
                    });
                result.diagnostics.push(Diagnostic {
                    origin: Origin::Translator,
                    severity: Severity::Error,
                    code: UNSUPPORTED,
                    file,
                    range,
                    message: format!("HLS compilation failed: {err}"),
                    labels: Vec::new(),
                    notes: Vec::new(),
                });
            }
        }
    }

    for (lucid_name, spec_indices) in &plan.sv_wrappers {
        let Some(first_idx) = spec_indices.first().copied() else {
            continue;
        };
        let module_id = plan.specializations[first_idx].module_id;
        let specs: Vec<_> = spec_indices
            .iter()
            .map(|&idx| &plan.specializations[idx])
            .collect();
        if let Some(wrapper_text) = wrapper::emit_sv_wrapper(&ctx, module_id, lucid_name, &specs) {
            let wrapper_sv_name = module_name(lucid_name);
            let wrapper_file = format!("{wrapper_sv_name}.sv");
            let lucid_file = module_id.file(db).path(db).display().to_string();
            let wrapper_instances = specs
                .iter()
                .enumerate()
                .map(|(idx, spec)| {
                    let wrapper_inst = format!(
                        "{}{idx}.{}",
                        alchitry_diagnostics::synthetic_files::LUCID_MONO_GEN_PREFIX,
                        alchitry_diagnostics::synthetic_files::LUCID_MONO_INSTANCE_NAME
                    );
                    crate::InstanceName {
                        lucid_name: wrapper_inst.clone(),
                        sv_name: wrapper_inst,
                        lucid_module: spec.lucid_name.clone(),
                        sv_module: spec.sv_name.clone(),
                        array_dims: 0,
                        start: 0,
                        end: 0,
                    }
                })
                .collect();
            result.name_map.sv_modules.push(ModuleName {
                lucid_module: lucid_name.clone(),
                lucid_file,
                sv_module: wrapper_sv_name,
                sv_file: wrapper_file.clone(),
                signals: Vec::new(),
                instances: wrapper_instances,
                timing_constraints: Vec::new(),
            });
            result.files.push(SvFile {
                name: wrapper_file,
                text: wrapper_text,
            });
        }
    }

    result.files.sort_by(|left, right| {
        let rank = |name: &str| match name {
            "lucid_globals.sv" => 0u8,
            "alchitry_hls_primitives.sv" => 1u8,
            _ => 2u8,
        };
        rank(&left.name)
            .cmp(&rank(&right.name))
            .then_with(|| left.name.cmp(&right.name))
    });
    result
}

pub(super) struct ProjectContext<'a> {
    pub(super) db: &'a dyn Db,
    pub(super) project: Project,
    pub(super) modules: &'a [(String, ModuleRef<'a>)],
    pub(super) module_names: HashMap<String, String>,
    pub(super) module_kinds: &'a HashMap<String, ModuleTranslationKind>,
    pub(super) global_names: HashSet<String>,
    pub(super) struct_layouts: HashMap<u32, StructType>,
    pub(super) global_struct_types: HashMap<String, String>,
    pub(super) global_enum_widths: HashMap<String, u32>,
    pub(super) global_const_radices: HashMap<String, LiteralRadix>,
    pub(super) options: TranslateOptions,
}

pub(super) struct ModuleState<'a> {
    pub(super) file_id: alchitry_diagnostics::FileId,
    pub(super) sv_module: String,
    pub(super) types: &'a ModuleTypes,
    pub(super) monomorphized: bool,
    pub(super) param_names: HashSet<String>,
    /// Lucid parameter name to the SystemVerilog name used in this context.
    pub(super) param_map: HashMap<String, String>,
    /// Concrete parameter values when `monomorphized` is true.
    pub(super) param_values: HashMap<String, Value>,
    /// Resolved target SV module names for monomorphized child instantiations: `(inst_start, elem_idx) -> sv_name`.
    pub(super) child_specs: HashMap<(u32, usize), String>,
    /// Resolved concrete `ParamEnv`s for monomorphized child instantiations: `(inst_start, elem_idx) -> env`.
    pub(super) child_envs: HashMap<(u32, usize), ParamEnv<'a>>,
    /// Resolved SV parameter literals for external SV instantiations: `inst_start -> per-element sorted (param, literal)`.
    pub(super) external_sv_params: HashMap<u32, Vec<Vec<(String, String)>>>,
    pub(super) struct_types: HashMap<String, String>,
    pub(super) enum_widths: HashMap<String, u32>,
    pub(super) const_radices: HashMap<String, LiteralRadix>,
    pub(super) signal_widths: HashMap<String, Width>,
    pub(super) instance_types: HashMap<String, String>,
    pub(super) current_global: Option<String>,
    pub(super) dffs: HashSet<String>,
    pub(super) instances: HashSet<String>,
    pub(super) local_enums: HashSet<String>,
    /// Repeat variables and always-block signals currently in scope.
    pub(super) local_names: Vec<(String, String)>,
    pub(super) always_locals: HashMap<u32, String>,
    pub(super) local_signed: HashMap<String, bool>,
    pub(super) bound_inouts: HashSet<String>,
    pub(super) external_inout_nets: HashMap<String, String>,
    pub(super) written_external_inouts: HashSet<String>,
    pub(super) sequential: Vec<SequentialDff>,
    pub(super) diagnostics: Vec<Diagnostic>,
    pub(super) reverse_functions: BTreeMap<(String, String), String>,
    pub(super) symbolic_dimensions: HashMap<String, Vec<String>>,
    pub(super) struct_array_widths: HashMap<String, String>,
    pub(super) flattened_signals: HashSet<String>,
}

impl<'a> ModuleState<'a> {
    pub(super) fn new(
        file_id: alchitry_diagnostics::FileId,
        sv_module: String,
        types: &'a ModuleTypes,
    ) -> Self {
        Self {
            file_id,
            sv_module,
            types,
            monomorphized: false,
            param_names: HashSet::new(),
            param_map: HashMap::new(),
            param_values: HashMap::new(),
            child_specs: HashMap::new(),
            child_envs: HashMap::new(),
            external_sv_params: HashMap::new(),
            struct_types: HashMap::new(),
            enum_widths: HashMap::new(),
            const_radices: HashMap::new(),
            signal_widths: HashMap::new(),
            instance_types: HashMap::new(),
            current_global: None,
            dffs: HashSet::new(),
            instances: HashSet::new(),
            local_enums: HashSet::new(),
            local_names: Vec::new(),
            always_locals: HashMap::new(),
            local_signed: HashMap::new(),
            bound_inouts: HashSet::new(),
            external_inout_nets: HashMap::new(),
            written_external_inouts: HashSet::new(),
            sequential: Vec::new(),
            diagnostics: Vec::new(),
            reverse_functions: BTreeMap::new(),
            symbolic_dimensions: HashMap::new(),
            struct_array_widths: HashMap::new(),
            flattened_signals: HashSet::new(),
        }
    }
}

pub(super) struct Translator<'ctx, 'a> {
    pub(super) ctx: &'ctx ProjectContext<'a>,
    pub(super) state: ModuleState<'a>,
}

impl<'ctx, 'a> Translator<'ctx, 'a> {
    /// A translator for expressions of a child module, with its parameters renamed.
    pub(super) fn derived(
        &self,
        types: &'a ModuleTypes,
        lucid_module: &str,
        param_map: HashMap<String, String>,
    ) -> Translator<'ctx, 'a> {
        let mut state = ModuleState::new(self.state.file_id, module_name(lucid_module), types);
        state.param_names = param_map.keys().cloned().collect();
        state.param_map = param_map;
        state.struct_types = self.state.struct_types.clone();
        state.enum_widths = self.state.enum_widths.clone();
        Translator {
            ctx: self.ctx,
            state,
        }
    }

    pub(super) fn param_sv(&self, name: &str) -> String {
        self.state
            .param_map
            .get(name)
            .cloned()
            .unwrap_or_else(|| parameter_name(name))
    }

    pub(super) fn unsupported(&mut self, range: TextRange, message: &str) {
        self.state.diagnostics.push(Diagnostic {
            severity: Severity::Error,
            code: UNSUPPORTED,
            message: message.to_owned(),
            file: self.state.file_id,
            range,
            labels: Vec::new(),
            notes: Vec::new(),
            origin: Origin::Translator,
        });
    }
}

pub(crate) fn find_ast_module(db: &dyn Db, file: SourceFile, name: &str) -> Option<ast::Module> {
    let parsed = parse_file(db, file);
    parsed.tree().items().find_map(|item| match item {
        ast::Item::Module(ast_module)
            if ast_module
                .name()
                .is_some_and(|module_name| module_name.text() == name) =>
        {
            Some(ast_module)
        }
        _ => None,
    })
}

pub(super) fn find_ast_hls_module(
    db: &dyn Db,
    source: SourceFile,
    name: &str,
) -> Option<ast::HlsModule> {
    parse_file(db, source)
        .tree()
        .items()
        .find_map(|item| match item {
            ast::Item::HlsModule(ast_module)
                if ast_module
                    .name()
                    .is_some_and(|module_name| module_name.text() == name) =>
            {
                Some(ast_module)
            }
            _ => None,
        })
}

pub(super) fn resolve_struct_sv_type(
    struct_type: &ast::StructType,
    global_names: &HashSet<String>,
    struct_types: &HashMap<String, String>,
    current_global: Option<&str>,
) -> Option<String> {
    let names = struct_type
        .names()
        .map(|name| name.text())
        .collect::<Vec<_>>();
    let name = names.last()?;
    if names.len() == 1
        && let Some(global) = current_global
        && let Some(sv_type) = struct_types.get(&format!("{global}.{name}"))
    {
        return Some(sv_type.clone());
    }
    let key = if names.len() > 1 && global_names.contains(&names[0]) {
        format!("{}.{}", names[0], name)
    } else {
        name.clone()
    };
    Some(
        struct_types
            .get(&key)
            .cloned()
            .unwrap_or_else(|| format!("T_{key}")),
    )
}

pub(super) fn strip_dff_suffix(name: &str) -> &str {
    name.strip_suffix(".d")
        .or_else(|| name.strip_suffix(".q"))
        .unwrap_or(name)
}

/// A packed `[msb:0]` range for a dimension size, folding numeric sizes as Labs does.
pub(super) fn packed_dimension(size: &str) -> String {
    match size.trim().parse::<u64>() {
        Ok(size) if size > 0 => format!("[{}:0]", size - 1),
        _ => format!("[({size})-1:0]"),
    }
}

pub(super) fn spaced(dims: &str) -> String {
    if dims.is_empty() {
        String::new()
    } else {
        format!(" {dims}")
    }
}

pub(super) fn comma_suffix(index: usize, len: usize) -> &'static str {
    if index + 1 == len { "" } else { "," }
}

pub(super) fn push_localparam(output: &mut String, ty: &str, name: &str, value: &str) {
    output.push_str(&format!("    localparam {ty}{name} = {value};\n"));
}

pub(super) fn enum_member_name(enum_name: &str, member: &str) -> String {
    legal_name(format!("E_{enum_name}_{member}"))
}

pub(super) fn enum_bit_width(variants: usize) -> u32 {
    variants.max(2).next_power_of_two().trailing_zeros()
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, path::PathBuf};

    use alchitry_diagnostics::{FileId, Severity};
    use lucid_analysis::{
        AnalysisDatabase, Direction, ExternalModule, ModuleInterface, ParamInfo, PortInfo, Project,
        SourceFile,
        value::{BitList, Value, Width},
    };
    use num_bigint::BigInt;

    use crate::{TranslateOptions, translate, translate_with};

    fn assert_sv_clean(files: &[crate::SvFile]) {
        let sources = files
            .iter()
            .enumerate()
            .map(|(index, file)| sv_adapter::SvSource {
                file: FileId(100 + index as u32),
                path: PathBuf::from(&file.name),
                text: file.text.clone(),
            })
            .collect::<Vec<_>>();
        let analysis = sv_adapter::analyze(&sources, &[], &sv_adapter::SvOptions::default());
        assert!(
            analysis
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity != Severity::Error),
            "{:#?}\nfiles:\n{}",
            analysis.diagnostics,
            files
                .iter()
                .map(|f| format!("--- {} ---\n{}", f.name, f.text))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    #[test]
    fn translates_parameterized_module_header_and_comb_body() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(4),
            PathBuf::from("src/counter.luc"),
            "module counter #(WIDTH = 8, DEPTH = WIDTH + 1) (input clk, input data[WIDTH], output out[WIDTH]) {\n    sig next[WIDTH] = data\n    always {\n        out = next + DEPTH\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        assert_eq!(translated.files.len(), 1);
        // Dependent parameter default (`DEPTH = WIDTH + 1`) triggers clean monomorphization.
        assert!(translated.files[0].text.contains("module counter ("));
        assert!(!translated.files[0].text.contains("$bits("));
        assert!(
            translated.files[0]
                .text
                .contains("input logic [(8)-1:0] data")
        );
        assert!(translated.files[0].text.contains("always_comb"));
        assert!(
            translated.files[0].text.contains("(next + 5'b01001)"),
            "{}",
            translated.files[0].text
        );
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn keeps_trivial_parameterized_module_generic() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(5),
            PathBuf::from("src/id_tag.luc"),
            "module id_tag #(ID = 8h42, WIDTH = 8) (input clk, input data[WIDTH], output out[WIDTH], output tag[8]) {\n    dff q[WIDTH] (.clk(clk))\n    always {\n        q.d = data\n        out = q.q\n        tag = ID\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        assert_eq!(translated.files.len(), 1);
        let text = &translated.files[0].text;
        assert!(text.contains("module id_tag #("), "{text}");
        assert!(text.contains("parameter ID = "), "{text}");
        assert!(text.contains("parameter WIDTH = "), "{text}");
        assert!(text.contains("input logic [(WIDTH)-1:0] data"), "{text}");
        assert!(text.contains("tag = ID;"), "{text}");
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn name_map_json_round_trips_modules_and_signals() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(4),
            PathBuf::from("src/counter.luc"),
            "module counter (input clk, input data[8], output out[8]) {\n    sig next[8] = data\n    always {\n        out = next\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);
        let names = translated.name_map_json().unwrap();
        assert!(names.contains("\"sv_module\": \"counter\""));
        assert!(names.contains("next"));
        assert_eq!(
            serde_json::from_str::<crate::NameMap>(&names).unwrap(),
            translated.name_map
        );
    }

    #[test]
    fn translates_connection_block_port_inheritance() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(7),
            PathBuf::from("src/hierarchy.luc"),
            "module child (input clk, input a[4], output out[4]) {\n    always {\n        out = a\n    }\n}\nmodule top (input clk, input a[4], output out[4]) {\n    .clk(clk) {\n        child connected(.a(a), .out(out))\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let top = translated
            .files
            .iter()
            .find(|file| file.name == "top.sv")
            .unwrap();
        for expected in [".clk(clk)", ".a(a)", ".out(out)"] {
            assert!(
                top.text.contains(expected),
                "missing {expected}:\n{}",
                top.text
            );
        }
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn translates_parameterized_instance_array_generate_loop_and_slicing() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(7),
            PathBuf::from("src/hierarchy.luc"),
            "module child (input clk, input a[4], output out[4]) {\n    always {\n        out = a\n    }\n}\nmodule top #(COUNT = 4) (input clk, input many[COUNT][4], output outs[COUNT][4]) {\n    .clk(clk) {\n        child arrayed[COUNT](.a(many), .out(outs))\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let top = translated
            .files
            .iter()
            .find(|file| file.name == "top.sv")
            .unwrap();
        for expected in [
            "genvar idx_0_arrayed;",
            "for (idx_0_arrayed = 0; idx_0_arrayed < 4; idx_0_arrayed = idx_0_arrayed + 1)",
            "logic [(4 * 4)-1:0] M_arrayed_a;",
            "assign M_arrayed_a = many;",
            ".a(M_arrayed_a[(idx_0_arrayed) * (4) +: (4)])",
            "assign outs = M_arrayed_out;",
            ".out(M_arrayed_out[(idx_0_arrayed) * (4) +: (4)])",
        ] {
            assert!(
                top.text.contains(expected),
                "missing {expected}:\n{}",
                top.text
            );
        }
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn translates_packed_struct_declarations_members_and_constants() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(8),
            PathBuf::from("src/packet.luc"),
            "module packet (input input_data<Packet>, output result<Packet>) {\n    struct Packet { signed header[8], payload[16], }\n    always {\n        result = <Packet>(.header(input_data.header), .payload(input_data.payload))\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("typedef struct packed"));
        assert!(text.contains("logic signed [7:0] header"));
        assert!(text.contains("input T_Packet input_data"), "{text}");
        assert!(text.contains("input_data.header"));
        assert!(
            text.contains("'{header: input_data.header, payload: input_data.payload}"),
            "{text}"
        );
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn translates_flattened_string_constant_array() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(82),
            PathBuf::from("src/text_rom.luc"),
            "module text_rom (input address[2], output letter[8]) {\n    const TEXT = $reverse(\"ABCD\")\n    always {\n        letter = TEXT[address]\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text_rom = translated
            .files
            .iter()
            .find(|file| file.name == "text_rom.sv")
            .unwrap();
        assert!(
            text_rom.text.contains("localparam logic [(32)-1:0] TEXT ="),
            "{}",
            text_rom.text
        );
        assert!(
            text_rom.text.contains("TEXT[(address) * (8) +: (8)]"),
            "{}",
            text_rom.text
        );
    }

    #[test]
    fn translates_flattened_struct_constant_array() {
        let db = AnalysisDatabase::default();
        let global = SourceFile::new(
            &db,
            FileId(81),
            PathBuf::from("src/bus.luc"),
            "global Bus {\n    struct word { x[8], y[8] }\n}\n".to_owned(),
        );
        let source = SourceFile::new(
            &db,
            FileId(82),
            PathBuf::from("src/point_rom.luc"),
            "module point_rom (input address[1], output value<Bus.word>) {\n    const POINTS = {<Bus.word>(.x(8h12), .y(8h34)), <Bus.word>(.x(8h56), .y(8h78))}\n    always {\n        value = POINTS[address]\n    }\n}\n"
                .to_owned(),
        );
        let project = Project::new(&db, vec![global, source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let point_rom = translated
            .files
            .iter()
            .find(|file| file.name == "point_rom.sv")
            .unwrap();
        assert!(
            point_rom
                .text
                .contains("localparam logic [(32)-1:0] POINTS ="),
            "{}",
            point_rom.text
        );
        assert!(
            point_rom.text.contains("POINTS[(address) * (16) +: (16)]"),
            "{}",
            point_rom.text
        );
    }

    #[test]
    fn emits_shared_global_package_and_qualified_global_constants() {
        let db = AnalysisDatabase::default();
        let global = SourceFile::new(
            &db,
            FileId(31),
            PathBuf::from("src/globals.luc"),
            "global Config {\n    const WIDTH = 8\n    const TABLE = {8d1, 8d2}\n    enum State { IDLE, RUN }\n    struct header { tag[4], valid }\n}\n".to_owned(),
        );
        let module = SourceFile::new(
            &db,
            FileId(32),
            PathBuf::from("src/app.luc"),
            "module app (input data[Config.WIDTH], output result[Config.WIDTH]) {\n    always {\n        result = data + Config.WIDTH\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![global, module], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        assert_eq!(translated.files[0].name, "lucid_globals.sv");
        let package = &translated.files[0];
        assert!(package.text.contains("package lucid_globals"));
        assert!(package.text.contains("localparam G_Config_WIDTH ="));
        assert!(
            package
                .text
                .contains("localparam logic [1:0][7:0] G_Config_TABLE ="),
            "{}",
            package.text
        );
        assert!(package.text.contains("G_Config_State_IDLE"));
        assert!(package.text.contains("typedef struct packed"));
        assert!(package.text.contains("} T_Config_header;"));

        let module = translated
            .files
            .iter()
            .find(|file| file.name == "app.sv")
            .unwrap();
        assert!(
            module.text.contains("input logic [(8)-1:0] data"),
            "{}",
            module.text
        );
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn emits_signed_cast_for_reads_but_not_assignment_targets() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(51),
            PathBuf::from("src/signed.luc"),
            "module signed_math (signed input value[8], signed output result[8]) {\n    always {\n        result = value >> 1\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("($signed(value) >> 1'd1)"), "{text}");
        assert!(text.contains("result ="));
        assert!(!text.contains("$signed(result) ="));
    }

    #[test]
    fn lowers_reverse_builtin_to_automatic_function() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(61),
            PathBuf::from("src/rev.luc"),
            "module rev (input data[8], output reversed[8]) {\n    always {\n        reversed = $reverse(data)\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("reversed = _R_reverse_0(data)"), "{text}");
        assert!(text.contains("for (i = 0; i < (8); i = i + 1)"), "{text}");
        assert!(!text.contains("{<<"), "{text}");
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn lowers_width_builtin_on_signal() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(61),
            PathBuf::from("src/w.luc"),
            "module w (input data[8], output size[32]) {\n    always {\n        size = $width(data)\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        assert!(translated.files[0].text.contains("size = 4'b1000"));
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn lowers_resize_builtin_to_size_cast() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(61),
            PathBuf::from("src/rsz.luc"),
            "module rsz (input data[8], output resized[4]) {\n    always {\n        resized = $resize(data, 4)\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        assert!(translated.files[0].text.contains("resized = 4'(data)"));
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn translation_options_control_is_sim() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(63),
            PathBuf::from("src/simulation.luc"),
            "module simulation (output sim) {\n    always {\n        sim = $is_sim()\n    }\n}\n"
                .to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let build = translate(&db, project);
        let simulation = translate_with(
            &db,
            project,
            &TranslateOptions {
                simulation: true,
                ..Default::default()
            },
        );

        assert!(build.files[0].text.contains("sim = 1'b0"));
        assert!(simulation.files[0].text.contains("sim = 1'b1"));
    }

    #[test]
    fn simulation_option_applies_to_monomorphized_params_globals_and_branches() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(640),
            PathBuf::from("src/sim_mono.luc"),
            r#"
global SimCfg {
    const LIMIT = $is_sim() ? 4 : 100
}

module wave_like #(
    RES = $is_sim() ? 3 : 8 : RES > 1,
    CTR_LEN = $is_sim() ? 9 : 25 : CTR_LEN >= RES + 1,
    OUT_SIZE = 8 : OUT_SIZE > 0
) (
    input clk,
    input rst,
    output out[OUT_SIZE]
) {
    .clk(clk), .rst(rst) {
        dff ctr[CTR_LEN]
        dff out_r[OUT_SIZE]
    }
    always {
        ctr.d = ctr.q + 1
        out_r.d = 0
        repeat (i, 8) {
            sig result[RES+1] = ctr.q[-1-:RES+1] + (i << (RES - 2))
            sig acmp[RES] = result[-1] ? ~result[-2:0] : result[-2:0]
            out_r.d[i] = acmp > ctr.q[RES-1:0]
        }
        out = out_r.q
    }
}

module branch_mod #(DIV = 1 : DIV >= 0) (
    input clk,
    output out[8]
) {
    const DUMMY = DIV
    dff ctr[DIV + 1](.clk(clk))
    always {
        ctr.d = ctr.q + 1
        if ($is_sim()) {
            out = 8hAA
        } else {
            out = 8h55
        }
    }
}

module top (
    input clk,
    input rst,
    output led[8],
    output mode[8],
    output lim[8]
) {
    wave_like w(.clk(clk), .rst(rst))
    branch_mod b(#DIV($is_sim() ? 1 : 16), .clk(clk))
    always {
        led = w.out
        mode = b.out
        lim = SimCfg.LIMIT
    }
}
"#
            .to_owned(),
        );
        let project = Project::new(
            &db,
            vec![source],
            Vec::new(),
            Vec::new(),
            Some("top".to_owned()),
        );

        let build = translate(&db, project);
        assert!(build.diagnostics.is_empty(), "{:#?}", build.diagnostics);
        assert_sv_clean(&build.files);
        let build_wave = build
            .files
            .iter()
            .find(|f| f.name == "wave_like__RES_8__CTR_LEN_25__OUT_SIZE_8.sv")
            .expect("build should specialize wave_like with hardware defaults (RES=8, CTR_LEN=25)");
        assert!(build_wave.text.contains("logic [24:0] D_ctr_d, D_ctr_q"));
        let build_branch = build
            .files
            .iter()
            .find(|f| f.name == "branch_mod__DIV_16.sv")
            .expect("build should specialize branch_mod with DIV=16");
        assert!(build_branch.text.contains("8'h55"), "{}", build_branch.text);
        assert!(
            !build_branch.text.contains("8'hAA"),
            "{}",
            build_branch.text
        );
        let build_globals = build
            .files
            .iter()
            .find(|f| f.name == "lucid_globals.sv")
            .expect("lucid_globals.sv");
        assert!(
            build_globals.text.contains("G_SimCfg_LIMIT = 7'd100;"),
            "{}",
            build_globals.text
        );

        let sim = translate_with(
            &db,
            project,
            &TranslateOptions {
                simulation: true,
                ..Default::default()
            },
        );
        assert!(sim.diagnostics.is_empty(), "{:#?}", sim.diagnostics);
        assert_sv_clean(&sim.files);
        let sim_wave = sim
            .files
            .iter()
            .find(|f| f.name == "wave_like__RES_3__CTR_LEN_9__OUT_SIZE_8.sv")
            .expect("simulation should specialize wave_like with sim defaults (RES=3, CTR_LEN=9)");
        assert!(sim_wave.text.contains("logic [8:0] D_ctr_d, D_ctr_q"));
        let sim_branch = sim
            .files
            .iter()
            .find(|f| f.name == "branch_mod__DIV_1.sv")
            .expect("simulation should specialize branch_mod with DIV=1");
        assert!(sim_branch.text.contains("8'hAA"), "{}", sim_branch.text);
        assert!(!sim_branch.text.contains("8'h55"), "{}", sim_branch.text);
        let sim_globals = sim
            .files
            .iter()
            .find(|f| f.name == "lucid_globals.sv")
            .expect("lucid_globals.sv");
        assert!(
            sim_globals.text.contains("G_SimCfg_LIMIT = 7'd4;"),
            "{}",
            sim_globals.text
        );
    }

    #[test]
    fn reverse_uses_packed_array_shape_and_concrete_dimensions() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(64),
            PathBuf::from("src/reverse_array.luc"),
            "module reverse_array #(COUNT = 3, WIDTH = 8) (input data[COUNT][WIDTH], output reversed[COUNT][WIDTH]) {\n    always {\n        reversed = $reverse(data)\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("reversed = _R_reverse_0(data)"), "{text}");
        assert!(text.contains("(3) * (8)"), "{text}");
        assert!(text.contains("i < (3)"), "{text}");
        assert!(!text.contains("{<<"), "{text}");
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn two_arg_width_folds_in_monomorphized_module() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(65),
            PathBuf::from("src/dimensions.luc"),
            "module dimensions #(COUNT = 3, WIDTH = 8) (input data[COUNT][WIDTH], output size[4]) {\n    always {\n        size = $width(data, 0)\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("size = 2'b11;"), "{text}");
        assert!(!text.contains("$size(data"), "{text}");
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn dynamic_signed_index_wraps_negative_offsets_with_concrete_size() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(65),
            PathBuf::from("src/dimensions.luc"),
            "module dimensions #(COUNT = 3, WIDTH = 8) (input data[COUNT][WIDTH], signed input index[4], output selected[WIDTH]) {\n    always {\n        selected = data[index]\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("(3) + ($signed(index))"), "{text}");
        assert!(!text.contains("$size(data"), "{text}");
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn packed_struct_member_after_dynamic_array_index_is_flattened() {
        let db = AnalysisDatabase::default();
        let global = SourceFile::new(
            &db,
            FileId(66),
            PathBuf::from("src/structs.luc"),
            "global Bus {\n    struct word {\n        high[4],\n        low[2]\n    }\n}\n"
                .to_owned(),
        );
        let source = SourceFile::new(
            &db,
            FileId(67),
            PathBuf::from("src/struct_array.luc"),
            "module struct_array #(COUNT = 3) (input data[COUNT]<Bus.word>, signed input index[4], output value[4]) {\n    always {\n        value = data[index].high\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![global, source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = translated
            .files
            .iter()
            .find(|file| file.name == "struct_array.sv")
            .unwrap()
            .text
            .as_str();
        assert!(text.contains("$signed(index)"), "{text}");
        assert!(text.contains("(6) + 2) +: (4)]"), "{text}");
        assert!(text.contains("logic [(18)-1:0] data"), "{text}");
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn scalar_struct_ports_are_flattened_and_member_accesses_use_bit_offsets() {
        let db = AnalysisDatabase::default();
        let global = SourceFile::new(
            &db,
            FileId(68),
            PathBuf::from("src/scalar_struct.luc"),
            "global Bus {\n    struct word {\n        high[4],\n        low[2]\n    }\n}\n"
                .to_owned(),
        );
        let source = SourceFile::new(
            &db,
            FileId(69),
            PathBuf::from("src/scalar_struct_top.luc"),
            "module scalar_struct_top (input data<Bus.word>, output high[4]) {\n    always { high = data.high }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![global, source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = translated
            .files
            .iter()
            .find(|file| file.name == "scalar_struct_top.sv")
            .unwrap()
            .text
            .as_str();
        assert!(text.contains("logic [(6)-1:0] data"), "{text}");
        assert!(text.contains("high = data[(2) +: (4)]"), "{text}");
    }

    #[test]
    fn cdiv_pow_and_fixed_point_fold_in_monomorphized_module() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(90),
            PathBuf::from("src/math_builtins.luc"),
            "module math_builtins #(N = 7, D = 2, FRAC = 4) (output u_cdiv[8], output s_cdiv[8], output p[16], output fp[8], output cfp[8], output ffp[8]) {\n    always {\n        u_cdiv = $cdiv(N, D)\n        s_cdiv = $cdiv($signed(N), $signed(D))\n        p = $pow(N, D)\n        fp = $fixed_point(1.5, 8, FRAC)\n        cfp = $c_fixed_point(1.25, 8, FRAC)\n        ffp = $f_fixed_point(1.75, 8, FRAC)\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);
        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("u_cdiv = 3'b100;"), "{text}");
        assert!(text.contains("s_cdiv = 2'sb01;"), "{text}");
        assert!(text.contains("p = 6'b110001;"), "{text}");
        assert!(text.contains("fp = 8'b00011000;"), "{text}");
        assert!(text.contains("cfp = 8'b00010100;"), "{text}");
        assert!(text.contains("ffp = 8'b00011100;"), "{text}");
        assert!(!text.contains("$rtoi("), "{text}");
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn emits_t0001_diagnostics_for_unsupported_constructs() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(91),
            PathBuf::from("src/unsupported.luc"),
            "module bad (output a[8], output b[8], output c[8], output d[8]) {\n    dff no_clk[8]\n    ghost_mod g ()\n    always {\n        $tick()\n        $assert(1)\n        $print(1)\n        a = $build()\n        b = $flatten()\n        c = $fixed_point(1.5)\n        d = no_clk.q\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);
        let t0001: Vec<_> = translated
            .diagnostics
            .iter()
            .filter(|d| d.code == "T0001")
            .collect();
        assert!(t0001.len() >= 8, "{t0001:#?}");
        assert!(t0001.iter().any(|d| d.message.contains("clock")));
        assert!(t0001.iter().any(|d| d.message.contains("unknown modules")));
        assert!(t0001.iter().any(|d| d.message.contains("testbench-only")));
        assert!(
            t0001
                .iter()
                .any(|d| d.message.contains("built-in requires"))
        );
    }

    #[test]
    fn translates_unbound_bound_and_instance_array_inout_ports() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(92),
            PathBuf::from("src/inouts.luc"),
            "module pad (inout pin) {}\nmodule top (inout free_pin, inout bound_pin, inout bus[2]) {\n    pad single (.pin(bound_pin))\n    pad arr[2] (.pin(bus))\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);
        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let top = translated
            .files
            .iter()
            .find(|f| f.name == "top.sv")
            .unwrap();
        assert!(top.text.contains("inout wire free_pin"), "{}", top.text);
        assert!(top.text.contains("logic IO_free_pin;"), "{}", top.text);
        assert!(
            top.text.contains("assign free_pin = IO_free_pin;"),
            "{}",
            top.text
        );
        assert!(!top.text.contains("IO_bound_pin"), "{}", top.text);
        assert!(top.text.contains(".pin(bound_pin)"), "{}", top.text);
        assert!(top.text.contains(".pin(bus[idx_0_arr])"), "{}", top.text);
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn translates_external_instances_and_excludes_extern_files_from_output() {
        let db = AnalysisDatabase::default();
        let ext_file = SourceFile::new(
            &db,
            FileId(93),
            PathBuf::from("extern.luc"),
            "module stub_only () {}\n".to_owned(),
        );
        let top_file = SourceFile::new(
            &db,
            FileId(94),
            PathBuf::from("top.luc"),
            "module top (input clk, input din[8]) {\n    vendor_blk u (#W(8), .clk(clk), .din(din))\n}\n".to_owned(),
        );
        let external = ExternalModule::new(
            &db,
            ModuleInterface {
                name: "vendor_blk".to_owned(),
                params: vec![ParamInfo {
                    name: "W".to_owned(),
                    default: Some(Value::Bits(BitList::from_bigint(
                        &BigInt::from(4),
                        4,
                        false,
                    ))),
                    has_default: true,
                    has_constraint: false,
                }],
                ports: vec![
                    PortInfo {
                        name: "clk".to_owned(),
                        direction: Direction::Input,
                        signed: false,
                        width: Width::Bits(1),
                        sv_dims: None,
                        sv_unpacked_dims: Vec::new(),
                        sv_dims_default_only: false,
                    },
                    PortInfo {
                        name: "din".to_owned(),
                        direction: Direction::Input,
                        signed: false,
                        width: Width::UnknownBits,
                        sv_dims: Some(vec!["W".to_owned()]),
                        sv_unpacked_dims: Vec::new(),
                        sv_dims_default_only: false,
                    },
                    PortInfo {
                        name: "dout".to_owned(),
                        direction: Direction::Output,
                        signed: true,
                        width: Width::UnknownBits,
                        sv_dims: Some(vec!["W".to_owned()]),
                        sv_unpacked_dims: Vec::new(),
                        sv_dims_default_only: false,
                    },
                ],
            },
            None,
        );
        let project = Project::new(&db, vec![top_file], vec![ext_file], vec![external], None);

        let translated = translate(&db, project);
        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        assert!(translated.files.iter().all(|f| f.name != "stub_only.sv"));
        let top = translated
            .files
            .iter()
            .find(|f| f.name == "top.sv")
            .unwrap();
        assert!(top.text.contains("localparam _MP_u_W ="), "{}", top.text);
        assert!(
            top.text.contains("logic signed [(_MP_u_W)-1:0] M_u_dout;"),
            "{}",
            top.text
        );
        assert!(top.text.contains("vendor_blk #("), "{}", top.text);
    }

    #[test]
    fn translates_multidim_instance_arrays_broadcast_shorthand_unconnected_and_derived_params() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(95),
            PathBuf::from("src/inst_edges.luc"),
            "module leaf #(A = 4, B = A + 1) (input clk, input en[2], output y[B], output unused_out) {\n    always {\n        y = en\n        unused_out = clk\n    }\n}\nmodule top (input clk, input en[2], output ys[2][3][5]) {\n    const A = 4\n    #A, .clk {\n        leaf grid[2][3] (.en(en), .y(ys))\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);
        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let top = translated
            .files
            .iter()
            .find(|f| f.name == "top.sv")
            .unwrap();
        assert!(
            top.text.contains("genvar idx_0_grid, idx_1_grid;"),
            "{}",
            top.text
        );
        assert!(top.text.contains("leaf__A_4__B_5 grid ("), "{}", top.text);
        assert!(
            top.text.contains("logic [(2 * 3 * 5)-1:0] M_grid_y;"),
            "{}",
            top.text
        );
        assert!(
            !top.text.contains("_MP_grid_"),
            "monomorphized child should not emit _MP_ localparams:\n{}",
            top.text
        );
        assert!(
            top.text.contains("assign M_grid_en = {2 * 3{en}};"),
            "{}",
            top.text
        );
        assert!(top.text.contains("M_grid_unused_out"), "{}", top.text);
        assert!(top.text.contains(".clk(clk)"), "{}", top.text);
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn folds_constant_param_if_branches_in_monomorphized_module() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(98),
            PathBuf::from("src/branch_fold.luc"),
            "module mode_sel #(MODE = 0) (input a[8], output y[8]) {\n    always {\n        if (MODE == 0) {\n            y = a\n        } else if (MODE == 1) {\n            y = ~a\n        } else {\n            y = 8hFF\n        }\n    }\n}\nmodule top (input a[8], output y0[8], output y1[8]) {\n    mode_sel m0 (#MODE(0), .a(a), .y(y0))\n    mode_sel m1 (#MODE(1), .a(a), .y(y1))\n}\n".to_owned(),
        );
        let project = Project::new(
            &db,
            vec![source],
            Vec::new(),
            Vec::new(),
            Some("top".to_owned()),
        );

        let translated = translate(&db, project);
        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let m0 = translated
            .files
            .iter()
            .find(|f| f.name == "mode_sel__MODE_0.sv")
            .expect("mode_sel__MODE_0.sv");
        let m1 = translated
            .files
            .iter()
            .find(|f| f.name == "mode_sel__MODE_1.sv")
            .expect("mode_sel__MODE_1.sv");
        assert!(m0.text.contains("y = a;"), "{}", m0.text);
        assert!(!m0.text.contains("~a"), "{}", m0.text);
        assert!(!m0.text.contains("if ("), "{}", m0.text);
        assert!(m1.text.contains("y = ~(a);"), "{}", m1.text);
        assert!(!m1.text.contains("if ("), "{}", m1.text);
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn emits_sv_dispatch_wrapper_for_external_sv_instantiations() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(99),
            PathBuf::from("src/scale.luc"),
            "module scale #(WIDTH = 4, DOUBLE = WIDTH * 2) (input x[WIDTH], output y[DOUBLE]) {\n    always {\n        y = x\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);
        let options = TranslateOptions {
            simulation: false,
            external_instances: vec![
                crate::ExternalLucidInstance {
                    module: "scale".to_owned(),
                    params: vec![(
                        "WIDTH".to_owned(),
                        Value::Bits(BitList::from_bigint(&BigInt::from(6), 3, false)),
                    )],
                },
                crate::ExternalLucidInstance {
                    module: "scale".to_owned(),
                    params: vec![],
                },
            ],
            ..Default::default()
        };

        let translated = translate_with(&db, project, &options);
        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let wrapper = translated
            .files
            .iter()
            .find(|f| f.name == "scale.sv")
            .expect("scale.sv dispatch wrapper");
        assert!(wrapper.text.contains("module scale #("), "{}", wrapper.text);
        assert!(wrapper.text.contains("generate"), "{}", wrapper.text);
        assert!(
            wrapper.text.contains("scale__WIDTH_6__DOUBLE_12 u_mono"),
            "{}",
            wrapper.text
        );
        assert!(
            wrapper.text.contains("scale__WIDTH_4__DOUBLE_8 u_mono"),
            "{}",
            wrapper.text
        );
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn translates_reverse_dedup_nested_structs_struct_dff_locals_repeat_and_disjoint_dffs() {
        let db = AnalysisDatabase::default();
        let global = SourceFile::new(
            &db,
            FileId(96),
            PathBuf::from("src/g_nested.luc"),
            "global Proto {\n    struct inner { lo[4], hi[4] }\n    struct outer { a<Proto.inner>, b<Proto.inner> }\n}\n".to_owned(),
        );
        let source = SourceFile::new(
            &db,
            FileId(97),
            PathBuf::from("src/complex.luc"),
            "module complex (input clk, input clk2, input x[8], input y[8], input pkt<Proto.outer>, input mat[4][8], input idx[2], output rx[8], output ry[8], output out_lo[4], output sel_bits[3], output sel_fix[2], output acc[4]) {\n    struct local_inner { lo[4], hi[4] }\n    struct local_outer { a<local_inner>, b<local_inner> }\n    sig nested<local_outer>\n    dff reg1<Proto.outer> (.clk(clk))\n    dff reg2[4] (.clk(clk2))\n    always {\n        rx = $reverse(x)\n        ry = $reverse(y)\n        reg1.d = pkt\n        nested = <local_outer>(.a(<local_inner>(.lo(reg1.q.a[3:0]), .hi(4d0))), .b(<local_inner>(.lo(4d0), .hi(4d0))))\n        out_lo = nested.a.lo\n        sel_bits = mat[1][2:0]\n        sel_fix = mat[idx][0+:2]\n        if (x[0]) {\n            sig tmp[4] = x[3:0]\n            reg2.d = tmp\n        } else {\n            sig tmp[4] = y[3:0]\n            reg2.d = tmp\n        }\n        acc = reg2.q\n        repeat(i, 2) {\n            repeat(i, 2) {\n                acc[i] = x[i]\n            }\n        }\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![global, source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);
        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let sv = translated
            .files
            .iter()
            .find(|f| f.name == "complex.sv")
            .unwrap();
        // $reverse helper deduplicated for identical (8, 1) shape
        assert_eq!(
            sv.text.matches("function automatic").count(),
            1,
            "{}",
            sv.text
        );
        assert!(sv.text.contains("rx = _R_reverse_0(x)"), "{}", sv.text);
        assert!(sv.text.contains("ry = _R_reverse_0(y)"), "{}", sv.text);
        // Global struct dff flattened bit selection + chained nested local struct access
        assert!(
            sv.text.contains("logic [(16)-1:0] D_reg1_d, D_reg1_q"),
            "{}",
            sv.text
        );
        assert!(
            sv.text.contains("D_reg1_q[((8) + (1'd0)) +:"),
            "{}",
            sv.text
        );
        assert!(sv.text.contains("out_lo = nested.a.lo;"), "{}", sv.text);
        // Packed/flattened array bit selections (const range & fixed-width)
        assert!(sv.text.contains("sel_bits = mat["), "{}", sv.text);
        assert!(sv.text.contains("sel_fix = mat["), "{}", sv.text);
        // Colliding always-local `sig tmp` names
        assert!(sv.text.contains("logic [(4)-1:0] L_tmp;"), "{}", sv.text);
        assert!(sv.text.contains("logic [(4)-1:0] L_tmp_1;"), "{}", sv.text);
        // Nested repeat shadowing creates distinct named blocks
        assert_eq!(
            sv.text.matches("begin : repeatBlock_i_").count(),
            2,
            "{}",
            sv.text
        );
        // Disjoint DFF clocks emit separate always_ff blocks
        assert!(sv.text.contains("always_ff @(posedge clk)"), "{}", sv.text);
        assert!(sv.text.contains("always_ff @(posedge clk2)"), "{}", sv.text);
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn regression_fixes_repeat_folding_nested_flattened_and_keyword_members() {
        let db = AnalysisDatabase::default();
        let global = SourceFile::new(
            &db,
            FileId(101),
            PathBuf::from("src/g.luc"),
            "global G {\n    struct inner { lo[4], hi[4] }\n    struct outer { a<inner>, reg[8] }\n}\n"
                .to_owned(),
        );
        let source = SourceFile::new(
            &db,
            FileId(102),
            PathBuf::from("src/reg_test.luc"),
            "module reg_test (input pkt<G.outer>, input mat[4][8], output out_lo[4], output out_reg[8], output slice[2][8], output acc[4]) {\n    always {\n        out_lo = pkt.a.lo\n        out_reg = pkt.reg\n        slice = mat[2:1]\n        acc = 0\n        repeat (i, 4) {\n            acc = i\n        }\n    }\n}\n"
                .to_owned(),
        );
        let project = Project::new(&db, vec![global, source], Vec::new(), Vec::new(), None);
        let translated = translate(&db, project);
        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let sv = translated
            .files
            .iter()
            .find(|f| f.name == "reg_test.sv")
            .unwrap();
        // Nested flattened struct access computes offset into pkt
        assert!(
            sv.text.contains("out_lo = pkt[(8 + 4) +: (4)];"),
            "{}",
            sv.text
        );
        // Keyword member in flattened struct translates cleanly
        assert!(
            sv.text.contains("out_reg = pkt[(0) +: (8)];"),
            "{}",
            sv.text
        );
        // 2D flattened slice scales by element stride (8 bits)
        assert!(
            sv.text
                .contains("slice = mat[((0) + (1'd1) * (8)) +: (((2'd2) - (1'd1) + 1) * (8))];"),
            "{}",
            sv.text
        );
        // Repeat loop variable is not constant-folded away
        assert!(sv.text.contains("acc = R_i;"), "{}", sv.text);
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn constants_preserve_source_radix() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(103),
            PathBuf::from("src/radices.luc"),
            concat!(
                "global Consts {\n",
                "    const DEC = 8d42\n",
                "    const HEX = 8hA5\n",
                "    const BIN = 8b1010_0101\n",
                "    const PLAIN = 100\n",
                "    const MIXED = {8hFF, 8d10, 8b11}\n",
                "}\n",
                "module radices (output a[8], output b[8], output c[8], output d[8], output e[8]) {\n",
                "    const LOCAL_HEX = 8h10 + 8h20\n",
                "    const LOCAL_DEC = 8d5 + 8d7\n",
                "    const LOCAL_BIN = 4b1010\n",
                "    always {\n",
                "        a = Consts.DEC\n",
                "        b = Consts.HEX\n",
                "        c = Consts.BIN\n",
                "        d = LOCAL_HEX\n",
                "        e = 8h0F\n",
                "    }\n",
                "}\n",
            )
            .to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);
        let translated = translate(&db, project);
        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let globals = translated
            .files
            .iter()
            .find(|file| file.name == "lucid_globals.sv")
            .unwrap();
        assert!(
            globals.text.contains("localparam G_Consts_DEC = 8'd42;"),
            "{}",
            globals.text
        );
        assert!(
            globals.text.contains("localparam G_Consts_HEX = 8'hA5;"),
            "{}",
            globals.text
        );
        assert!(
            globals
                .text
                .contains("localparam G_Consts_BIN = 8'b10100101;"),
            "{}",
            globals.text
        );
        assert!(
            globals.text.contains("localparam G_Consts_PLAIN = 7'd100;"),
            "{}",
            globals.text
        );
        assert!(
            globals.text.contains(
                "localparam logic [2:0][7:0] G_Consts_MIXED = {8'hFF, 8'd10, 8'b00000011};"
            ),
            "{}",
            globals.text
        );

        let module = translated
            .files
            .iter()
            .find(|file| file.name == "radices.sv")
            .unwrap();
        assert!(
            module.text.contains("localparam LOCAL_HEX = 9'h030;"),
            "{}",
            module.text
        );
        assert!(
            module.text.contains("localparam LOCAL_DEC = 9'd12;"),
            "{}",
            module.text
        );
        assert!(
            module.text.contains("localparam LOCAL_BIN = 4'b1010;"),
            "{}",
            module.text
        );
        assert!(module.text.contains("a = 8'd42;"), "{}", module.text);
        assert!(module.text.contains("b = 8'hA5;"), "{}", module.text);
        assert!(module.text.contains("c = 8'b10100101;"), "{}", module.text);
        assert!(module.text.contains("d = 9'h030;"), "{}", module.text);
        assert!(module.text.contains("e = 8'h0F;"), "{}", module.text);
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn detached_file_preview_exposes_only_monomorphized_params_and_applies_overrides() {
        let db = AnalysisDatabase::default();
        let top = SourceFile::new(
            &db,
            FileId(201),
            PathBuf::from("src/alchitry_top.luc"),
            "module alchitry_top (input clk, output led) {\n    always { led = clk }\n}\n"
                .to_owned(),
        );
        let generic_file = SourceFile::new(
            &db,
            FileId(202),
            PathBuf::from("src/generic_reg.luc"),
            "module generic_reg #(WIDTH = 8) (input d[WIDTH], output q[WIDTH]) {\n    always { q = d }\n}\n"
                .to_owned(),
        );
        let mono_file = SourceFile::new(
            &db,
            FileId(203),
            PathBuf::from("src/mono_pad.luc"),
            "module mono_pad #(WIDTH ~ 4 : WIDTH > 0, EXTRA = 2) (input a[WIDTH], output y[WIDTH + EXTRA]) {\n    always { y = c{EXTRAx{1b0}, a} }\n}\n"
                .to_owned(),
        );
        let req_file = SourceFile::new(
            &db,
            FileId(204),
            PathBuf::from("src/req_mono.luc"),
            "module req_mono #(N : N > 0) (input a[N], output y[N + 1]) {\n    always {\n        if (N > 1) {\n            y = c{1b0, a}\n        } else {\n            y = c{1b1, a}\n        }\n    }\n}\n"
                .to_owned(),
        );
        let hls_file = SourceFile::new(
            &db,
            FileId(205),
            PathBuf::from("src/hls_scale.luc"),
            "hls module hls_scale #(WIDTH = 8) (input x[WIDTH], output y[WIDTH]) {\n    y = x + 1\n}\n"
                .to_owned(),
        );
        let project = Project::new(
            &db,
            vec![top, generic_file, mono_file, req_file, hls_file],
            Vec::new(),
            Vec::new(),
            Some("alchitry_top".to_owned()),
        );
        let opts = TranslateOptions::default();

        // Generic module stays generic and exposes no inlined params, even when uninstantiated by top.
        let generic_preview =
            super::translate_file_preview(&db, project, generic_file, &HashMap::new(), &opts);
        assert!(generic_preview.diagnostics.is_empty());
        assert_eq!(generic_preview.modules.len(), 1);
        let g = &generic_preview.modules[0];
        assert_eq!(g.lucid_name, "generic_reg");
        assert!(!g.monomorphized);
        assert!(g.inlined_params.is_empty());
        assert!(g.text.contains("parameter WIDTH = 8"), "{}", g.text);

        // Monomorphized module auto-uses test (~) and default (=) values with clean base module name.
        let mono_preview =
            super::translate_file_preview(&db, project, mono_file, &HashMap::new(), &opts);
        assert!(mono_preview.diagnostics.is_empty());
        assert_eq!(mono_preview.modules.len(), 1);
        let m = &mono_preview.modules[0];
        assert_eq!(m.lucid_name, "mono_pad");
        assert_eq!(m.sv_name, "mono_pad");
        assert!(m.monomorphized);
        assert!(m.param_errors.is_empty());
        assert_eq!(m.inlined_params.len(), 2);
        assert_eq!(m.inlined_params[0].name, "WIDTH");
        assert_eq!(m.inlined_params[0].default_expr.as_deref(), Some("4"));
        assert!(m.inlined_params[0].test_only);
        assert_eq!(m.inlined_params[0].constraint.as_deref(), Some("WIDTH > 0"));
        assert_eq!(m.inlined_params[1].name, "EXTRA");
        assert_eq!(m.inlined_params[1].default_expr.as_deref(), Some("2"));
        assert!(!m.inlined_params[1].test_only);
        assert!(m.text.contains("module mono_pad"), "{}", m.text);
        assert!(m.text.contains("[(4)-1:0] a"), "{}", m.text);
        assert!(m.text.contains("[(6)-1:0] y"), "{}", m.text);

        // Overriding WIDTH = 8 updates specialized widths cleanly.
        let mut overrides = HashMap::new();
        overrides.insert(
            "mono_pad".to_owned(),
            vec![("WIDTH".to_owned(), "8".to_owned())],
        );
        let mono_override =
            super::translate_file_preview(&db, project, mono_file, &overrides, &opts);
        let m8 = &mono_override.modules[0];
        assert!(m8.param_errors.is_empty(), "{:?}", m8.param_errors);
        assert!(m8.text.contains("[(8)-1:0] a"), "{}", m8.text);
        assert!(m8.text.contains("[(10)-1:0] y"), "{}", m8.text);

        // Constraint violation reports a parameter error while keeping inlined_params populated.
        let mut bad_constraint = HashMap::new();
        bad_constraint.insert(
            "mono_pad".to_owned(),
            vec![("WIDTH".to_owned(), "0".to_owned())],
        );
        let mono_bad =
            super::translate_file_preview(&db, project, mono_file, &bad_constraint, &opts);
        assert_eq!(mono_bad.modules[0].inlined_params.len(), 2);
        assert!(
            mono_bad.modules[0]
                .param_errors
                .iter()
                .any(|e| e.contains("WIDTH > 0")),
            "{:?}",
            mono_bad.modules[0].param_errors
        );

        // Required parameter without default/test value prompts for a value, then succeeds once set.
        let req_empty =
            super::translate_file_preview(&db, project, req_file, &HashMap::new(), &opts);
        assert_eq!(req_empty.modules[0].inlined_params.len(), 1);
        assert!(
            req_empty.modules[0].inlined_params[0]
                .default_expr
                .is_none()
        );
        assert!(!req_empty.modules[0].param_errors.is_empty());

        let mut req_set = HashMap::new();
        req_set.insert(
            "req_mono".to_owned(),
            vec![("N".to_owned(), "6".to_owned())],
        );
        let req_ok = super::translate_file_preview(&db, project, req_file, &req_set, &opts);
        assert!(req_ok.modules[0].param_errors.is_empty());
        assert!(
            req_ok.modules[0].text.contains("[(6)-1:0] a"),
            "{}",
            req_ok.modules[0].text
        );
        assert!(
            req_ok.modules[0].text.contains("[(7)-1:0] y"),
            "{}",
            req_ok.modules[0].text
        );

        // Parameterized HLS module exposes its inlined parameter and re-translates on override.
        let hls_default =
            super::translate_file_preview(&db, project, hls_file, &HashMap::new(), &opts);
        assert!(
            hls_default.diagnostics.is_empty(),
            "{:?}",
            hls_default.diagnostics
        );
        assert_eq!(hls_default.modules.len(), 1);
        assert!(hls_default.modules[0].monomorphized);
        assert_eq!(hls_default.modules[0].inlined_params.len(), 1);
        assert!(
            hls_default.modules[0].text.contains("[7:0] x"),
            "{}",
            hls_default.modules[0].text
        );

        let mut hls_override = HashMap::new();
        hls_override.insert(
            "hls_scale".to_owned(),
            vec![("WIDTH".to_owned(), "16".to_owned())],
        );
        let hls_16 = super::translate_file_preview(&db, project, hls_file, &hls_override, &opts);
        assert!(hls_16.modules[0].param_errors.is_empty());
        assert!(
            hls_16.modules[0].text.contains("[15:0] x"),
            "{}",
            hls_16.modules[0].text
        );
    }

    #[test]
    fn width_cast_elision_removes_redundant_casts_and_preserves_semantic_casts() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(210),
            PathBuf::from("src/cast_elide.luc"),
            r#"
module cast_elide (
    input a8[8],
    input b8[8],
    input c8[8],
    input a4[4],
    input b4[4],
    input c3[3],
    output sum8[8],
    output sum9[9],
    output inv8[8],
    output chain8[8],
    output wide_inv[16],
    output wide_sub[16],
    output shift_sum[10],
    output cat_sum[12],
    output mixed_narrow[8]
) {
    always {
        sum8 = a8 + b8
        sum9 = a8 + b8
        inv8 = ~a8
        chain8 = (a8 + b8) + c8
        wide_inv = ~a8
        wide_sub = a8 - b8
        shift_sum = (a8 + b8) >> 1
        cat_sum = c{a8 + b8, c3}
        mixed_narrow = (a4 - b4) + c8
    }
}
"#
            .to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);
        let translated = translate(&db, project);
        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let sv = translated
            .files
            .iter()
            .find(|f| f.name == "cast_elide.sv")
            .unwrap();
        // Provably redundant casts are elided.
        assert!(sv.text.contains("sum8 = (a8 + b8);"), "{}", sv.text);
        assert!(sv.text.contains("sum9 = (a8 + b8);"), "{}", sv.text);
        assert!(sv.text.contains("inv8 = ~(a8);"), "{}", sv.text);
        assert!(
            sv.text.contains("chain8 = (((a8 + b8)) + c8);"),
            "{}",
            sv.text
        );
        // Semantically significant casts are preserved.
        assert!(sv.text.contains("wide_inv = 8'(~(a8));"), "{}", sv.text);
        assert!(sv.text.contains("wide_sub = 9'((a8 - b8));"), "{}", sv.text);
        assert!(
            sv.text
                .contains("shift_sum = 9'(((9'((a8 + b8))) >> 1'd1));"),
            "{}",
            sv.text
        );
        assert!(
            sv.text.contains("cat_sum = {9'((a8 + b8)), c3};"),
            "{}",
            sv.text
        );
        assert!(
            sv.text.contains("mixed_narrow = ((5'((a4 - b4))) + c8);"),
            "{}",
            sv.text
        );
        assert_sv_clean(&translated.files);
    }

    #[test]
    fn generic_counter_with_param_arithmetic_widths_and_slices_stays_generic() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(211),
            PathBuf::from("src/counter.luc"),
            r#"
module counter #(
    SIZE ~ 8 : SIZE > 0,
    DIV = 2 : DIV >= 0,
    TOP = 0 : TOP >= 0
) (
    input clk,
    input rst,
    output value[SIZE]
) {
    .clk(clk), .rst(rst) {
        dff ctr[SIZE + DIV]
    }
    always {
        value = ctr.q[SIZE + DIV - 1 -: SIZE]
        ctr.d = ctr.q + 1
        if (TOP != 0 && ctr.q == TOP) {
            ctr.d = 0
        }
    }
}
"#
            .to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);
        let preview = super::translate_file_preview(
            &db,
            project,
            source,
            &HashMap::new(),
            &TranslateOptions::default(),
        );
        assert!(preview.diagnostics.is_empty(), "{:?}", preview.diagnostics);
        assert_eq!(preview.modules.len(), 1);
        let m = &preview.modules[0];
        assert!(!m.monomorphized, "counter should stay generic:\n{}", m.text);
        assert!(m.inlined_params.is_empty());
        assert!(m.text.contains("parameter SIZE = 8,"), "{}", m.text);
        assert!(m.text.contains("parameter DIV = 2,"), "{}", m.text);
        assert!(m.text.contains("parameter TOP = 0"), "{}", m.text);
        assert!(
            m.text.contains("D_ctr_q[((SIZE + DIV) - 1)-:SIZE]"),
            "{}",
            m.text
        );
        assert!(
            m.text.contains("D_ctr_d = (D_ctr_q + 1'b1);")
                || m.text.contains("D_ctr_d = (D_ctr_q + 1'd1);"),
            "{}",
            m.text
        );
        assert_sv_clean(&[crate::SvFile {
            name: m.sv_file_name.clone(),
            text: m.text.clone(),
        }]);
    }

    fn run_iverilog_sim(sv_files: &[crate::SvFile], tb_sv: &str) -> Option<String> {
        if !std::process::Command::new("iverilog")
            .arg("-V")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return None;
        }
        let dir = std::env::temp_dir().join(format!(
            "lucid_sv_bug_reg_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut paths = Vec::new();
        for f in sv_files {
            let p = dir.join(&f.name);
            std::fs::write(&p, &f.text).unwrap();
            paths.push(p);
        }
        let tb_path = dir.join("tb.sv");
        std::fs::write(&tb_path, tb_sv).unwrap();
        paths.push(tb_path);
        let out_bin = dir.join("sim.vvp");
        let comp = std::process::Command::new("iverilog")
            .args(["-g2012", "-s", "tb", "-o"])
            .arg(&out_bin)
            .args(&paths)
            .output()
            .unwrap();
        assert!(
            comp.status.success(),
            "iverilog failed:\n{}\n{}",
            String::from_utf8_lossy(&comp.stdout),
            String::from_utf8_lossy(&comp.stderr)
        );
        let run = std::process::Command::new("vvp")
            .arg(&out_bin)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            run.status.success(),
            "vvp failed:\n{}",
            String::from_utf8_lossy(&run.stderr)
        );
        Some(String::from_utf8_lossy(&run.stdout).into_owned())
    }

    #[test]
    fn generic_params_preserve_unsigned_semantics_32bit_arith_and_concat_widths() {
        let db = AnalysisDatabase::default();
        let src = SourceFile::new(
            &db,
            FileId(220),
            PathBuf::from("src/param_semantics.luc"),
            r#"
module cmp_param #(LIMIT = 5) (
    signed input x[4],
    output hit
) {
    always {
        hit = x < LIMIT
    }
}

module slice_sum #(SIZE = 8, DIV = 8) (
    input bus[20],
    input q4[4],
    output picked,
    output eq_sum
) {
    always {
        picked = bus[SIZE + DIV]
        eq_sum = q4 == (SIZE + DIV)
    }
}

module tagger #(TAG = 5) (
    input data[4],
    output pkt[7]
) {
    always {
        pkt = c{data, TAG}
    }
}

module top_param_check (
    signed input x[4],
    input bus[20],
    input q4[4],
    input data[4],
    output hit_default,
    output hit_inst,
    output picked,
    output eq_sum,
    output pkt[7]
) {
    cmp_param u_def(.x(x))
    cmp_param u_inst(#LIMIT(5), .x(x))
    slice_sum u_sl(#SIZE(8), #DIV(8), .bus(bus), .q4(q4))
    tagger u_tag(#TAG(5), .data(data))
    always {
        hit_default = u_def.hit
        hit_inst = u_inst.hit
        picked = u_sl.picked
        eq_sum = u_sl.eq_sum
        pkt = u_tag.pkt
    }
}
"#
            .to_owned(),
        );
        let project = Project::new(
            &db,
            vec![src],
            Vec::new(),
            Vec::new(),
            Some("top_param_check".to_owned()),
        );
        let translated = translate(&db, project);
        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        assert_sv_clean(&translated.files);

        // `tagger` uses `TAG` inside `c{data, TAG}` so it must be monomorphized to preserve 3-bit TAG.
        assert!(
            translated
                .files
                .iter()
                .any(|f| f.name.starts_with("tagger__")),
            "tagger should monomorphize so c{{data, TAG}} uses 3-bit TAG: {:?}",
            translated.files.iter().map(|f| &f.name).collect::<Vec<_>>()
        );

        let tb = r#"
module tb;
    logic signed [3:0] x;
    logic [19:0] bus;
    logic [3:0] q4;
    logic [3:0] data;
    logic hit_default, hit_inst, picked, eq_sum;
    logic [6:0] pkt;

    top_param_check dut (
        .x(x), .bus(bus), .q4(q4), .data(data),
        .hit_default(hit_default), .hit_inst(hit_inst),
        .picked(picked), .eq_sum(eq_sum), .pkt(pkt)
    );

    initial begin
        x = -4'sd1; // 4'b1111 (unsigned 15): unsigned 15 < 5 must be 0
        bus = 20'h1_0000; // bit 16 == 1, bit 0 == 0
        q4 = 4'd0; // 0 == 16 must be 0 (must not wrap 8+8 to 0 in 4 bits!)
        data = 4'b1010; // c{4'b1010, 3'b101} == 7'b1010_101 == 7'h55
        #1;
        $display("RES %0d %0d %0d %0d %02x", hit_default, hit_inst, picked, eq_sum, pkt);
        $finish;
    end
endmodule
"#;
        if let Some(out) = run_iverilog_sim(&translated.files, tb) {
            assert!(
                out.contains("RES 0 0 1 0 55"),
                "unexpected simulation output: {out}\nSV:\n{:#?}",
                translated.files
            );
        }
    }

    #[test]
    fn right_shift_cast_elision_and_scoped_local_sigs_match_lucid_semantics() {
        let db = AnalysisDatabase::default();
        let src = SourceFile::new(
            &db,
            FileId(221),
            PathBuf::from("src/shift_and_scope.luc"),
            r#"
module shift_and_scope (
    signed input s4[4],
    input amt[2],
    input u4[4],
    signed input c8[8],
    input sel,
    input a4[4],
    output arith_plus_u[4],
    signed output log_plus_s[8],
    output scoped_y8[8],
    output scoped_y4[4]
) {
    always {
        arith_plus_u = (s4 >>> amt) + u4
        log_plus_s = (s4 >> amt) + c8
        scoped_y8 = 0
        scoped_y4 = 0
        if (sel) {
            sig tmp[8] = ~a4
            scoped_y8 = tmp
        } else {
            sig tmp[4] = a4
            scoped_y4 = tmp
        }
    }
}
"#
            .to_owned(),
        );
        let project = Project::new(&db, vec![src], Vec::new(), Vec::new(), None);
        let translated = translate(&db, project);
        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        assert_sv_clean(&translated.files);
        assert!(
            !translated.files[0].text.contains("$unsigned("),
            "logical shift on signed LHS should match SV without $unsigned wrapper:\n{}",
            translated.files[0].text
        );

        let tb = r#"
module tb;
    logic signed [3:0] s4;
    logic [1:0] amt;
    logic [3:0] u4;
    logic signed [7:0] c8;
    logic sel;
    logic [3:0] a4;
    logic [3:0] arith_plus_u;
    logic signed [7:0] log_plus_s;
    logic [7:0] scoped_y8;
    logic [3:0] scoped_y4;

    shift_and_scope dut (.*);

    initial begin
        // s4 = -8 (4'b1000), amt = 1:
        //   s4 >>> 1 = -4 (4'b1100), + 0 = 4'hc
        //   s4 >> 1  = +4 (4'sb0100), + 0 = 8'h04
        // sel = 1, a4 = 4'h0:
        //   ~a4 in Lucid has width 4 (4'hf), zero-extended into 8-bit `sig tmp[8]` -> 8'h0f
        s4 = -4'sd8;
        amt = 2'd1;
        u4 = 4'd0;
        c8 = 8'sd0;
        sel = 1'b1;
        a4 = 4'h0;
        #1;
        $display("RES1 %01x %02x %02x", arith_plus_u, log_plus_s, scoped_y8);
        // amt = 0: s4 >> 0 = 4'sb1000 (-8, stays signed per SV), sign-extended + 0 = 8'hf8
        amt = 2'd0;
        #1;
        $display("RES0 %01x %02x", arith_plus_u, log_plus_s);
        $finish;
    end
endmodule
"#;
        if let Some(out) = run_iverilog_sim(&translated.files, tb) {
            assert!(
                out.contains("RES1 c 04 0f") && out.contains("RES0 8 f8"),
                "unexpected simulation output: {out}\nSV:\n{}",
                translated.files[0].text
            );
        }
    }

    #[test]
    fn generic_classifier_handles_required_params_module_sigs_arrays_1bit_and_signed_ternary() {
        let db = AnalysisDatabase::default();
        // 1. Required parameter without default (`#(SIZE : SIZE > 0)`) must monomorphize in preview
        //    so the parameter toolbar is shown instead of emitting `parameter SIZE = 0`.
        let req_src = SourceFile::new(
            &db,
            FileId(222),
            PathBuf::from("src/req_mod.luc"),
            "module req_mod #(SIZE : SIZE > 0) (output value[SIZE]) {\n    always { value = 0 }\n}\n"
                .to_owned(),
        );
        // 2. Module-level `sig` initializer + 1-bit port elide casts cleanly without `$bits(...)`.
        let mod_sig_src = SourceFile::new(
            &db,
            FileId(223),
            PathBuf::from("src/mod_sig.luc"),
            "module mod_sig #(WIDTH = 8) (input bit_in, input data[WIDTH], output out[WIDTH], output lsb) {\n    sig next[WIDTH] = data + 1\n    always {\n        out = next\n        lsb = bit_in + data\n    }\n}\n"
                .to_owned(),
        );
        // 3. Mixed-width array literal `[a, 2b10] == [2b01, b]` and signed ternary must monomorphize
        //    instead of leaking `$bits(...)` or skipping array element padding.
        let arr_src = SourceFile::new(
            &db,
            FileId(224),
            PathBuf::from("src/arr_pad.luc"),
            r#"
module arr_pad #(WIDTH = 4) (
    input a[WIDTH],
    input b[WIDTH],
    input sel,
    signed input s[WIDTH],
    output eq_arr,
    signed output tern_out[WIDTH]
) {
    always {
        eq_arr = {a, 2b10} == {2b01, b}
        tern_out = sel ? s : -2d1
    }
}
"#
            .to_owned(),
        );
        let project = Project::new(
            &db,
            vec![req_src, mod_sig_src, arr_src],
            Vec::new(),
            Vec::new(),
            None,
        );
        for f in [mod_sig_src, arr_src] {
            let errs: Vec<_> = lucid_analysis::file_diagnostics(&db, project, f)
                .into_iter()
                .filter(|d| d.severity == Severity::Error)
                .collect();
            assert!(errs.is_empty(), "{errs:#?}");
        }
        let opts = TranslateOptions::default();

        let req_preview =
            super::translate_file_preview(&db, project, req_src, &HashMap::new(), &opts);
        assert!(req_preview.modules[0].monomorphized);
        assert_eq!(req_preview.modules[0].inlined_params.len(), 1);
        assert!(!req_preview.modules[0].param_errors.is_empty());

        let mod_sig_preview =
            super::translate_file_preview(&db, project, mod_sig_src, &HashMap::new(), &opts);
        assert!(
            !mod_sig_preview.modules[0].monomorphized,
            "{}",
            mod_sig_preview.modules[0].text
        );
        assert!(
            !mod_sig_preview.modules[0].text.contains("$bits("),
            "module-level sig and 1-bit port casts must elide cleanly:\n{}",
            mod_sig_preview.modules[0].text
        );
        assert_sv_clean(&[crate::SvFile {
            name: mod_sig_preview.modules[0].sv_file_name.clone(),
            text: mod_sig_preview.modules[0].text.clone(),
        }]);

        let arr_preview =
            super::translate_file_preview(&db, project, arr_src, &HashMap::new(), &opts);
        assert!(arr_preview.modules[0].monomorphized);
        assert!(!arr_preview.modules[0].text.contains("$bits("));
        let arr_sv = crate::SvFile {
            name: arr_preview.modules[0].sv_file_name.clone(),
            text: arr_preview.modules[0].text.clone(),
        };
        assert_sv_clean(std::slice::from_ref(&arr_sv));
        let tb = r#"
module tb;
    logic [3:0] a, b;
    logic sel;
    logic signed [3:0] s, tern_out;
    logic eq_arr;
    arr_pad dut (.*);
    initial begin
        // In Lucid `{a, 2b10}` with WIDTH=4 pads `2b10` to `4'b0010`:
        // {4'd1, 4'd2} == {4'd1, 4'd2} -> 1 when a=1, b=2!
        //Wait: {4'd2, 2b10} == {2b01, 4'd2}? No: a=4'd1, 2b10->4'd2 => {4'd1, 4'd2};
        // {2b01->4'd1, b=4'd2} => {4'd1, 4'd2}! Without padding: {4'b0001, 2'b10}=6'b000110 vs {2'b01, 4'b0010}=6'b010010 (unequal!).
        a = 4'd1;
        b = 4'd2;
        sel = 1'b0;
        s = 4'sd3;
        #1;
        $display("ARR %0d %0d", eq_arr, tern_out);
        $finish;
    end
endmodule
"#;
        if let Some(out) = run_iverilog_sim(&[arr_sv], tb) {
            assert!(out.contains("ARR 1 -1"), "unexpected output: {out}");
        }
    }

    fn translate_source(source: &str) -> crate::Translation {
        let db = AnalysisDatabase::default();
        let file = SourceFile::new(&db, FileId(1), PathBuf::from("test.luc"), source.to_owned());
        let project = Project::new(&db, vec![file], Vec::new(), Vec::new(), None);
        translate(&db, project)
    }

    #[test]
    fn xz_extension_and_signed_literals_translate_and_analyze_cleanly() {
        let source = r#"
global Types {
    struct Pair {
        hi[8],
        lo[8]
    }
}

module xz_concrete (
    input clk,
    input rst,
    input oe,
    input a[8],
    output dc[8],
    output dc_grouped[8],
    output dc_z[8],
    output dc_partial[8],
    output dc_zero[8],
    output bus[8],
    output bus_grouped[8],
    output eq_x,
    output arr[2][8],
    output s_glob<Types.Pair>,
    output s_loc[16],
    output mask[8],
    output reg_out[8],
    output lit_x[12],
    output lit_z[12],
    output lit_0x[12],
    signed output lit_sx[8],
    signed output s_neg[5]
) {
    struct LocalPair {
        hi[8],
        lo[8]
    }

    sig lp<LocalPair>
    dff r[8](.clk(clk), .rst(rst), #INIT(bx))

    always {
        dc = bx
        dc_grouped = (bx)
        dc_z = bz
        dc_partial = bx0
        dc_zero = b0x
        bus = oe ? 8hA5 : bz
        bus_grouped = (oe ? 8hA5 : bz)
        eq_x = a == bx
        arr = {a, bx}
        s_glob = <Types.Pair>(.hi(bx), .lo(a))
        lp = <LocalPair>(.hi(bx), .lo(a))
        s_loc = $flatten(lp)
        mask = a & bx
        r.d = a
        reg_out = r.q
        lit_x = 12hx0
        lit_z = 12hz0
        lit_0x = 12h0x
        lit_sx = 8shx
        s_neg = -4sb1000
    }
}

module xz_param_generic #(WIDTH = 8) (
    input oe,
    input data[WIDTH],
    output dc_param[WIDTH],
    output dc_param_grouped[WIDTH],
    output dc_param_z[WIDTH],
    output dc_param_partial[WIDTH],
    signed output dc_param_signed[WIDTH],
    signed output dc_param_signed_partial[WIDTH],
    output bus[WIDTH],
    output fn_bw[WIDTH]
) {
    always {
        dc_param = bx
        dc_param_grouped = (bx)
        dc_param_z = bz
        dc_param_partial = bx0
        dc_param_signed = sbx
        dc_param_signed_partial = sbx0
        bus = oe ? data : bz
        fn_bw = $unsigned(data | 4b0001) & bx
    }
}

module xz_param_mono #(WIDTH = 8) (
    input data[WIDTH],
    output arr[2][WIDTH],
    output arr_elem[2][WIDTH],
    output resized[WIDTH]
) {
    always {
        arr = {data, bx}
        arr_elem[0] = bx
        arr_elem[1] = data
        resized = $resize(bx, WIDTH)
    }
}
"#;
        let translated = translate_source(source);
        assert!(
            translated
                .diagnostics
                .iter()
                .all(|d| d.severity != Severity::Error),
            "unexpected diagnostics: {:#?}",
            translated.diagnostics
        );
        assert_sv_clean(&translated.files);

        let concrete = translated
            .files
            .iter()
            .find(|f| f.name == "xz_concrete.sv")
            .expect("xz_concrete.sv");
        assert!(
            concrete.text.contains("dc = 8'bxxxxxxxx;"),
            "{}",
            concrete.text
        );
        assert!(
            concrete.text.contains("dc_grouped = 8'bxxxxxxxx;"),
            "{}",
            concrete.text
        );
        assert!(
            concrete.text.contains("dc_z = 8'bzzzzzzzz;"),
            "{}",
            concrete.text
        );
        assert!(
            concrete.text.contains("dc_partial = 8'bxxxxxxx0;"),
            "{}",
            concrete.text
        );
        assert!(
            concrete.text.contains("dc_zero = 2'b0x;"),
            "{}",
            concrete.text
        );
        assert!(
            concrete.text.contains("bus = (oe ? 8'hA5 : 8'bzzzzzzzz);"),
            "{}",
            concrete.text
        );
        assert!(
            concrete
                .text
                .contains("bus_grouped = ((oe ? 8'hA5 : 8'bzzzzzzzz));"),
            "{}",
            concrete.text
        );
        assert!(
            concrete.text.contains("eq_x = (a == 8'bxxxxxxxx);"),
            "{}",
            concrete.text
        );
        assert!(
            concrete.text.contains("arr = {a, 8'bxxxxxxxx};"),
            "{}",
            concrete.text
        );
        assert!(
            concrete.text.contains("s_glob = {8'bxxxxxxxx, 8'(a)};"),
            "{}",
            concrete.text
        );
        assert!(
            concrete.text.contains("lp = '{hi: 8'bxxxxxxxx, lo: a};"),
            "{}",
            concrete.text
        );
        assert!(
            concrete.text.contains("mask = (a & 8'bxxxxxxxx);"),
            "{}",
            concrete.text
        );
        assert!(
            concrete.text.contains("D_r_q <= 8'bxxxxxxxx;"),
            "{}",
            concrete.text
        );
        assert!(
            concrete.text.contains("lit_x = 12'hxx0;"),
            "{}",
            concrete.text
        );
        assert!(
            concrete.text.contains("lit_z = 12'hzz0;"),
            "{}",
            concrete.text
        );
        assert!(
            concrete.text.contains("lit_0x = 12'h00x;"),
            "{}",
            concrete.text
        );
        assert!(
            concrete.text.contains("lit_sx = 8'shxx;"),
            "{}",
            concrete.text
        );
        assert!(
            concrete.text.contains("s_neg = 5'sb01000;"),
            "{}",
            concrete.text
        );

        let param_generic = translated
            .files
            .iter()
            .find(|f| f.name == "xz_param_generic.sv")
            .expect("xz_param_generic.sv");
        assert!(
            param_generic.text.contains("parameter WIDTH = 8"),
            "expected xz_param_generic to stay generic:\n{}",
            param_generic.text
        );
        assert!(
            param_generic.text.contains("dc_param = 'x;"),
            "{}",
            param_generic.text
        );
        assert!(
            param_generic.text.contains("dc_param_grouped = 'x;"),
            "{}",
            param_generic.text
        );
        assert!(
            param_generic.text.contains("dc_param_z = 'z;"),
            "{}",
            param_generic.text
        );
        assert!(
            param_generic
                .text
                .contains("dc_param_partial = $unsigned(WIDTH'(2'sbx0));"),
            "{}",
            param_generic.text
        );
        assert!(
            param_generic
                .text
                .contains("dc_param_signed = $signed({(WIDTH){1'bx}});"),
            "{}",
            param_generic.text
        );
        assert!(
            param_generic
                .text
                .contains("dc_param_signed_partial = WIDTH'(2'sbx0);"),
            "{}",
            param_generic.text
        );
        assert!(
            param_generic
                .text
                .contains("bus = (oe ? data : {(WIDTH){1'bz}});"),
            "{}",
            param_generic.text
        );
        assert!(
            !param_generic
                .text
                .contains("fn_bw = ($unsigned((data | 4'b0001)) & 1'bx);")
                && param_generic.text.contains("fn_bw =")
                && param_generic.text.contains("$bits(data)"),
            "{}",
            param_generic.text
        );

        let param_mono = translated
            .files
            .iter()
            .find(|f| f.name == "xz_param_mono.sv")
            .expect("xz_param_mono.sv");
        assert!(
            param_mono.text.contains("arr = {data, 8'bxxxxxxxx};"),
            "{}",
            param_mono.text
        );
        assert!(
            param_mono
                .text
                .contains("arr_elem[(1'd0) * (8) +: (8)] = 8'bxxxxxxxx;"),
            "{}",
            param_mono.text
        );
        assert!(
            param_mono.text.contains("resized = 8'bxxxxxxxx;"),
            "{}",
            param_mono.text
        );

        // Verify exact 4-state evaluation of symbolic x/z widening idioms in sv_adapter.
        let eval_sv = r#"module xz_eval_check #(parameter WIDTH = 8);
    localparam logic [WIDTH-1:0] u_x = {(WIDTH){1'bx}};
    localparam logic [WIDTH-1:0] u_x0 = $unsigned(WIDTH'(2'sbx0));
    localparam logic u_x0_lo = u_x0[0];
    localparam logic u_x0_hi = u_x0[WIDTH-1];
    localparam logic signed [WIDTH-1:0] s_x0 = WIDTH'(2'sbx0);
    localparam logic s_x0_lo = s_x0[0];
    localparam logic s_x0_hi = s_x0[WIDTH-1];
    localparam logic eq_all_x = (8'hFF == 8'bxxxxxxxx);
endmodule
"#;
        let sv_analysis = sv_adapter::analyze(
            &[sv_adapter::SvSource {
                file: FileId(101),
                path: PathBuf::from("xz_eval_check.sv"),
                text: eval_sv.to_owned(),
            }],
            &[],
            &sv_adapter::SvOptions {
                lint: false,
                ..Default::default()
            },
        );
        let sv_errs: Vec<_> = sv_analysis
            .diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .collect();
        assert!(sv_errs.is_empty(), "{sv_errs:#?}");
        let check_mod = sv_analysis
            .modules
            .iter()
            .find(|m| m.name == "xz_eval_check")
            .expect("xz_eval_check");
        let get_param = |name: &str| {
            check_mod
                .params
                .iter()
                .find(|p| p.name == name)
                .unwrap_or_else(|| panic!("missing param {name}"))
        };
        assert!(get_param("u_x").default.is_none());
        assert!(get_param("u_x0").default.is_none());
        assert_eq!(
            get_param("u_x0_lo").default.as_ref().unwrap().bits,
            vec![false]
        );
        assert!(get_param("u_x0_hi").default.is_none());
        assert!(get_param("s_x0").default.is_none());
        assert_eq!(
            get_param("s_x0_lo").default.as_ref().unwrap().bits,
            vec![false]
        );
        assert!(get_param("s_x0_hi").default.is_none());
        assert!(get_param("eq_all_x").default.is_none());
    }

    #[test]
    fn hls_signed_literals_and_sign_extension_work() {
        assert_eq!(super::hls::sign_extend_u128(0, 0), Some(0));
        assert_eq!(super::hls::sign_extend_u128(1, 1), Some(-1));
        assert_eq!(super::hls::sign_extend_u128(0b1011, 4), Some(-5));
        assert_eq!(super::hls::sign_extend_u128(0b0010, 4), Some(2));
        assert_eq!(super::hls::sign_extend_u128(0xFF, 8), Some(-1));
        assert_eq!(super::hls::sign_extend_u128(u128::MAX, 128), Some(-1));
        assert_eq!(super::hls::sign_extend_u128(42, 129), Some(42));
        assert_eq!(super::hls::sign_extend_u128(u128::MAX, 129), None);

        let source = r#"
hls module signed_lit_hls (
    signed input x[8],
    signed output y[8]
) {
    signed var acc[8] = x + sd8 + 4sb1011 + 8shFF
    y = acc
}
"#;
        let translated = translate_source(source);
        assert!(
            translated
                .diagnostics
                .iter()
                .all(|d| d.severity != Severity::Error),
            "unexpected HLS diagnostics: {:#?}",
            translated.diagnostics
        );
        assert_sv_clean(&translated.files);
        let hls_sv = translated
            .files
            .iter()
            .find(|f| f.name == "signed_lit_hls.sv")
            .expect("signed_lit_hls.sv");
        assert!(
            hls_sv.text.contains("signed"),
            "expected signed HLS lowering:\n{}",
            hls_sv.text
        );
        // Constant-folded signed sum: +8 + (-5) + (-1) == +2, or individual signed literals preserved.
        assert!(
            hls_sv.text.contains("8'sd2")
                || hls_sv.text.contains("5'sd8")
                || hls_sv.text.contains("8'shFF")
                || hls_sv.text.contains("-8'sd1")
                || hls_sv.text.contains("8'd2"),
            "expected signed literal arithmetic in HLS SV:\n{}",
            hls_sv.text
        );

        // Negating 128-bit signed minimum must not panic during HLS constant evaluation.
        let min_src = r#"
hls module hls_i128_min (
    input x[8],
    output y[8]
) {
    if (-128sh80000000000000000000000000000000) {
        y = x + 8d1
    } else {
        y = x
    }
}
"#;
        let min_translated = translate_source(min_src);
        assert!(
            min_translated
                .files
                .iter()
                .any(|f| f.name == "hls_i128_min.sv"),
            "expected hls_i128_min.sv to translate without panicking: {:#?}",
            min_translated.diagnostics
        );
    }

    #[test]
    fn non_literal_constant_expressions_do_not_over_widen_xz() {
        let source = r#"
module non_lit_const_xz (
    output cmp_const[8],
    output cmp_named[8],
    output not_const[8],
    output red_const[8],
    output and_const[8],
    output or_const[8],
    output cat_const[8]
) {
    const CMP = (4b1111 == bx)
    always {
        cmp_const = (4b1111 == bx)
        cmp_named = CMP
        not_const = !bx
        red_const = &4b111x
        and_const = 4b1111 & bx
        or_const = 4b0000 | bx
        cat_const = c{bx, 4b0000}
    }
}
"#;
        let translated = translate_source(source);
        assert!(
            translated
                .diagnostics
                .iter()
                .all(|d| d.severity != Severity::Error),
            "unexpected diagnostics: {:#?}",
            translated.diagnostics
        );
        assert_sv_clean(&translated.files);
        let text = &translated
            .files
            .iter()
            .find(|f| f.name == "non_lit_const_xz.sv")
            .expect("non_lit_const_xz.sv")
            .text;
        assert!(text.contains("cmp_const = 1'bx;"), "{text}");
        assert!(text.contains("cmp_named = 1'bx;"), "{text}");
        assert!(text.contains("not_const = 1'bx;"), "{text}");
        assert!(text.contains("red_const = 1'bx;"), "{text}");
        assert!(text.contains("and_const = 4'bxxxx;"), "{text}");
        assert!(text.contains("or_const = 4'bxxxx;"), "{text}");
        assert!(text.contains("cat_const = 5'bx0000;"), "{text}");
    }

    #[test]
    fn generic_multibit_xz_literals_never_truncate_when_param_narrower() {
        let source = r#"
module generic_xz_merge #(W = 8) (
    input sel,
    input a[W],
    output eq_lit,
    output or_lit[4],
    output tern_cmp
) {
    always {
        eq_lit = (a == 4bx010)
        or_lit = a | 4bx
        tern_cmp = (sel ? a : 4bx010) == 4b0010
    }
}

module generic_xz_arr #(W = 8) (
    input a[W],
    output arr_flat[8]
) {
    always {
        arr_flat = $flatten({a, 4bx010})
    }
}

module generic_xz_top (
    input a2[2],
    output arr_flat2[8]
) {
    generic_xz_arr inst(#W(2), .a(a2))
    always {
        arr_flat2 = inst.arr_flat
    }
}
"#;
        let translated = translate_source(source);
        assert!(
            translated
                .diagnostics
                .iter()
                .all(|d| d.severity != Severity::Error),
            "unexpected diagnostics: {:#?}",
            translated.diagnostics
        );
        assert_sv_clean(&translated.files);
        let text = &translated
            .files
            .iter()
            .find(|f| f.name == "generic_xz_merge.sv")
            .expect("generic_xz_merge.sv")
            .text;
        assert!(
            text.contains("parameter W = 8"),
            "expected generic_xz_merge to stay generic:\n{text}"
        );
        assert!(
            text.contains("eq_lit = ((a == $unsigned((((W) > (4)) ? (W) : (4))'(4'sbx010))));")
                || text
                    .contains("eq_lit = (a == $unsigned((((W) > (4)) ? (W) : (4))'(4'sbx010)));"),
            "{text}"
        );
        assert!(
            text.contains("or_lit = (a | {((((W) > (4)) ? (W) : (4))){1'bx}});"),
            "{text}"
        );
        assert!(
            text.contains(
                "tern_cmp = (((sel ? a : $unsigned((((W) > (4)) ? (W) : (4))'(4'sbx010)))) == 4'b0010);"
            ),
            "{text}"
        );
        let arr_text = &translated
            .files
            .iter()
            .find(|f| f.name.starts_with("generic_xz_arr") && f.text.contains("[(2)-1:0] a"))
            .expect("monomorphized W=2 generic_xz_arr output")
            .text;
        assert!(
            arr_text.contains("arr_flat = {4'(a), 4'bx010};"),
            "{arr_text}"
        );

        // Verify 4-state SV evaluation when W = 2 (< 4) and W = 8 (> 4):
        // when W = 2 and a = 2'b10, a == 4bx010 and (0 ? a : 4bx010) == 4b0010 must be 1'bx (not 1'b1),
        // and bits [3:2] of (a | 4bx) must remain x.
        let eval_sv = r#"module xz_merge_narrow_check #(parameter W = 2);
    localparam logic [W-1:0] a = 2'b10;
    localparam logic eq_res = (a == $unsigned((((W) > (4)) ? (W) : (4))'(4'sbx010)));
    localparam logic [3:0] or_res = (a | {((((W) > (4)) ? (W) : (4))){1'bx}});
    localparam logic or_res_hi = or_res[3];
    localparam logic or_res_b1 = or_res[1];
    localparam logic tern_res = ((1'b0 ? a : $unsigned((((W) > (4)) ? (W) : (4))'(4'sbx010))) == 4'b0010);
endmodule
"#;
        let sv_analysis = sv_adapter::analyze(
            &[sv_adapter::SvSource {
                file: FileId(102),
                path: PathBuf::from("xz_merge_narrow_check.sv"),
                text: eval_sv.to_owned(),
            }],
            &[],
            &sv_adapter::SvOptions {
                lint: false,
                ..Default::default()
            },
        );
        let sv_errs: Vec<_> = sv_analysis
            .diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .collect();
        assert!(sv_errs.is_empty(), "{sv_errs:#?}");
        let check_mod = sv_analysis
            .modules
            .iter()
            .find(|m| m.name == "xz_merge_narrow_check")
            .expect("xz_merge_narrow_check");
        let get_param = |name: &str| {
            check_mod
                .params
                .iter()
                .find(|p| p.name == name)
                .unwrap_or_else(|| panic!("missing param {name}"))
        };
        assert!(get_param("eq_res").default.is_none());
        assert!(get_param("or_res_hi").default.is_none());
        assert_eq!(
            get_param("or_res_b1").default.as_ref().unwrap().bits,
            vec![true]
        );
        assert!(get_param("tern_res").default.is_none());
    }
}
