use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use alchitry_diagnostics::Severity;
use lucid_analysis::{
    Db, ModuleId, ModuleRef, ParamEnv, Project, Scope, SourceFile, check_module_with_sim,
    default_env_with_sim,
    eval::evaluate,
    global_scope_with_sim, module_signature_with_sim, module_types_with_sim, parse_file,
    project_index,
    value::{Bit, Constness, ExprInfo, Value, Width},
};
use lucid_syntax::ast;
use num_bigint::BigInt;

use crate::{
    PreviewParam, TranslateOptions,
    names::module_name,
    translate::{expr::constant_literal, find_ast_module},
    width::WExpr,
};

/// A concrete Lucid module instantiation discovered outside Lucid (for example,
/// inside a SystemVerilog source file or testbench).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalLucidInstance {
    pub module: String,
    /// Explicitly overridden parameter values; omitted parameters use Lucid defaults.
    pub params: Vec<(String, Value)>,
}

/// A concrete instantiation of an external (SystemVerilog) module discovered
/// inside elaborated Lucid modules, used to probe Lucid -> SV -> Lucid chains.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExternalSvCall {
    pub module: String,
    pub params: Vec<(String, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModuleTranslationKind {
    /// Parameterless RTL module: emitted once under its original Lucid name.
    Single,
    /// Parameterized RTL module with trivial parameter usage (such as an ID or
    /// simple port/DFF width): emitted once as a clean generic SV module.
    Generic,
    /// Parameterized RTL module with non-trivial parameter usage, or any HLS
    /// module/pipeline: emitted once per concrete specialization.
    Monomorphized,
}

#[derive(Clone, Debug)]
pub(crate) struct Specialization<'db> {
    pub(crate) module_id: ModuleId<'db>,
    pub(crate) lucid_name: String,
    pub(crate) sv_name: String,
    pub(crate) env: ParamEnv<'db>,
    pub(crate) param_values: Vec<(String, Value)>,
    pub(crate) monomorphized: bool,
    pub(crate) child_specs: HashMap<(u32, usize), String>,
    pub(crate) child_envs: HashMap<(u32, usize), ParamEnv<'db>>,
    pub(crate) external_sv_params: HashMap<u32, Vec<Vec<(String, String)>>>,
}

pub(crate) struct MonomorphizationPlan<'db> {
    pub(crate) kinds: HashMap<String, ModuleTranslationKind>,
    pub(crate) specializations: Vec<Specialization<'db>>,
    /// For each monomorphized Lucid module called from SystemVerilog (or a
    /// parameterized top with external overrides), maps `lucid_name` to the
    /// specialization indices dispatched by its SV wrapper.
    pub(crate) sv_wrappers: BTreeMap<String, Vec<usize>>,
    pub(crate) external_sv_calls: Vec<ExternalSvCall>,
}

/// Discovers concrete external (SystemVerilog) module instantiations with
/// parameter overrides made by reachable Lucid modules.
pub fn external_sv_instantiations(
    db: &dyn Db,
    project: Project,
    options: &TranslateOptions,
) -> Vec<ExternalSvCall> {
    build_plan(db, project, options).external_sv_calls
}

pub(crate) fn build_plan<'db>(
    db: &'db dyn Db,
    project: Project,
    options: &TranslateOptions,
) -> MonomorphizationPlan<'db> {
    let simulation = options.simulation;
    let index = project_index(db, project);
    let extern_files = project.extern_files(db);
    let mut globals = index
        .globals
        .first()
        .map(|(_, global)| global_scope_with_sim(db, project, *global, simulation).clone())
        .unwrap_or_default();
    globals.simulation = simulation;

    let mut all_lucid_modules = BTreeMap::<String, ModuleId<'db>>::new();
    for (name, module_ref) in &index.modules {
        if let ModuleRef::Lucid(module_id) = *module_ref
            && !extern_files.contains(&module_id.file(db))
        {
            all_lucid_modules.insert(name.clone(), module_id);
        }
    }

    // Build syntactic instantiation graph once to identify roots (`top == None`)
    // and prune unreachable library modules when `top` is set.
    let mut instantiated_by_lucid = HashSet::<String>::new();
    let mut outgoing = HashMap::<String, Vec<String>>::new();
    for (name, &module_id) in &all_lucid_modules {
        let parsed = parse_file(db, module_id.file(db));
        let mut children = Vec::new();
        for inst in parsed
            .syntax_node()
            .descendants()
            .filter_map(ast::ModuleInst::cast)
        {
            if let Some(target) = inst.module_name().map(|n| n.text())
                && target != *name
            {
                instantiated_by_lucid.insert(target.clone());
                children.push(target);
            }
        }
        outgoing.insert(name.clone(), children);
    }

    let top_name = project.top(db).clone();
    let lucid_modules = if let Some(top) = &top_name {
        let mut reachable = HashSet::<String>::new();
        let mut work = VecDeque::<String>::new();
        if all_lucid_modules.contains_key(top) && reachable.insert(top.clone()) {
            work.push_back(top.clone());
        }
        for ext in &options.external_instances {
            if all_lucid_modules.contains_key(&ext.module) && reachable.insert(ext.module.clone()) {
                work.push_back(ext.module.clone());
            }
        }
        while let Some(cur) = work.pop_front() {
            if let Some(children) = outgoing.get(&cur) {
                for child in children {
                    if all_lucid_modules.contains_key(child) && reachable.insert(child.clone()) {
                        work.push_back(child.clone());
                    }
                }
            }
        }
        all_lucid_modules
            .into_iter()
            .filter(|(name, _)| reachable.contains(name))
            .collect()
    } else {
        all_lucid_modules
    };

    let mut kinds = classify_modules(
        db,
        project,
        &lucid_modules,
        &options.external_instances,
        simulation,
    );

    type SpecKey = (String, Vec<(String, Value)>);
    type SpecQueueItem<'a> = (String, ModuleId<'a>, ParamEnv<'a>, Vec<(String, Value)>);
    let mut queue = VecDeque::<SpecQueueItem<'db>>::new();
    let mut seen_specs = HashMap::<SpecKey, usize>::new();
    let mut raw_specs = Vec::<RawSpec<'db>>::new();
    let mut sv_called_specs = BTreeMap::<String, Vec<usize>>::new();
    let mut external_sv_calls = Vec::<ExternalSvCall>::new();
    let mut seen_sv_calls = HashSet::<ExternalSvCall>::new();

    let enqueue = |name: &str,
                   module_id: ModuleId<'db>,
                   env: ParamEnv<'db>,
                   param_values: Vec<(String, Value)>,
                   seen_specs: &mut HashMap<SpecKey, usize>,
                   raw_specs: &mut Vec<RawSpec<'db>>,
                   queue: &mut VecDeque<SpecQueueItem<'db>>|
     -> usize {
        let key = (name.to_owned(), param_values.clone());
        if let Some(&idx) = seen_specs.get(&key) {
            return idx;
        }
        let idx = raw_specs.len();
        seen_specs.insert(key, idx);
        raw_specs.push(RawSpec {
            module_id,
            lucid_name: name.to_owned(),
            env,
            param_values: param_values.clone(),
            child_specs: HashMap::new(),
            child_envs: HashMap::new(),
            external_sv_params: HashMap::new(),
        });
        queue.push_back((name.to_owned(), module_id, env, param_values));
        idx
    };

    // 1. Seed from SystemVerilog external instantiations first.
    for ext in &options.external_instances {
        let Some(&module_id) = lucid_modules.get(&ext.module) else {
            continue;
        };
        if kinds[&ext.module] != ModuleTranslationKind::Monomorphized {
            let def_env = *default_env_with_sim(db, project, module_id, simulation);
            let def_vals = env_values(db, def_env);
            enqueue(
                &ext.module,
                module_id,
                def_env,
                def_vals,
                &mut seen_specs,
                &mut raw_specs,
                &mut queue,
            );
            continue;
        }
        let (env, values) =
            resolve_external_env(db, project, module_id, &ext.module, &ext.params, &globals);
        let idx = enqueue(
            &ext.module,
            module_id,
            env,
            values,
            &mut seen_specs,
            &mut raw_specs,
            &mut queue,
        );
        let entry = sv_called_specs.entry(ext.module.clone()).or_default();
        if !entry.contains(&idx) {
            entry.push(idx);
        }
    }

    // 2. Seed from `project.top` (if Lucid), or from uninstantiated roots when `top` is `None`.
    if let Some(top) = &top_name {
        if let Some(&module_id) = lucid_modules.get(top) {
            let env = *default_env_with_sim(db, project, module_id, simulation);
            let values = env_values(db, env);
            enqueue(
                top,
                module_id,
                env,
                values,
                &mut seen_specs,
                &mut raw_specs,
                &mut queue,
            );
        }
    } else {
        for (name, &module_id) in &lucid_modules {
            if !instantiated_by_lucid.contains(name) {
                let env = *default_env_with_sim(db, project, module_id, simulation);
                let values = env_values(db, env);
                enqueue(
                    name,
                    module_id,
                    env,
                    values,
                    &mut seen_specs,
                    &mut raw_specs,
                    &mut queue,
                );
            }
        }
    }

    // 3. BFS over concrete Lucid elaborations to discover every reachable specialization.
    let drain_queue = |queue: &mut VecDeque<SpecQueueItem<'db>>,
                       seen_specs: &mut HashMap<SpecKey, usize>,
                       raw_specs: &mut Vec<RawSpec<'db>>,
                       kinds: &HashMap<String, ModuleTranslationKind>,
                       external_sv_calls: &mut Vec<ExternalSvCall>,
                       seen_sv_calls: &mut HashSet<ExternalSvCall>| {
        while let Some((parent_name, parent_id, parent_env, parent_values)) = queue.pop_front() {
            let parent_key = (parent_name.clone(), parent_values);
            let parent_idx = seen_specs[&parent_key];
            let facts = check_module_with_sim(db, project, parent_id, parent_env, simulation);

            for inst in &facts.instances {
                let Some(child_ref) = index.module(&inst.module_name) else {
                    continue;
                };
                match child_ref {
                    ModuleRef::Lucid(child_id) => {
                        if extern_files.contains(&child_id.file(db)) {
                            continue;
                        }
                        let child_kind = kinds
                            .get(&inst.module_name)
                            .copied()
                            .unwrap_or(ModuleTranslationKind::Single);
                        let elem_envs = if inst.instance_params.is_empty() {
                            vec![inst.params.clone()]
                        } else {
                            inst.instance_params.clone()
                        };
                        for (elem_idx, elem_values) in elem_envs.into_iter().enumerate() {
                            let concrete_env = ParamEnv::new(db, elem_values.clone());
                            if child_kind == ModuleTranslationKind::Monomorphized {
                                let values = env_values_from_slice(&elem_values);
                                let child_spec_idx = enqueue(
                                    &inst.module_name,
                                    child_id,
                                    concrete_env,
                                    values,
                                    seen_specs,
                                    raw_specs,
                                    queue,
                                );
                                raw_specs[parent_idx]
                                    .child_specs
                                    .insert((inst.start, elem_idx), child_spec_idx);
                                raw_specs[parent_idx]
                                    .child_envs
                                    .insert((inst.start, elem_idx), concrete_env);
                            } else {
                                // Still ensure reachable Single/Generic modules get explored
                                // in case they transitively instantiate a Monomorphized module
                                // with constant params.
                                let def_env =
                                    *default_env_with_sim(db, project, child_id, simulation);
                                let def_vals = env_values(db, def_env);
                                enqueue(
                                    &inst.module_name,
                                    child_id,
                                    def_env,
                                    def_vals,
                                    seen_specs,
                                    raw_specs,
                                    queue,
                                );
                            }
                        }
                    }
                    ModuleRef::External(_) => {
                        let elem_envs = if inst.instance_params.is_empty() {
                            vec![inst.params.clone()]
                        } else {
                            inst.instance_params.clone()
                        };
                        let mut elem_sv_params = Vec::with_capacity(elem_envs.len());
                        for elem_values in elem_envs {
                            let sv_params = external_sv_call_params(&elem_values);
                            if !sv_params.is_empty() {
                                let call = ExternalSvCall {
                                    module: inst.module_name.clone(),
                                    params: sv_params.clone(),
                                };
                                if seen_sv_calls.insert(call.clone()) {
                                    external_sv_calls.push(call);
                                }
                            }
                            elem_sv_params.push(sv_params);
                        }
                        raw_specs[parent_idx]
                            .external_sv_params
                            .insert(inst.start, elem_sv_params);
                    }
                }
            }
        }
    };

    drain_queue(
        &mut queue,
        &mut seen_specs,
        &mut raw_specs,
        &kinds,
        &mut external_sv_calls,
        &mut seen_sv_calls,
    );

    // 4. When `top` is `None` (standalone library / multi-root translation), ensure every
    // module is emitted so standalone translation and corpus checks cover all project files.
    if top_name.is_none() {
        for (name, &module_id) in &lucid_modules {
            let kind = kinds[name];
            let has_any = raw_specs.iter().any(|s| s.lucid_name == *name);
            if !has_any {
                let def_env = *default_env_with_sim(db, project, module_id, simulation);
                let def_vals = env_values(db, def_env);
                let all_concrete = def_env
                    .values(db)
                    .iter()
                    .all(|(_, v)| v.constness.is_known() && !v.width().is_unknown());
                if kind == ModuleTranslationKind::Monomorphized && !all_concrete {
                    // Uninstantiated library module with required/unknown params when top == None:
                    // keep generic so standalone library translation succeeds.
                    kinds.insert(name.clone(), ModuleTranslationKind::Generic);
                }
                enqueue(
                    name,
                    module_id,
                    def_env,
                    def_vals,
                    &mut seen_specs,
                    &mut raw_specs,
                    &mut queue,
                );
            }
        }
        drain_queue(
            &mut queue,
            &mut seen_specs,
            &mut raw_specs,
            &kinds,
            &mut external_sv_calls,
            &mut seen_sv_calls,
        );
    }

    // Count specializations per Lucid module and check which need SV wrappers.
    let mut specs_per_module = HashMap::<String, Vec<usize>>::new();
    for (idx, spec) in raw_specs.iter().enumerate() {
        specs_per_module
            .entry(spec.lucid_name.clone())
            .or_default()
            .push(idx);
    }

    let mut sv_wrappers = BTreeMap::<String, Vec<usize>>::new();
    for (name, spec_indices) in &specs_per_module {
        if kinds[name] != ModuleTranslationKind::Monomorphized {
            continue;
        }
        let sv_called = sv_called_specs.get(name);
        let is_top = top_name.as_deref() == Some(name.as_str());
        if let Some(called) = sv_called {
            // If SV instantiates a monomorphized module, emit a dispatch wrapper
            // under the original Lucid name covering all SV-called specs (plus
            // top's default spec if this module is also `top`).
            let mut dispatch = called.clone();
            if is_top {
                for &idx in spec_indices {
                    if !dispatch.contains(&idx) {
                        dispatch.push(idx);
                    }
                }
            }
            sv_wrappers.insert(name.clone(), dispatch);
        }
    }

    // Assign deterministic, collision-free SV module names.
    let mut used_names = HashSet::<String>::new();
    for (name, _) in &index.modules {
        used_names.insert(module_name(name));
    }
    let mut assigned_names = vec![String::new(); raw_specs.len()];
    for (idx, spec) in raw_specs.iter().enumerate() {
        let kind = kinds[&spec.lucid_name];
        let base_sv = module_name(&spec.lucid_name);
        let spec_count = specs_per_module[&spec.lucid_name].len();
        let has_wrapper = sv_wrappers.contains_key(&spec.lucid_name);
        let is_top = top_name.as_deref() == Some(spec.lucid_name.as_str());
        let is_uninstantiated_root =
            top_name.is_none() && !instantiated_by_lucid.contains(&spec.lucid_name);

        let sv_name = if kind != ModuleTranslationKind::Monomorphized
            || (!has_wrapper && spec_count == 1 && (is_top || is_uninstantiated_root))
        {
            base_sv
        } else {
            allocate_mono_name(&base_sv, &spec.param_values, &mut used_names)
        };
        assigned_names[idx] = sv_name;
    }

    // Materialize final Specialization list with resolved child SV module names.
    let mut specializations = Vec::with_capacity(raw_specs.len());
    for (idx, raw) in raw_specs.into_iter().enumerate() {
        let kind = kinds[&raw.lucid_name];
        let child_specs = raw
            .child_specs
            .into_iter()
            .map(|(key, child_idx)| (key, assigned_names[child_idx].clone()))
            .collect();
        specializations.push(Specialization {
            module_id: raw.module_id,
            lucid_name: raw.lucid_name,
            sv_name: assigned_names[idx].clone(),
            env: raw.env,
            param_values: raw.param_values,
            monomorphized: kind == ModuleTranslationKind::Monomorphized,
            child_specs,
            child_envs: raw.child_envs,
            external_sv_params: raw.external_sv_params,
        });
    }

    MonomorphizationPlan {
        kinds,
        specializations,
        sv_wrappers,
        external_sv_calls,
    }
}

pub(crate) struct PreviewPlanEntry {
    pub(crate) lucid_name: String,
    pub(crate) monomorphized: bool,
    pub(crate) inlined_params: Vec<PreviewParam>,
    pub(crate) param_errors: Vec<String>,
    pub(crate) root_spec_idx: Option<usize>,
}

pub(crate) struct PreviewPlan<'db> {
    pub(crate) plan: MonomorphizationPlan<'db>,
    pub(crate) entries: Vec<PreviewPlanEntry>,
    pub(crate) has_globals: bool,
}

/// Builds a detached monomorphization plan rooted strictly at the Lucid modules
/// declared in `file`, ignoring `project.top` and external SV callers.
///
/// Modules classified as `Generic` or `Single` keep their generic SV parameters
/// and have an empty `inlined_params` list. Modules classified as `Monomorphized`
/// expose their parameters in `inlined_params`, auto-evaluating default (`=`) and
/// test (`~`) values while applying any user-supplied preview `param_overrides`.
pub(crate) fn build_preview_plan<'db>(
    db: &'db dyn Db,
    project: Project,
    file: SourceFile,
    param_overrides: &HashMap<String, Vec<(String, String)>>,
    simulation: bool,
) -> PreviewPlan<'db> {
    let index = project_index(db, project);
    let extern_files = project.extern_files(db);
    let mut globals = index
        .globals
        .first()
        .map(|(_, global)| global_scope_with_sim(db, project, *global, simulation).clone())
        .unwrap_or_default();
    globals.simulation = simulation;

    let parsed_target = parse_file(db, file);
    let mut declared_modules = Vec::<String>::new();
    let mut seen_declared = HashSet::<String>::new();
    let mut has_globals = false;
    for item in parsed_target.tree().items() {
        match item {
            ast::Item::Module(module) => {
                if let Some(name) = module.name() {
                    let text = name.text();
                    if seen_declared.insert(text.clone()) {
                        declared_modules.push(text);
                    }
                }
            }
            ast::Item::HlsModule(module) => {
                if let Some(name) = module.name() {
                    let text = name.text();
                    if seen_declared.insert(text.clone()) {
                        declared_modules.push(text);
                    }
                }
            }
            ast::Item::Global(_) => {
                has_globals = true;
            }
        }
    }

    let mut all_lucid_modules = BTreeMap::<String, ModuleId<'db>>::new();
    for (name, module_ref) in &index.modules {
        if let ModuleRef::Lucid(module_id) = *module_ref
            && !extern_files.contains(&module_id.file(db))
        {
            all_lucid_modules.insert(name.clone(), module_id);
        }
    }

    let mut outgoing = HashMap::<String, Vec<String>>::new();
    for (name, &module_id) in &all_lucid_modules {
        let parsed = parse_file(db, module_id.file(db));
        let mut children = Vec::new();
        for inst in parsed
            .syntax_node()
            .descendants()
            .filter_map(ast::ModuleInst::cast)
        {
            if let Some(target) = inst.module_name().map(|n| n.text())
                && target != *name
            {
                children.push(target);
            }
        }
        outgoing.insert(name.clone(), children);
    }

    let mut reachable = HashSet::<String>::new();
    let mut work = VecDeque::<String>::new();
    for name in &declared_modules {
        if all_lucid_modules.contains_key(name) && reachable.insert(name.clone()) {
            work.push_back(name.clone());
        }
    }
    while let Some(cur) = work.pop_front() {
        if let Some(children) = outgoing.get(&cur) {
            for child in children {
                if all_lucid_modules.contains_key(child) && reachable.insert(child.clone()) {
                    work.push_back(child.clone());
                }
            }
        }
    }
    let lucid_modules: BTreeMap<String, ModuleId<'db>> = all_lucid_modules
        .into_iter()
        .filter(|(name, _)| reachable.contains(name))
        .collect();

    let kinds = classify_modules(db, project, &lucid_modules, &[], simulation);

    type SpecKey = (String, Vec<(String, Value)>);
    type SpecQueueItem<'a> = (String, ModuleId<'a>, ParamEnv<'a>, Vec<(String, Value)>);
    let mut queue = VecDeque::<SpecQueueItem<'db>>::new();
    let mut seen_specs = HashMap::<SpecKey, usize>::new();
    let mut raw_specs = Vec::<RawSpec<'db>>::new();
    let mut root_indices = HashSet::<usize>::new();

    let enqueue = |name: &str,
                   module_id: ModuleId<'db>,
                   env: ParamEnv<'db>,
                   param_values: Vec<(String, Value)>,
                   seen_specs: &mut HashMap<SpecKey, usize>,
                   raw_specs: &mut Vec<RawSpec<'db>>,
                   queue: &mut VecDeque<SpecQueueItem<'db>>|
     -> usize {
        let key = (name.to_owned(), param_values.clone());
        if let Some(&idx) = seen_specs.get(&key) {
            return idx;
        }
        let idx = raw_specs.len();
        seen_specs.insert(key, idx);
        raw_specs.push(RawSpec {
            module_id,
            lucid_name: name.to_owned(),
            env,
            param_values: param_values.clone(),
            child_specs: HashMap::new(),
            child_envs: HashMap::new(),
            external_sv_params: HashMap::new(),
        });
        queue.push_back((name.to_owned(), module_id, env, param_values));
        idx
    };

    let mut entries = Vec::with_capacity(declared_modules.len());
    for mod_name in &declared_modules {
        let Some(&module_id) = lucid_modules.get(mod_name) else {
            continue;
        };
        let kind = kinds
            .get(mod_name)
            .copied()
            .unwrap_or(ModuleTranslationKind::Single);
        let monomorphized = kind == ModuleTranslationKind::Monomorphized;
        let sig = module_signature_with_sim(db, project, module_id, simulation);
        let inlined_params: Vec<PreviewParam> = if monomorphized && !sig.params.is_empty() {
            sig.params
                .iter()
                .map(|p| PreviewParam {
                    name: p.name.clone(),
                    default_expr: p.default_expr.clone(),
                    test_only: p.test_only,
                    constraint: p.constraint.clone(),
                })
                .collect()
        } else {
            Vec::new()
        };

        if monomorphized && !sig.params.is_empty() {
            let overrides = param_overrides
                .get(mod_name)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let (env, values, param_errors) =
                resolve_preview_env(db, project, module_id, mod_name, overrides, &globals);
            let root_spec_idx = if param_errors.is_empty() {
                let idx = enqueue(
                    mod_name,
                    module_id,
                    env,
                    values,
                    &mut seen_specs,
                    &mut raw_specs,
                    &mut queue,
                );
                root_indices.insert(idx);
                Some(idx)
            } else {
                None
            };
            entries.push(PreviewPlanEntry {
                lucid_name: mod_name.clone(),
                monomorphized,
                inlined_params,
                param_errors,
                root_spec_idx,
            });
        } else {
            let def_env = *default_env_with_sim(db, project, module_id, simulation);
            let def_vals = env_values(db, def_env);
            let idx = enqueue(
                mod_name,
                module_id,
                def_env,
                def_vals,
                &mut seen_specs,
                &mut raw_specs,
                &mut queue,
            );
            root_indices.insert(idx);
            entries.push(PreviewPlanEntry {
                lucid_name: mod_name.clone(),
                monomorphized,
                inlined_params,
                param_errors: Vec::new(),
                root_spec_idx: Some(idx),
            });
        }
    }

    // BFS over concrete Lucid elaborations to discover child specializations
    // needed by the previewed modules.
    while let Some((parent_name, parent_id, parent_env, parent_values)) = queue.pop_front() {
        let parent_key = (parent_name.clone(), parent_values);
        let parent_idx = seen_specs[&parent_key];
        let facts = check_module_with_sim(db, project, parent_id, parent_env, simulation);

        for inst in &facts.instances {
            let Some(ModuleRef::Lucid(child_id)) = index.module(&inst.module_name) else {
                continue;
            };
            if extern_files.contains(&child_id.file(db)) {
                continue;
            }
            let child_kind = kinds
                .get(&inst.module_name)
                .copied()
                .unwrap_or(ModuleTranslationKind::Single);
            let elem_envs = if inst.instance_params.is_empty() {
                vec![inst.params.clone()]
            } else {
                inst.instance_params.clone()
            };
            for (elem_idx, elem_values) in elem_envs.into_iter().enumerate() {
                let concrete_env = ParamEnv::new(db, elem_values.clone());
                if child_kind == ModuleTranslationKind::Monomorphized {
                    let values = env_values_from_slice(&elem_values);
                    let child_spec_idx = enqueue(
                        &inst.module_name,
                        child_id,
                        concrete_env,
                        values,
                        &mut seen_specs,
                        &mut raw_specs,
                        &mut queue,
                    );
                    raw_specs[parent_idx]
                        .child_specs
                        .insert((inst.start, elem_idx), child_spec_idx);
                    raw_specs[parent_idx]
                        .child_envs
                        .insert((inst.start, elem_idx), concrete_env);
                } else {
                    let def_env = *default_env_with_sim(db, project, child_id, simulation);
                    let def_vals = env_values(db, def_env);
                    enqueue(
                        &inst.module_name,
                        child_id,
                        def_env,
                        def_vals,
                        &mut seen_specs,
                        &mut raw_specs,
                        &mut queue,
                    );
                }
            }
        }
    }

    // Assign clean base names to preview roots and collision-free specialized names
    // to any distinct child specializations.
    let mut used_names = HashSet::<String>::new();
    for (name, _) in &index.modules {
        used_names.insert(module_name(name));
    }
    let mut assigned_names = vec![String::new(); raw_specs.len()];
    for (idx, spec) in raw_specs.iter().enumerate() {
        let kind = kinds
            .get(&spec.lucid_name)
            .copied()
            .unwrap_or(ModuleTranslationKind::Single);
        let base_sv = module_name(&spec.lucid_name);
        let sv_name = if kind != ModuleTranslationKind::Monomorphized || root_indices.contains(&idx)
        {
            base_sv
        } else {
            allocate_mono_name(&base_sv, &spec.param_values, &mut used_names)
        };
        assigned_names[idx] = sv_name;
    }

    let mut specializations = Vec::with_capacity(raw_specs.len());
    for (idx, raw) in raw_specs.into_iter().enumerate() {
        let kind = kinds
            .get(&raw.lucid_name)
            .copied()
            .unwrap_or(ModuleTranslationKind::Single);
        let child_specs = raw
            .child_specs
            .into_iter()
            .map(|(key, child_idx)| (key, assigned_names[child_idx].clone()))
            .collect();
        specializations.push(Specialization {
            module_id: raw.module_id,
            lucid_name: raw.lucid_name,
            sv_name: assigned_names[idx].clone(),
            env: raw.env,
            param_values: raw.param_values,
            monomorphized: kind == ModuleTranslationKind::Monomorphized,
            child_specs,
            child_envs: raw.child_envs,
            external_sv_params: raw.external_sv_params,
        });
    }

    PreviewPlan {
        plan: MonomorphizationPlan {
            kinds,
            specializations,
            sv_wrappers: BTreeMap::new(),
            external_sv_calls: Vec::new(),
        },
        entries,
        has_globals,
    }
}

fn parse_preview_param_expr(raw: &str) -> Result<ast::Expr, String> {
    let snippet = format!("module preview_param () {{\n    const P = {raw}\n}}\n");
    let parsed = lucid_syntax::parse(&snippet);
    if let Some(err) = parsed.errors().first() {
        return Err(err.message.clone());
    }
    let body = parsed
        .tree()
        .items()
        .find_map(|item| match item {
            ast::Item::Module(m) => m.body(),
            _ => None,
        })
        .ok_or_else(|| "expected a constant expression".to_owned())?;
    let mut stats = body.stats();
    let expr = match stats.next() {
        Some(ast::Stat::Const(c)) => c.value(),
        _ => None,
    };
    if stats.next().is_some() {
        return Err("expected a single constant expression".to_owned());
    }
    expr.ok_or_else(|| "expected a constant expression".to_owned())
}

fn resolve_preview_env<'db>(
    db: &'db dyn Db,
    project: Project,
    module_id: ModuleId<'db>,
    module_name: &str,
    overrides: &[(String, String)],
    globals: &lucid_analysis::GlobalScope,
) -> (ParamEnv<'db>, Vec<(String, Value)>, Vec<String>) {
    let sig = module_signature_with_sim(db, project, module_id, globals.simulation);
    let parsed = parse_file(db, module_id.file(db));
    let param_list = parsed.tree().items().find_map(|item| match item {
        ast::Item::Module(m) if m.name().is_some_and(|n| n.text() == module_name) => m.param_list(),
        ast::Item::HlsModule(m) if m.name().is_some_and(|n| n.text() == module_name) => {
            m.param_list()
        }
        _ => None,
    });

    let override_map: HashMap<&str, &str> = overrides
        .iter()
        .map(|(k, v)| (k.as_str(), v.trim()))
        .collect();
    let mut scope = Scope::new(globals.clone());
    let mut env_entries = Vec::with_capacity(sig.params.len());
    let mut values = Vec::with_capacity(sig.params.len());
    let mut errors = Vec::new();

    for param in &sig.params {
        let param_ast = param_list.as_ref().and_then(|list| {
            list.params()
                .find(|p| p.name().is_some_and(|n| n.text() == param.name))
        });

        let user_text = override_map
            .get(param.name.as_str())
            .copied()
            .filter(|text| !text.is_empty());

        let mut param_valid = true;
        let info = if let Some(raw_text) = user_text {
            match parse_preview_param_expr(raw_text) {
                Ok(expr) => {
                    let mut diags = Vec::new();
                    let evaluated = evaluate(&expr, &scope, &mut diags);
                    if let Some(diag) = diags.iter().find(|d| d.severity == Severity::Error) {
                        errors.push(format!("Parameter '{}': {}", param.name, diag.message));
                        param_valid = false;
                        ExprInfo::undefined(Width::Unknown, Constness::Fixed)
                    } else if evaluated.is_poisoned()
                        || !evaluated.constness.is_known()
                        || evaluated.width().is_unknown()
                    {
                        errors.push(format!(
                            "Parameter '{}': must evaluate to a constant value",
                            param.name
                        ));
                        param_valid = false;
                        ExprInfo::undefined(Width::Unknown, Constness::Fixed)
                    } else {
                        evaluated
                    }
                }
                Err(err) => {
                    errors.push(format!("Parameter '{}': {err}", param.name));
                    param_valid = false;
                    ExprInfo::undefined(Width::Unknown, Constness::Fixed)
                }
            }
        } else if let Some(default_expr) = param_ast
            .as_ref()
            .and_then(|p| p.default())
            .and_then(|d| d.expr())
        {
            let mut diags = Vec::new();
            let evaluated = evaluate(&default_expr, &scope, &mut diags);
            if evaluated.is_poisoned()
                || !evaluated.constness.is_known()
                || evaluated.width().is_unknown()
            {
                if let Some(default) = &param.default
                    && default.constness.is_known()
                    && !default.width().is_unknown()
                {
                    default.clone()
                } else {
                    errors.push(format!(
                        "Parameter '{}': default value could not be evaluated",
                        param.name
                    ));
                    param_valid = false;
                    ExprInfo::undefined(Width::Unknown, Constness::Fixed)
                }
            } else {
                evaluated
            }
        } else if let Some(default) = &param.default
            && default.constness.is_known()
            && !default.width().is_unknown()
        {
            default.clone()
        } else {
            errors.push(format!(
                "Parameter '{}' requires a value to preview this monomorphized module",
                param.name
            ));
            param_valid = false;
            ExprInfo::undefined(Width::Unknown, Constness::Fixed)
        };

        scope.add_param(param.name.clone(), info.clone());

        if param_valid
            && let Some(constraint_expr) = param_ast
                .as_ref()
                .and_then(|p| p.constraint())
                .and_then(|c| c.expr())
        {
            let mut diags = Vec::new();
            let constraint_result = evaluate(&constraint_expr, &scope, &mut diags);
            if constraint_result.constness.is_known()
                && constraint_result.value.logical_truth() == Bit::B0
            {
                let constraint_text = param.constraint.as_deref().unwrap_or("constraint");
                errors.push(format!(
                    "Parameter '{}' does not satisfy constraint '{constraint_text}'",
                    param.name
                ));
            }
        }

        values.push((param.name.clone(), info.value.clone()));
        env_entries.push((param.name.clone(), info));
    }

    (ParamEnv::new(db, env_entries), values, errors)
}

struct RawSpec<'db> {
    module_id: ModuleId<'db>,
    lucid_name: String,
    env: ParamEnv<'db>,
    param_values: Vec<(String, Value)>,
    child_specs: HashMap<(u32, usize), usize>,
    child_envs: HashMap<(u32, usize), ParamEnv<'db>>,
    external_sv_params: HashMap<u32, Vec<Vec<(String, String)>>>,
}

/// Classifies every Lucid module in the project as `Single`, `Generic`, or `Monomorphized`.
fn classify_modules<'db>(
    db: &'db dyn Db,
    project: Project,
    lucid_modules: &BTreeMap<String, ModuleId<'db>>,
    external_instances: &[ExternalLucidInstance],
    simulation: bool,
) -> HashMap<String, ModuleTranslationKind> {
    let mut kinds = HashMap::new();
    let mut param_edges = HashMap::<String, HashSet<String>>::new();

    for (name, &module_id) in lucid_modules {
        let sig = module_signature_with_sim(db, project, module_id, simulation);
        if sig.kind.is_hls() {
            kinds.insert(name.clone(), ModuleTranslationKind::Monomorphized);
            continue;
        }
        if sig.params.is_empty() {
            kinds.insert(name.clone(), ModuleTranslationKind::Single);
            continue;
        }
        let Some(ast_module) = find_ast_module(db, module_id.file(db), name) else {
            kinds.insert(name.clone(), ModuleTranslationKind::Generic);
            continue;
        };

        let param_names: HashSet<String> = sig.params.iter().map(|p| p.name.clone()).collect();
        let has_non_scalar_external = external_instances.iter().any(|ext| {
            ext.module == *name
                && ext.params.iter().any(|(_, val)| {
                    !matches!(val, Value::Bits(bits) if !bits.signed && bits.bits.len() <= 32)
                })
        });

        let generic_types = module_types_with_sim(db, project, module_id, simulation);
        let non_trivial = has_non_scalar_external
            || is_non_trivial_rtl_module(&ast_module, &sig.params, &param_names, generic_types);

        if non_trivial {
            kinds.insert(name.clone(), ModuleTranslationKind::Monomorphized);
        } else {
            kinds.insert(name.clone(), ModuleTranslationKind::Generic);
            // Track children to which this module forwards any of its own parameters.
            let forwarded = collect_param_forwarded_children(&ast_module, &param_names);
            if !forwarded.is_empty() {
                param_edges.insert(name.clone(), forwarded);
            }
        }
    }

    // If any Lucid caller passes a signed, non-scalar, or >32-bit parameter override
    // to a `Generic` module, promote that child to `Monomorphized` so `parameter int unsigned`
    // never drops signedness or truncates >32-bit constants.
    for &caller_id in lucid_modules.values() {
        let def_env = *default_env_with_sim(db, project, caller_id, simulation);
        let facts = check_module_with_sim(db, project, caller_id, def_env, simulation);
        for inst in &facts.instances {
            if kinds.get(&inst.module_name) != Some(&ModuleTranslationKind::Generic) {
                continue;
            }
            let elem_envs = if inst.instance_params.is_empty() {
                std::slice::from_ref(&inst.params)
            } else {
                inst.instance_params.as_slice()
            };
            let has_non_u32 = elem_envs.iter().any(|env| {
                env.iter().any(|(_, info)| {
                    info.constness.is_known()
                        && !matches!(&info.value, Value::Bits(bits) if !bits.signed && bits.bits.len() <= 32)
                })
            });
            if has_non_u32 {
                kinds.insert(
                    inst.module_name.clone(),
                    ModuleTranslationKind::Monomorphized,
                );
            }
        }
    }

    let index = project_index(db, project);
    let external_needs_mono: HashSet<String> = index
        .modules
        .iter()
        .filter_map(|(name, module_ref)| {
            let ModuleRef::External(ext) = *module_ref else {
                return None;
            };
            ext.interface(db)
                .ports
                .iter()
                .any(|port| port.sv_dims_default_only)
                .then(|| name.clone())
        })
        .collect();

    // Fixed-point transitive propagation: if a Generic module passes one of its
    // parameters into a Monomorphized child (or into an external SV module whose
    // port widths depend on module localparams / parameter-dependent typedefs),
    // it must be Monomorphized too.
    loop {
        let mut changed = false;
        for (parent, children) in &param_edges {
            if kinds.get(parent) == Some(&ModuleTranslationKind::Monomorphized) {
                continue;
            }
            if children.iter().any(|child| {
                kinds.get(child) == Some(&ModuleTranslationKind::Monomorphized)
                    || external_needs_mono.contains(child)
            }) {
                kinds.insert(parent.clone(), ModuleTranslationKind::Monomorphized);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    kinds
}

pub(crate) fn external_sv_call_params(values: &[(String, ExprInfo)]) -> Vec<(String, String)> {
    let mut sv_params = Vec::new();
    for (pname, pinfo) in values {
        if pinfo.constness.is_known()
            && let Some(lit) = constant_literal(&pinfo.value)
        {
            sv_params.push((pname.clone(), lit));
        }
    }
    sv_params.sort_by(|a, b| a.0.cmp(&b.0));
    sv_params
}

fn is_non_trivial_rtl_module(
    ast_module: &ast::Module,
    params: &[lucid_analysis::ParamSignature],
    param_names: &HashSet<String>,
    generic_types: &lucid_analysis::ModuleTypes,
) -> bool {
    // 1. Check parameter defaults: must have an explicit scalar unsigned <=32-bit default
    //    that does not depend on another parameter or call a function.
    for param in params {
        let Some(default) = &param.default else {
            return true;
        };
        let Value::Bits(bits) = &default.value else {
            return true;
        };
        if !matches!(default.width(), Width::Bits(_)) || bits.signed || bits.bits.len() > 32 {
            return true;
        }
    }
    if let Some(param_list) = ast_module.param_list() {
        for param in param_list.params() {
            let Some(expr) = param.default().and_then(|d| d.expr()) else {
                return true;
            };
            if expr_references_any(&expr, param_names) || expr_has_function_call(&expr) {
                return true;
            }
        }
    }

    // Build quick lookup from expression text range to generic ExprInfo.
    let expr_map: HashMap<(u32, u32), &ExprInfo> = generic_types
        .expressions
        .iter()
        .map(|e| ((e.start, e.end), &e.info))
        .collect();

    // Track 1-D non-struct signal/port/dff declarations: `(normalized_width, has_explicit_width)`
    // and signedness, removing any name declared multiple times (e.g. sibling block-local `sig`s).
    let mut decl_1d_widths = HashMap::<String, (String, bool)>::new();
    let mut decl_signed = HashMap::<String, bool>::new();
    let mut seen_decl_names = HashSet::<String>::new();
    let mut ambiguous_names = HashSet::<String>::new();

    let mut record_decl =
        |name: String, signed: bool, sym_info: Option<(String, bool)>, allow_dup_same: bool| {
            if !seen_decl_names.insert(name.clone()) {
                let same = allow_dup_same
                    && decl_signed.get(&name) == Some(&signed)
                    && decl_1d_widths.get(&name) == sym_info.as_ref();
                if !same {
                    ambiguous_names.insert(name.clone());
                    decl_1d_widths.remove(&name);
                    decl_signed.remove(&name);
                }
                return;
            }
            decl_signed.insert(name.clone(), signed);
            if let Some(info) = sym_info {
                decl_1d_widths.insert(name, info);
            }
        };

    // 2. Check port widths: trivial allows 1-D non-struct bit-vectors with simple
    //    scalar parameter arithmetic (such as `[WIDTH]` or `[SIZE + DIV]`).
    if let Some(port_list) = ast_module.port_list() {
        for port in port_list.ports() {
            if let Some(width) = port.width() {
                if width_is_non_trivial(&width, param_names) {
                    return true;
                }
                if let Some(name) = port.name().map(|n| n.text()) {
                    record_decl(name, port.is_signed(), simple_1d_width_key(&width), false);
                }
            } else if let Some(name) = port.name().map(|n| n.text()) {
                record_decl(name, port.is_signed(), Some(("1".to_owned(), false)), false);
            }
        }
    }

    let Some(body) = ast_module.body() else {
        return false;
    };

    // First pass over declarations to populate `decl_1d_widths` and `decl_signed`.
    for node in body.syntax().descendants() {
        if let Some(sig) = ast::SigDec::cast(node.clone()) {
            if let Some(width) = sig.width() {
                if width_is_non_trivial(&width, param_names) {
                    return true;
                }
                if let Some(name) = sig.name().map(|n| n.text()) {
                    record_decl(name, sig.is_signed(), simple_1d_width_key(&width), true);
                }
            } else if let Some(name) = sig.name().map(|n| n.text()) {
                record_decl(name, sig.is_signed(), Some(("1".to_owned(), false)), true);
            }
        } else if let Some(dff) = ast::DffDec::cast(node.clone()) {
            if let Some(width) = dff.width() {
                if width_is_non_trivial(&width, param_names) {
                    return true;
                }
                if let Some(name) = dff.name().map(|n| n.text()) {
                    let signed = dff.is_signed();
                    let sym = simple_1d_width_key(&width);
                    record_decl(name.clone(), signed, sym.clone(), false);
                    record_decl(format!("{name}.q"), signed, sym.clone(), false);
                    record_decl(format!("{name}.d"), signed, sym, false);
                }
            } else if let Some(name) = dff.name().map(|n| n.text()) {
                let signed = dff.is_signed();
                let sym = Some(("1".to_owned(), false));
                record_decl(name.clone(), signed, sym.clone(), false);
                record_decl(format!("{name}.q"), signed, sym.clone(), false);
                record_decl(format!("{name}.d"), signed, sym, false);
            }
        }
    }
    for amb in &ambiguous_names {
        decl_1d_widths.remove(amb);
        decl_signed.remove(amb);
    }

    // Collect expressions whose Lucid width cast is provably elided by the enclosing
    // assignment target width (matching `translate::expr`'s elision rules).
    let mut elided_expr_ranges = HashSet::<(u32, u32)>::new();
    for node in body.syntax().descendants() {
        if let Some(assign) = ast::AssignStat::cast(node.clone()) {
            if let (Some(target), Some(value)) = (assign.target(), assign.value())
                && target.bit_selection().is_none()
            {
                let key = target
                    .names()
                    .map(|n| n.text())
                    .collect::<Vec<_>>()
                    .join(".");
                if let Some((target_sym, _)) = decl_1d_widths.get(&key) {
                    mark_elided_casts(
                        &value,
                        target_sym,
                        true,
                        &decl_1d_widths,
                        &decl_signed,
                        &mut elided_expr_ranges,
                    );
                }
            }
        } else if let Some(sig) = ast::SigDec::cast(node)
            && let (Some(name), Some(init)) = (sig.name().map(|n| n.text()), sig.init())
            && let Some((target_sym, _)) = decl_1d_widths.get(&name)
        {
            mark_elided_casts(
                &init,
                target_sym,
                true,
                &decl_1d_widths,
                &decl_signed,
                &mut elided_expr_ranges,
            );
        }
    }

    let expr_width_unknown = |expr: &ast::Expr| -> bool {
        let r = expr.syntax().text_range();
        let key = (u32::from(r.start()), u32::from(r.end()));
        expr_map
            .get(&key)
            .is_some_and(|info| info.width().is_unknown())
    };

    for node in body.syntax().descendants() {
        if let Some(member) = ast::StructMember::cast(node.clone()) {
            if let Some(width) = member.width()
                && width_is_non_trivial(&width, param_names)
            {
                return true;
            }
        } else if let Some(const_dec) = ast::ConstDec::cast(node.clone()) {
            if let Some(val) = const_dec.value()
                && expr_references_any(&val, param_names)
            {
                return true;
            }
        } else if let Some(inst) = ast::ModuleInst::cast(node.clone()) {
            // Parameter-dependent instance array dimensions require monomorphization.
            for arr in inst.array_sizes() {
                if let Some(expr) = arr.expr()
                    && expr_references_any(&expr, param_names)
                {
                    return true;
                }
            }
        } else if let Some(repeat) = ast::RepeatStat::cast(node.clone()) {
            let exprs: Vec<_> = repeat.expressions().collect();
            let start = usize::from(exprs.len() > 1);
            for expr in &exprs[start..] {
                if expr_references_any(expr, param_names) {
                    return true;
                }
            }
        } else if let Some(concat) = ast::ConcatExpr::cast(node.clone()) {
            // Concatenation `c{data, TAG}` observes exact operand bit-widths; parameter
            // expressions become 32-bit in generic SV, whereas known-width ports/sigs
            // keep their declared `[WIDTH-1:0]` vector width. Only reject elements whose
            // width is unknown AND is not a declared vector signal/slice.
            for elem in concat.elements() {
                if expr_has_unfixed_param_width(&elem, param_names, &decl_1d_widths, &expr_map) {
                    return true;
                }
            }
        } else if let Some(dup) = ast::DupExpr::cast(node.clone()) {
            // Parameter-dependent bit replication (`Nx{...}`) or replicating an unfixed
            // parameter value (`4x{TAG}`) requires monomorphization.
            if let Some(count) = dup.lhs()
                && expr_references_any(&count, param_names)
            {
                return true;
            }
            if let Some(rhs) = dup.rhs()
                && expr_has_unfixed_param_width(&rhs, param_names, &decl_1d_widths, &expr_map)
            {
                return true;
            }
        } else if let Some(array) = ast::ArrayExpr::cast(node.clone()) {
            // In generic mode, `Translator` cannot emit `$bits(...)` element-padding casts
            // on array literals (`[a, 2b10]`), so all elements must share one declared width.
            let elems: Vec<_> = array.elements().collect();
            if elems.iter().any(&expr_width_unknown) {
                let first_sym = elems
                    .first()
                    .and_then(|e| expr_1d_width_key(e, &decl_1d_widths));
                let all_same = first_sym.is_some()
                    && elems
                        .iter()
                        .all(|e| expr_1d_width_key(e, &decl_1d_widths) == first_sym);
                if !all_same {
                    return true;
                }
            }
        } else if let Some(ternary) = ast::TernaryExpr::cast(node.clone()) {
            // Signed ternary in `Translator` casts mismatched branches to the ternary's
            // Lucid width, which falls back to `$bits(...)` if width is unknown.
            if let (Some(t_expr), Some(e_expr)) = (ternary.then_expr(), ternary.else_expr())
                && expr_is_signed_simple(&t_expr, &decl_signed)
                && expr_is_signed_simple(&e_expr, &decl_signed)
                && (expr_width_unknown(&t_expr) || expr_width_unknown(&e_expr))
            {
                let t_sym = expr_1d_width_key(&t_expr, &decl_1d_widths);
                if t_sym.is_none() || t_sym != expr_1d_width_key(&e_expr, &decl_1d_widths) {
                    return true;
                }
            }
        } else if let Some(if_stat) = ast::IfStat::cast(node.clone()) {
            // Constant parameter-only `if (DIV > 0)` / `if (TOP != 0)` benefits from
            // monomorphization + dead-branch folding (whereas `if (addr == ID)` stays generic).
            if let Some(cond) = if_stat.condition()
                && expr_is_param_only(&cond, param_names)
            {
                return true;
            }
        } else if let Some(case_stat) = ast::CaseStat::cast(node.clone()) {
            if let Some(expr) = case_stat.expr()
                && expr_is_param_only(&expr, param_names)
            {
                return true;
            }
        } else if let Some(sel) = ast::BitSelection::cast(node.clone()) {
            if node_references_any(sel.syntax(), param_names)
                && !bit_selection_is_trivial(&sel, param_names, &decl_1d_widths)
            {
                return true;
            }
        } else if let Some(func) = ast::FunctionCall::cast(node.clone()) {
            for arg in func.args() {
                if expr_references_any(&arg, param_names) || expr_width_unknown(&arg) {
                    return true;
                }
            }
        } else if let Some(bin) = ast::BinExpr::cast(node.clone()) {
            if matches!(
                bin.op(),
                Some(
                    ast::BinOp::Add
                        | ast::BinOp::Subtract
                        | ast::BinOp::Multiply
                        | ast::BinOp::Divide
                        | ast::BinOp::ShiftLeft
                        | ast::BinOp::ShiftRight
                        | ast::BinOp::ShiftLeftArithmetic
                        | ast::BinOp::ShiftRightArithmetic
                )
            ) {
                // Expressions inside SignalWidth or a trivial BitSelection are rendered
                // via `WExpr` (not runtime width-cast arithmetic).
                if node.ancestors().any(|anc| {
                    ast::SignalWidth::cast(anc.clone()).is_some()
                        || ast::BitSelection::cast(anc).is_some_and(|sel| {
                            bit_selection_is_trivial(&sel, param_names, &decl_1d_widths)
                        })
                }) {
                    continue;
                }
                let r = bin.syntax().text_range();
                let key = (u32::from(r.start()), u32::from(r.end()));
                if !elided_expr_ranges.contains(&key)
                    && let Some(info) = expr_map.get(&key)
                    && info.width().is_unknown()
                {
                    return true;
                }
            }
        } else if let Some(prefix) = ast::PrefixExpr::cast(node.clone())
            && matches!(
                prefix.op(),
                Some(ast::PrefixOp::Invert | ast::PrefixOp::Negate | ast::PrefixOp::ReduceAnd)
            )
        {
            if node.ancestors().any(|anc| {
                ast::SignalWidth::cast(anc.clone()).is_some()
                    || ast::BitSelection::cast(anc).is_some_and(|sel| {
                        bit_selection_is_trivial(&sel, param_names, &decl_1d_widths)
                    })
            }) {
                continue;
            }
            if prefix.op() == Some(ast::PrefixOp::ReduceAnd)
                && prefix.expr().is_some_and(|op_expr| {
                    expr_has_unfixed_param_width(&op_expr, param_names, &decl_1d_widths, &expr_map)
                })
            {
                return true;
            }
            let r = prefix.syntax().text_range();
            let key = (u32::from(r.start()), u32::from(r.end()));
            if !elided_expr_ranges.contains(&key)
                && let Some(info) = expr_map.get(&key)
                && info.width().is_unknown()
            {
                return true;
            }
        }
    }

    false
}

/// True when `expr`'s SV bit-width in generic mode would expand a parameter to 32 bits
/// (e.g. `TAG` or `TAG | 1`), as opposed to a declared port/sig/dff vector (`data` of
/// width `[WIDTH]`) whose SV vector width already equals its Lucid width.
fn expr_has_unfixed_param_width(
    expr: &ast::Expr,
    param_names: &HashSet<String>,
    decl_1d_widths: &HashMap<String, (String, bool)>,
    expr_map: &HashMap<(u32, u32), &ExprInfo>,
) -> bool {
    let r = expr.syntax().text_range();
    let key = (u32::from(r.start()), u32::from(r.end()));
    let unknown = expr_map
        .get(&key)
        .is_some_and(|info| info.width().is_unknown())
        || expr_references_any(expr, param_names);
    if !unknown {
        return false;
    }
    expr_1d_width_key(expr, decl_1d_widths).is_none()
}

/// True iff `expr` is a simple non-negative scalar arithmetic expression made solely
/// of module parameters, integer literals, parentheses, and `+`/`-`/`*`/`/` (convertible
/// cleanly to SystemVerilog via `WExpr`).
fn is_simple_param_arith_expr(expr: &ast::Expr, param_names: &HashSet<String>) -> bool {
    for node in expr.syntax().descendants() {
        if ast::FunctionCall::cast(node.clone()).is_some()
            || ast::BitSelection::cast(node.clone()).is_some()
        {
            return false;
        }
        if let Some(prefix) = ast::PrefixExpr::cast(node.clone())
            && prefix.op() == Some(ast::PrefixOp::Negate)
        {
            return false;
        }
        if let Some(sig) = ast::Signal::cast(node) {
            let parts: Vec<_> = sig.names().map(|n| n.text()).collect();
            if !(parts.len() == 1 && param_names.contains(&parts[0])) {
                return false;
            }
        }
    }
    WExpr::from_expr(expr).is_some()
}

fn simple_1d_width_key(width: &ast::SignalWidth) -> Option<(String, bool)> {
    if width.struct_type().is_some() {
        return None;
    }
    let sizes: Vec<_> = width.array_sizes().collect();
    if sizes.is_empty() {
        return Some(("1".to_owned(), false));
    }
    if sizes.len() != 1 {
        return None;
    }
    let expr = sizes[0].expr()?;
    let wexpr = WExpr::from_expr(&expr)?;
    Some((normalize_width_key(&wexpr.to_sv(&HashMap::new())), true))
}

fn normalize_width_key(text: &str) -> String {
    let mut s = text.trim();
    while s.starts_with('(') && s.ends_with(')') {
        let inner = &s[1..s.len() - 1];
        let mut depth = 0i32;
        let mut balanced = true;
        for ch in inner.chars() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth < 0 {
                        balanced = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if balanced && depth == 0 {
            s = inner.trim();
        } else {
            break;
        }
    }
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn bit_selection_is_trivial(
    sel: &ast::BitSelection,
    param_names: &HashSet<String>,
    decl_1d_widths: &HashMap<String, (String, bool)>,
) -> bool {
    let Some(parent_sig) = sel.syntax().parent().and_then(ast::Signal::cast) else {
        return false;
    };
    // Only allow a single BitSelection on a packed 1-D vector signal/port/dff (not a 1-bit scalar).
    let sel_count = parent_sig
        .syntax()
        .children()
        .filter(|c| ast::BitSelection::cast(c.clone()).is_some())
        .count();
    if sel_count != 1 {
        return false;
    }
    let key = parent_sig
        .names()
        .map(|n| n.text())
        .collect::<Vec<_>>()
        .join(".");
    if !decl_1d_widths
        .get(&key)
        .is_some_and(|(_, has_width)| *has_width)
    {
        return false;
    }
    let children: Vec<_> = sel.syntax().children().collect();
    if children.len() != 1 {
        return false;
    }
    let child = &children[0];
    if let Some(index) = ast::ArrayIndex::cast(child.clone()) {
        return index
            .expr()
            .is_some_and(|e| is_simple_param_arith_expr(&e, param_names));
    }
    if let Some(const_sel) = ast::BitSelectorConst::cast(child.clone()) {
        let exprs: Vec<_> = const_sel.exprs().collect();
        return exprs.len() == 2
            && exprs
                .iter()
                .all(|e| is_simple_param_arith_expr(e, param_names));
    }
    if let Some(fix_sel) = ast::BitSelectorFixWidth::cast(child.clone()) {
        let exprs: Vec<_> = fix_sel.exprs().collect();
        return exprs.len() == 2
            && exprs
                .iter()
                .all(|e| is_simple_param_arith_expr(e, param_names));
    }
    false
}

fn expr_1d_width_key(
    expr: &ast::Expr,
    decl_1d_widths: &HashMap<String, (String, bool)>,
) -> Option<String> {
    match expr {
        ast::Expr::Group(g) => expr_1d_width_key(&g.expr()?, decl_1d_widths),
        ast::Expr::Signal(sig) if sig.bit_selection().is_none() => {
            let key = sig.names().map(|n| n.text()).collect::<Vec<_>>().join(".");
            decl_1d_widths.get(&key).map(|(sym, _)| sym.clone())
        }
        _ => None,
    }
}

fn expr_is_signed_simple(expr: &ast::Expr, decl_signed: &HashMap<String, bool>) -> bool {
    match expr {
        ast::Expr::Group(g) => g
            .expr()
            .is_some_and(|e| expr_is_signed_simple(&e, decl_signed)),
        ast::Expr::Signal(sig) if sig.bit_selection().is_none() => {
            let key = sig.names().map(|n| n.text()).collect::<Vec<_>>().join(".");
            decl_signed.get(&key).copied().unwrap_or(false)
        }
        ast::Expr::Prefix(p) => match p.op() {
            Some(ast::PrefixOp::Invert) => p
                .expr()
                .is_some_and(|e| expr_is_signed_simple(&e, decl_signed)),
            Some(ast::PrefixOp::Negate) => true,
            _ => false,
        },
        ast::Expr::Bin(b) => match b.op() {
            Some(
                ast::BinOp::Add
                | ast::BinOp::Subtract
                | ast::BinOp::Multiply
                | ast::BinOp::Divide
                | ast::BinOp::BitAnd
                | ast::BinOp::BitOr
                | ast::BinOp::BitXor,
            ) => {
                b.lhs()
                    .is_some_and(|e| expr_is_signed_simple(&e, decl_signed))
                    && b.rhs()
                        .is_some_and(|e| expr_is_signed_simple(&e, decl_signed))
            }
            Some(
                ast::BinOp::ShiftLeft
                | ast::BinOp::ShiftRight
                | ast::BinOp::ShiftLeftArithmetic
                | ast::BinOp::ShiftRightArithmetic,
            ) => b
                .lhs()
                .is_some_and(|e| expr_is_signed_simple(&e, decl_signed)),
            _ => false,
        },
        ast::Expr::Ternary(t) => {
            t.then_expr()
                .is_some_and(|e| expr_is_signed_simple(&e, decl_signed))
                && t.else_expr()
                    .is_some_and(|e| expr_is_signed_simple(&e, decl_signed))
        }
        _ => false,
    }
}

fn mark_elided_casts(
    expr: &ast::Expr,
    target_sym: &str,
    direct_assign: bool,
    decl_1d_widths: &HashMap<String, (String, bool)>,
    decl_signed: &HashMap<String, bool>,
    out: &mut HashSet<(u32, u32)>,
) {
    match expr {
        ast::Expr::Group(g) => {
            if let Some(inner) = g.expr() {
                mark_elided_casts(
                    &inner,
                    target_sym,
                    direct_assign,
                    decl_1d_widths,
                    decl_signed,
                    out,
                );
            }
        }
        ast::Expr::Prefix(p) if p.op() == Some(ast::PrefixOp::Invert) => {
            if let Some(operand) = p.expr()
                && expr_1d_width_key(&operand, decl_1d_widths).as_deref() == Some(target_sym)
            {
                let r = p.syntax().text_range();
                out.insert((u32::from(r.start()), u32::from(r.end())));
                mark_elided_casts(
                    &operand,
                    target_sym,
                    false,
                    decl_1d_widths,
                    decl_signed,
                    out,
                );
            }
        }
        ast::Expr::Bin(b) => {
            let (Some(op), Some(lhs), Some(rhs)) = (b.op(), b.lhs(), b.rhs()) else {
                return;
            };
            match op {
                ast::BinOp::Add | ast::BinOp::Subtract | ast::BinOp::Multiply => {
                    let matches_target = expr_1d_width_key(&lhs, decl_1d_widths).as_deref()
                        == Some(target_sym)
                        || expr_1d_width_key(&rhs, decl_1d_widths).as_deref() == Some(target_sym);
                    if matches_target {
                        let r = b.syntax().text_range();
                        out.insert((u32::from(r.start()), u32::from(r.end())));
                        let expr_s = expr_is_signed_simple(expr, decl_signed);
                        if expr_is_signed_simple(&lhs, decl_signed) == expr_s
                            && expr_is_signed_simple(&rhs, decl_signed) == expr_s
                        {
                            mark_elided_casts(
                                &lhs,
                                target_sym,
                                false,
                                decl_1d_widths,
                                decl_signed,
                                out,
                            );
                            mark_elided_casts(
                                &rhs,
                                target_sym,
                                false,
                                decl_1d_widths,
                                decl_signed,
                                out,
                            );
                        }
                    }
                }
                ast::BinOp::ShiftLeft | ast::BinOp::ShiftLeftArithmetic => {
                    if expr_1d_width_key(&lhs, decl_1d_widths).as_deref() == Some(target_sym) {
                        let r = b.syntax().text_range();
                        out.insert((u32::from(r.start()), u32::from(r.end())));
                    }
                }
                ast::BinOp::ShiftRight | ast::BinOp::ShiftRightArithmetic | ast::BinOp::Divide => {
                    if direct_assign
                        && expr_1d_width_key(&lhs, decl_1d_widths).as_deref() == Some(target_sym)
                    {
                        let r = b.syntax().text_range();
                        out.insert((u32::from(r.start()), u32::from(r.end())));
                    }
                }
                ast::BinOp::BitAnd | ast::BinOp::BitOr | ast::BinOp::BitXor => {
                    let expr_s = expr_is_signed_simple(expr, decl_signed);
                    if expr_is_signed_simple(&lhs, decl_signed) == expr_s
                        && expr_is_signed_simple(&rhs, decl_signed) == expr_s
                    {
                        mark_elided_casts(
                            &lhs,
                            target_sym,
                            false,
                            decl_1d_widths,
                            decl_signed,
                            out,
                        );
                        mark_elided_casts(
                            &rhs,
                            target_sym,
                            false,
                            decl_1d_widths,
                            decl_signed,
                            out,
                        );
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}

/// A width is trivial iff it does not reference any parameter, OR it is a simple
/// 1-D non-struct bit-vector `[expr]` where `expr` is simple scalar parameter arithmetic.
fn width_is_non_trivial(width: &ast::SignalWidth, param_names: &HashSet<String>) -> bool {
    if !node_references_any(width.syntax(), param_names) {
        return false;
    }
    if width.struct_type().is_some() {
        return true;
    }
    let sizes: Vec<_> = width.array_sizes().collect();
    if sizes.len() != 1 {
        return true;
    }
    let Some(expr) = sizes[0].expr() else {
        return true;
    };
    !is_simple_param_arith_expr(&expr, param_names)
}

fn collect_param_forwarded_children(
    ast_module: &ast::Module,
    param_names: &HashSet<String>,
) -> HashSet<String> {
    let mut children = HashSet::new();
    let Some(body) = ast_module.body() else {
        return children;
    };

    fn walk_assign_block(
        block: &ast::AssignBlock,
        param_names: &HashSet<String>,
        inherited_has_param: bool,
        out: &mut HashSet<String>,
    ) {
        let block_has_param = inherited_has_param
            || block.con_list().is_some_and(|list| {
                list.connections().any(|c| match c {
                    ast::Connection::Param(p) => {
                        p.value()
                            .is_none_or(|v| expr_references_any(&v, param_names))
                            || p.name().is_some_and(|n| param_names.contains(&n.text()))
                    }
                    ast::Connection::Sig(_) => false,
                })
            });
        for inst in block.module_instances() {
            if let Some(target) = inst.module_name().map(|n| n.text()) {
                let local_has_param = inst.inst_cons().is_some_and(|list| {
                    list.connections().any(|c| match c {
                        ast::Connection::Param(p) => {
                            p.value()
                                .is_none_or(|v| expr_references_any(&v, param_names))
                                || p.name().is_some_and(|n| param_names.contains(&n.text()))
                        }
                        ast::Connection::Sig(_) => false,
                    })
                });
                if block_has_param || local_has_param {
                    out.insert(target);
                }
            }
        }
        for nested in block.nested_blocks() {
            walk_assign_block(&nested, param_names, block_has_param, out);
        }
    }

    for stat in body.stats() {
        match stat {
            ast::Stat::ModuleInst(inst) => {
                if let Some(target) = inst.module_name().map(|n| n.text())
                    && inst.inst_cons().is_some_and(|list| {
                        list.connections().any(|c| match c {
                            ast::Connection::Param(p) => {
                                p.value()
                                    .is_none_or(|v| expr_references_any(&v, param_names))
                                    || p.name().is_some_and(|n| param_names.contains(&n.text()))
                            }
                            ast::Connection::Sig(_) => false,
                        })
                    })
                {
                    children.insert(target);
                }
            }
            ast::Stat::AssignBlock(block) => {
                walk_assign_block(&block, param_names, false, &mut children);
            }
            _ => {}
        }
    }
    children
}

fn expr_references_any(expr: &ast::Expr, names: &HashSet<String>) -> bool {
    node_references_any(expr.syntax(), names)
}

fn node_references_any(node: &lucid_syntax::SyntaxNode, names: &HashSet<String>) -> bool {
    node.descendants().filter_map(ast::Signal::cast).any(|sig| {
        sig.names().count() == 1 && sig.name().is_some_and(|n| names.contains(&n.text()))
    })
}

fn expr_has_function_call(expr: &ast::Expr) -> bool {
    expr.syntax()
        .descendants()
        .any(|n| ast::FunctionCall::cast(n).is_some())
}

/// True iff `expr` references at least one parameter and NO non-parameter local/port signals.
fn expr_is_param_only(expr: &ast::Expr, param_names: &HashSet<String>) -> bool {
    let mut saw_param = false;
    for sig in expr.syntax().descendants().filter_map(ast::Signal::cast) {
        let parts: Vec<_> = sig.names().map(|n| n.text()).collect();
        if parts.len() == 1 && param_names.contains(&parts[0]) {
            saw_param = true;
        } else {
            return false;
        }
    }
    saw_param
}

fn resolve_external_env<'db>(
    db: &'db dyn Db,
    project: Project,
    module_id: ModuleId<'db>,
    module_name: &str,
    overrides: &[(String, Value)],
    globals: &lucid_analysis::GlobalScope,
) -> (ParamEnv<'db>, Vec<(String, Value)>) {
    let sig = module_signature_with_sim(db, project, module_id, globals.simulation);
    let parsed = parse_file(db, module_id.file(db));
    let param_list = parsed.tree().items().find_map(|item| match item {
        ast::Item::Module(m) if m.name().is_some_and(|n| n.text() == module_name) => m.param_list(),
        ast::Item::HlsModule(m) if m.name().is_some_and(|n| n.text() == module_name) => {
            m.param_list()
        }
        _ => None,
    });

    let override_map: HashMap<&str, &Value> =
        overrides.iter().map(|(k, v)| (k.as_str(), v)).collect();
    let mut scope = Scope::new(globals.clone());
    let mut env_entries = Vec::with_capacity(sig.params.len());
    let mut values = Vec::with_capacity(sig.params.len());

    for param in &sig.params {
        let info = if let Some(&override_val) = override_map.get(param.name.as_str()) {
            ExprInfo::new(override_val.clone(), Constness::Constant)
        } else if let Some(default_expr) = param_list
            .as_ref()
            .and_then(|list| {
                list.params()
                    .find(|p| p.name().is_some_and(|n| n.text() == param.name))
            })
            .and_then(|p| p.default())
            .and_then(|d| d.expr())
        {
            let mut diags = Vec::new();
            let evaluated = evaluate(&default_expr, &scope, &mut diags);
            if evaluated.is_poisoned() {
                param
                    .default
                    .clone()
                    .unwrap_or_else(|| ExprInfo::undefined(Width::Unknown, Constness::Fixed))
            } else {
                evaluated
            }
        } else if let Some(default) = &param.default {
            default.clone()
        } else {
            ExprInfo::undefined(Width::Unknown, Constness::Fixed)
        };
        scope.add_param(param.name.clone(), info.clone());
        values.push((param.name.clone(), info.value.clone()));
        env_entries.push((param.name.clone(), info));
    }

    (ParamEnv::new(db, env_entries), values)
}

fn env_values(db: &dyn Db, env: ParamEnv<'_>) -> Vec<(String, Value)> {
    env_values_from_slice(env.values(db))
}

fn env_values_from_slice(entries: &[(String, ExprInfo)]) -> Vec<(String, Value)> {
    entries
        .iter()
        .map(|(k, v)| (k.clone(), v.value.clone()))
        .collect()
}

fn allocate_mono_name(
    base_sv: &str,
    param_values: &[(String, Value)],
    used_names: &mut HashSet<String>,
) -> String {
    let readable = build_readable_suffix(param_values);
    let candidate = match readable {
        Some(suffix) if base_sv.len() + 2 + suffix.len() <= 64 => {
            format!("{base_sv}__{suffix}")
        }
        _ => {
            let hash = hash_param_values(base_sv, param_values);
            format!("{base_sv}__m_{hash:08x}")
        }
    };
    if used_names.insert(candidate.clone()) {
        return candidate;
    }
    let mut counter = 1u32;
    loop {
        let disambiguated = format!("{candidate}_{counter}");
        if used_names.insert(disambiguated.clone()) {
            return disambiguated;
        }
        counter += 1;
    }
}

fn build_readable_suffix(param_values: &[(String, Value)]) -> Option<String> {
    if param_values.is_empty() {
        return None;
    }
    let mut parts = Vec::with_capacity(param_values.len());
    for (name, value) in param_values {
        let Value::Bits(bits) = value else {
            return None;
        };
        let int = bits.to_bigint(bits.signed)?;
        let val_str = if int < BigInt::from(0) {
            format!("n{}", -int)
        } else {
            int.to_string()
        };
        if val_str.len() > 16 {
            return None;
        }
        parts.push(format!("{name}_{val_str}"));
    }
    Some(parts.join("__"))
}

fn hash_param_values(base: &str, param_values: &[(String, Value)]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let feed = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    feed(&mut hash, base.as_bytes());
    for (k, v) in param_values {
        feed(&mut hash, b"|");
        feed(&mut hash, k.as_bytes());
        feed(&mut hash, b"=");
        feed(&mut hash, format!("{v:?}").as_bytes());
    }
    hash
}
