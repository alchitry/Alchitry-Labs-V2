use std::collections::{HashMap, HashSet};

use alchitry_diagnostics::FileId;
use lucid_analysis::{
    GlobalScope, ModuleId, ModuleRef, ParamEnv, Scope, SignalKind, check_module, default_env,
    eval::Evaluator,
    global_scope, module_interface, module_signature, module_types_in, parse_file, project_index,
    value::{Constness, ExprInfo, StructType, Value, Width},
};
use lucid_syntax::ast;
use sv_adapter::{
    SvBits, SvElaboratedChild, SvElaborationSession, SvProbeSite, SvSignalInfo, SvSource,
};
use text_size::TextRange;

use crate::{
    FileRole, Language, Workspace,
    workspace::{lucid_value_to_sv_literal, sv_bits_to_lucid_param},
};

const MAX_HIERARCHY_DEPTH: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum HierarchyModuleOrigin {
    Source,
    IpCore,
    Component,
    Primitive,
    Unresolved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HierarchyLocation {
    pub file: FileId,
    pub range: TextRange,
}

/// Probeable signal metadata resolved for one concrete module instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HierarchySignal {
    pub name: String,
    pub kind_label: &'static str,
    pub width_bits: Option<u32>,
    pub width_label: Option<String>,
    pub signed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HierarchyNode {
    pub instance_name: String,
    pub module_name: String,
    pub array_dims: Vec<String>,
    pub definition: Option<HierarchyLocation>,
    pub instantiation: Option<HierarchyLocation>,
    pub origin: HierarchyModuleOrigin,
    pub is_cycle: bool,
    pub is_generate_block: bool,
    pub children: Vec<HierarchyNode>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesignHierarchy {
    pub top_module: Option<String>,
    pub root: Option<HierarchyNode>,
    pub unreferenced: Vec<HierarchyNode>,
    /// Elaborated signal widths keyed by instance path relative to the top
    /// module (`""` for the top module itself, `"u_sub"` or `"arr[0]"` for
    /// child instances) -> local signal name (e.g. `"out"`, `"cnt.q"`) ->
    /// formatted resolved width (e.g. `"[8]"`, `"[4][8]"`, `"[4]<Packet>"`).
    pub resolved_signal_widths: HashMap<String, HashMap<String, String>>,
    /// Elaborated probeable signals per concrete instance path (covering both
    /// Lucid and SystemVerilog modules across arbitrary nesting).
    pub instance_signals: HashMap<String, Vec<HierarchySignal>>,
    /// Semantic SystemVerilog probe sites indexed by `FileId` (from `astli::sema::Sites`,
    /// excluding testbenches) for macro- and include-aware right-click probing.
    pub sv_probe_sites: HashMap<FileId, Vec<SvProbeSite>>,
}

impl DesignHierarchy {
    /// Looks up the elaborated width label for `signal_name` inside the
    /// instance at `instance_path` (`""` for the top module).
    pub fn resolved_signal_width(&self, instance_path: &str, signal_name: &str) -> Option<&str> {
        self.resolved_signal_widths
            .get(instance_path)
            .and_then(|signals| signals.get(signal_name))
            .map(String::as_str)
    }

    /// Returns all elaborated probeable signals for the concrete instance at `instance_path`.
    pub fn instance_signals(&self, instance_path: &str) -> Option<&[HierarchySignal]> {
        self.instance_signals.get(instance_path).map(Vec::as_slice)
    }

    /// Looks up full elaborated signal metadata for `signal_name` inside `instance_path`.
    pub fn signal_info(&self, instance_path: &str, signal_name: &str) -> Option<&HierarchySignal> {
        self.instance_signals
            .get(instance_path)?
            .iter()
            .find(|sig| sig.name == signal_name)
    }
}

#[derive(Clone, Debug)]
struct InstanceEdge {
    module_name: String,
    instance_name: String,
    array_dims: Vec<String>,
    location: HierarchyLocation,
}

#[derive(Clone, Debug)]
struct ModuleDef {
    name: String,
    definition: HierarchyLocation,
    origin: HierarchyModuleOrigin,
    instances: Vec<InstanceEdge>,
}

fn origin_for_role(role: FileRole) -> HierarchyModuleOrigin {
    match role {
        FileRole::Source => HierarchyModuleOrigin::Source,
        FileRole::IpStub | FileRole::IpCore => HierarchyModuleOrigin::IpCore,
        FileRole::Library | FileRole::Extern => HierarchyModuleOrigin::Component,
        FileRole::Primitive => HierarchyModuleOrigin::Primitive,
        FileRole::Test => HierarchyModuleOrigin::Source,
    }
}

fn collect_lucid_assign_block_instances(
    block: &ast::AssignBlock,
    file: FileId,
    out: &mut Vec<InstanceEdge>,
) {
    for child in block.syntax().children() {
        if let Some(inst) = ast::ModuleInst::cast(child.clone()) {
            push_lucid_instance(&inst, file, out);
        } else if let Some(nested) = ast::AssignBlock::cast(child) {
            collect_lucid_assign_block_instances(&nested, file, out);
        }
    }
}

fn push_lucid_instance(inst: &ast::ModuleInst, file: FileId, out: &mut Vec<InstanceEdge>) {
    let Some(module_name) = inst.module_name() else {
        return;
    };
    let module_text = module_name.text();
    if module_text.is_empty() {
        return;
    }
    let (instance_name, range) = match inst.name() {
        Some(name) if !name.text().is_empty() => (name.text(), name.syntax().text_range()),
        _ => (module_text.clone(), module_name.syntax().text_range()),
    };
    let array_dims = inst
        .array_sizes()
        .filter_map(|size| {
            let expr = size.expr()?.syntax().text().to_string();
            let trimmed = expr.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        })
        .collect();
    out.push(InstanceEdge {
        module_name: module_text,
        instance_name,
        array_dims,
        location: HierarchyLocation { file, range },
    });
}

fn collect_lucid_module_instances(module: &ast::Module, file: FileId) -> Vec<InstanceEdge> {
    let mut out = Vec::new();
    let Some(body) = module.body() else {
        return out;
    };
    for stat in body.stats() {
        match stat {
            ast::Stat::ModuleInst(inst) => push_lucid_instance(&inst, file, &mut out),
            ast::Stat::AssignBlock(block) => {
                collect_lucid_assign_block_instances(&block, file, &mut out)
            }
            _ => {}
        }
    }
    out
}

impl Workspace {
    /// Computes the module instantiation hierarchy starting from the project's
    /// configured top module, recursively resolving Lucid, SystemVerilog,
    /// component library, IP stub, and known primitive modules.
    pub fn design_hierarchy(&self) -> DesignHierarchy {
        let mut defs: HashMap<String, ModuleDef> = HashMap::new();
        let mut primitive_files: HashSet<FileId> = HashSet::new();

        for file in self.files.values() {
            if file.role == FileRole::Primitive {
                primitive_files.insert(file.id);
                continue;
            }
            if file.role == FileRole::Test {
                continue;
            }
            let origin = origin_for_role(file.role);
            match file.language {
                Language::Lucid => {
                    let parsed = parse_file(&self.db, file.source);
                    for item in parsed.tree().items() {
                        match item {
                            ast::Item::Module(module) => {
                                let Some(name_node) = module.name() else {
                                    continue;
                                };
                                let name = name_node.text();
                                if name.is_empty() {
                                    continue;
                                }
                                let def = ModuleDef {
                                    name,
                                    definition: HierarchyLocation {
                                        file: file.id,
                                        range: name_node.syntax().text_range(),
                                    },
                                    origin,
                                    instances: collect_lucid_module_instances(&module, file.id),
                                };
                                insert_module_def(&mut defs, def);
                            }
                            ast::Item::HlsModule(module) => {
                                let Some(name_node) = module.name() else {
                                    continue;
                                };
                                let name = name_node.text();
                                if name.is_empty() {
                                    continue;
                                }
                                let mut instances = Vec::new();
                                if let Some(body) = module.body() {
                                    for inst in body
                                        .syntax()
                                        .descendants()
                                        .filter_map(ast::ModuleInst::cast)
                                    {
                                        push_lucid_instance(&inst, file.id, &mut instances);
                                    }
                                }
                                let def = ModuleDef {
                                    name,
                                    definition: HierarchyLocation {
                                        file: file.id,
                                        range: name_node.syntax().text_range(),
                                    },
                                    origin,
                                    instances,
                                };
                                insert_module_def(&mut defs, def);
                            }
                            ast::Item::Global(_) => {}
                        }
                    }
                }
                Language::SystemVerilog => {
                    for summary in sv_adapter::extract_module_summaries(&file.path, &file.text) {
                        let instances = summary
                            .instances
                            .into_iter()
                            .map(|inst| InstanceEdge {
                                module_name: inst.module_name,
                                instance_name: inst.instance_name,
                                array_dims: inst.array_dims,
                                location: HierarchyLocation {
                                    file: file.id,
                                    range: inst.range,
                                },
                            })
                            .collect();
                        let def = ModuleDef {
                            name: summary.name,
                            definition: HierarchyLocation {
                                file: file.id,
                                range: summary.name_range,
                            },
                            origin,
                            instances,
                        };
                        insert_module_def(&mut defs, def);
                    }
                }
                Language::SystemVerilogHeader
                | Language::Python
                | Language::Acf
                | Language::NativeConstraint(_)
                | Language::Alp
                | Language::Xci => {}
            }
        }

        let primitive_names: HashSet<&str> = self
            .cached_sv_analysis
            .modules
            .iter()
            .filter(|module| primitive_files.contains(&module.file))
            .map(|module| module.name.as_str())
            .collect();

        let top_module = self.effective_top().map(str::to_owned);
        let mut reachable = HashSet::new();
        let root = top_module.as_deref().map(|top| {
            let mut ancestors = Vec::new();
            build_node(
                top,
                top,
                Vec::new(),
                None,
                &defs,
                &primitive_names,
                &mut ancestors,
                &mut reachable,
                0,
            )
        });

        let unreferenced_names: HashSet<&str> = defs
            .keys()
            .filter(|name| !reachable.contains(name.as_str()))
            .map(String::as_str)
            .collect();
        let instantiated_by_unreferenced: HashSet<&str> = unreferenced_names
            .iter()
            .filter_map(|name| defs.get(*name))
            .flat_map(|def| def.instances.iter().map(|edge| edge.module_name.as_str()))
            .collect();

        let mut unreferenced_candidates: Vec<&ModuleDef> = unreferenced_names
            .iter()
            .filter_map(|name| defs.get(*name))
            .collect();
        unreferenced_candidates.sort_by(|left, right| {
            left.origin
                .cmp(&right.origin)
                .then_with(|| left.name.cmp(&right.name))
        });

        let mut unreferenced = Vec::new();
        let mut covered = HashSet::new();

        // First add unreferenced modules that are not instantiated by any other unreferenced module.
        for def in &unreferenced_candidates {
            if instantiated_by_unreferenced.contains(def.name.as_str()) {
                continue;
            }
            let mut ancestors = Vec::new();
            unreferenced.push(build_node(
                &def.name,
                &def.name,
                Vec::new(),
                None,
                &defs,
                &primitive_names,
                &mut ancestors,
                &mut covered,
                0,
            ));
        }
        // Then add any remaining unreferenced modules (e.g. mutually recursive unreferenced cycles).
        for def in &unreferenced_candidates {
            if covered.contains(def.name.as_str()) {
                continue;
            }
            let mut ancestors = Vec::new();
            unreferenced.push(build_node(
                &def.name,
                &def.name,
                Vec::new(),
                None,
                &defs,
                &primitive_names,
                &mut ancestors,
                &mut covered,
                0,
            ));
        }

        DesignHierarchy {
            top_module,
            root,
            unreferenced,
            resolved_signal_widths: HashMap::new(),
            instance_signals: HashMap::new(),
            sv_probe_sites: HashMap::new(),
        }
    }

    /// Computes [`Self::design_hierarchy`] enriched with fully elaborated signal
    /// lists and bit widths for every reachable Lucid and SystemVerilog module
    /// instance in its instantiated parameter context across arbitrary
    /// `SV <-> Lucid` nesting.
    pub fn design_hierarchy_with_resolved_widths(&mut self) -> DesignHierarchy {
        self.refresh_sv_analysis();
        let externals = self.sync_external_modules();
        self.sync_lucid_project_inputs(externals);

        let mut hierarchy = self.design_hierarchy();

        // Populate macro/include-aware semantic SV probe sites (excluding testbenches).
        let test_files: HashSet<FileId> = self
            .files
            .values()
            .filter(|f| f.role == FileRole::Test)
            .map(|f| f.id)
            .collect();
        for site in &self.cached_sv_analysis.probe_sites {
            if !test_files.contains(&site.file) {
                hierarchy
                    .sv_probe_sites
                    .entry(site.file)
                    .or_default()
                    .push(site.clone());
            }
        }

        let Some(root_node) = hierarchy.root.as_mut() else {
            return hierarchy;
        };

        // Build reusable `astli` elaboration session over non-test SV sources + headers + Lucid stubs.
        let sv_sources: Vec<SvSource> = self
            .files
            .values()
            .filter(|f| {
                f.language == Language::SystemVerilog
                    && !matches!(f.role, FileRole::Test | FileRole::Primitive)
            })
            .map(|f| SvSource {
                file: f.id,
                path: f.path.clone(),
                text: f.text.clone(),
            })
            .collect();
        let sv_headers: Vec<SvSource> = self
            .files
            .values()
            .filter(|f| f.language == Language::SystemVerilogHeader && f.role != FileRole::Test)
            .map(|f| SvSource {
                file: f.id,
                path: f.path.clone(),
                text: f.text.clone(),
            })
            .collect();
        let lucid_stubs = self.lucid_stub_specs();
        let extra_globals = self.synthetic_lucid_globals_source();
        let include_dirs = self.resolved_sv_include_dirs();
        let sv_session = SvElaborationSession::new_with_config(
            &sv_sources,
            &sv_headers,
            &lucid_stubs,
            &self.sv_defines,
            &include_dirs,
            extra_globals.as_slice(),
        );

        let file_roles: HashMap<FileId, FileRole> =
            self.files.values().map(|f| (f.id, f.role)).collect();
        let primitive_names: HashSet<String> = self
            .files
            .values()
            .filter(|f| f.role == FileRole::Primitive)
            .map(|f| f.id)
            .collect::<HashSet<_>>()
            .into_iter()
            .flat_map(|pid| {
                self.cached_sv_analysis
                    .modules
                    .iter()
                    .filter(move |m| m.file == pid)
                    .map(|m| m.name.clone())
            })
            .collect();

        let index = project_index(&self.db, self.project);
        let globals = index
            .globals
            .first()
            .map(|(_, global)| global_scope(&self.db, self.project, *global).clone())
            .unwrap_or_default();

        let mut elab_ctx = UnifiedElabCtx {
            db: &self.db,
            project: self.project,
            sv_session: sv_session.as_ref(),
            globals: &globals,
            file_roles: &file_roles,
            primitive_names: &primitive_names,
            resolved_signal_widths: &mut hierarchy.resolved_signal_widths,
            instance_signals: &mut hierarchy.instance_signals,
        };

        let top_name = root_node.module_name.clone();
        let mut stack = vec![top_name.clone()];
        match index.module(&top_name) {
            Some(ModuleRef::Lucid(module_id)) => {
                let env = *default_env(&self.db, self.project, module_id);
                elab_ctx.elaborate_lucid_node(root_node, module_id, env, "", &mut stack, 0);
            }
            _ => {
                // SV top module (or external): elaborate directly via `astli` and recurse into SV & Lucid children.
                if let Some(session) = sv_session.as_ref()
                    && let Some(sv_mod) = session.elaborate_module(&top_name, &[])
                {
                    elab_ctx.apply_sv_module(
                        root_node,
                        &sv_mod.signals,
                        &sv_mod.children,
                        "",
                        &mut stack,
                        0,
                    );
                } else if let Some(ModuleRef::External(ext)) = index.module(&top_name) {
                    let interface = ext.interface(&self.db);
                    let env_vals: Vec<(String, ExprInfo)> = interface
                        .params
                        .iter()
                        .map(|p| {
                            (
                                p.name.clone(),
                                p.default
                                    .clone()
                                    .map(|v| ExprInfo::new(v, Constness::Constant))
                                    .unwrap_or_else(|| {
                                        ExprInfo::undefined(Width::Unknown, Constness::Fixed)
                                    }),
                            )
                        })
                        .collect();
                    elab_ctx.record_external_port_widths(interface, &env_vals, "");
                }
            }
        }

        hierarchy
    }
}

struct UnifiedElabCtx<'a, 'db> {
    db: &'db dyn lucid_analysis::Db,
    project: lucid_analysis::Project,
    sv_session: Option<&'a SvElaborationSession>,
    globals: &'a GlobalScope,
    file_roles: &'a HashMap<FileId, FileRole>,
    primitive_names: &'a HashSet<String>,
    resolved_signal_widths: &'a mut HashMap<String, HashMap<String, String>>,
    instance_signals: &'a mut HashMap<String, Vec<HierarchySignal>>,
}

impl<'db> UnifiedElabCtx<'_, 'db> {
    fn elaborate_lucid_node(
        &mut self,
        h_node: &mut HierarchyNode,
        module_id: ModuleId<'db>,
        env: ParamEnv<'db>,
        prefix: &str,
        stack: &mut Vec<String>,
        depth: usize,
    ) {
        if h_node.is_cycle || depth >= MAX_HIERARCHY_DEPTH {
            return;
        }

        let mut widths = HashMap::new();
        let mut sigs = Vec::new();
        let is_extern = self
            .project
            .extern_files(self.db)
            .contains(&module_id.file(self.db));

        if is_extern {
            let interface =
                module_interface(self.db, self.project, ModuleRef::Lucid(module_id), env);
            for port in &interface.ports {
                let formatted = format_resolved_width(&port.width, &[], &self.globals.structs);
                let bits = width_bit_count(&port.width, &[], &self.globals.structs);
                if let Some(ref f) = formatted {
                    widths.insert(port.name.clone(), f.clone());
                }
                sigs.push(HierarchySignal {
                    name: port.name.clone(),
                    kind_label: match port.direction {
                        lucid_analysis::Direction::Input => "in",
                        lucid_analysis::Direction::Output => "out",
                        lucid_analysis::Direction::InOut => "inout",
                    },
                    width_bits: bits,
                    width_label: if bits == Some(1) { None } else { formatted },
                    signed: port.signed,
                });
            }
            if !widths.is_empty() {
                self.resolved_signal_widths
                    .insert(prefix.to_owned(), widths);
            }
            if !sigs.is_empty() {
                self.instance_signals.insert(prefix.to_owned(), sigs);
            }
            return;
        }

        let types = module_types_in(self.db, self.project, module_id, env);
        for decl in &types.declarations {
            let kind_label = match decl.kind {
                SignalKind::Input => "in",
                SignalKind::Output => "out",
                SignalKind::InOut => "inout",
                SignalKind::Sig => "sig",
                SignalKind::DffQ => "dff",
                _ => continue,
            };
            let formatted =
                format_resolved_width(&decl.width, &types.structs, &self.globals.structs);
            let bits = width_bit_count(&decl.width, &types.structs, &self.globals.structs);
            if let Some(ref f) = formatted {
                widths.insert(decl.name.clone(), f.clone());
            }
            sigs.push(HierarchySignal {
                name: decl.name.clone(),
                kind_label,
                width_bits: bits,
                width_label: if bits == Some(1) { None } else { formatted },
                signed: decl.signed,
            });
        }
        if !widths.is_empty() {
            self.resolved_signal_widths
                .insert(prefix.to_owned(), widths);
        }
        if !sigs.is_empty() {
            self.instance_signals.insert(prefix.to_owned(), sigs);
        }

        let facts = check_module(self.db, self.project, module_id, env);
        let index = project_index(self.db, self.project);

        for h_child in &mut h_node.children {
            if h_child.is_cycle {
                continue;
            }
            let seg = if h_child.array_dims.is_empty() {
                h_child.instance_name.clone()
            } else {
                format!("{}[0]", h_child.instance_name)
            };
            let next_prefix = join_prefix(prefix, &seg);

            let inst_fact = facts
                .instances
                .iter()
                .find(|inst| inst.instance_name == h_child.instance_name);
            let Some(inst_fact) = inst_fact else {
                continue;
            };
            let child_values: Vec<(String, ExprInfo)> = if !inst_fact.instance_params.is_empty() {
                inst_fact.instance_params[0].clone()
            } else {
                inst_fact.params.clone()
            };

            match index.module(&h_child.module_name) {
                Some(ModuleRef::Lucid(child_mod_id)) => {
                    if stack.contains(&h_child.module_name) {
                        continue;
                    }
                    let child_env = ParamEnv::new(self.db, child_values);
                    stack.push(h_child.module_name.clone());
                    self.elaborate_lucid_node(
                        h_child,
                        child_mod_id,
                        child_env,
                        &next_prefix,
                        stack,
                        depth + 1,
                    );
                    stack.pop();
                }
                Some(ModuleRef::External(ext)) => {
                    let overrides: Vec<(String, String)> = child_values
                        .iter()
                        .filter_map(|(k, info)| {
                            if !info.constness.is_known() {
                                return None;
                            }
                            let lit = lucid_value_to_sv_literal(&info.value)?;
                            Some((k.clone(), lit))
                        })
                        .collect();
                    if let Some(session) = self.sv_session
                        && let Some(sv_mod) =
                            session.elaborate_module(&h_child.module_name, &overrides)
                    {
                        if stack.contains(&h_child.module_name) {
                            continue;
                        }
                        if h_child.definition.is_none()
                            && let Some(file) = sv_mod.definition_file
                        {
                            h_child.definition = Some(HierarchyLocation {
                                file,
                                range: sv_mod.definition_range,
                            });
                            if let Some(&role) = self.file_roles.get(&file) {
                                h_child.origin = origin_for_role(role);
                            }
                        }
                        stack.push(h_child.module_name.clone());
                        self.apply_sv_module(
                            h_child,
                            &sv_mod.signals,
                            &sv_mod.children,
                            &next_prefix,
                            stack,
                            depth + 1,
                        );
                        stack.pop();
                    } else {
                        let interface = ext.interface(self.db);
                        self.record_external_port_widths(interface, &child_values, &next_prefix);
                    }
                }
                None => {}
            }
        }
    }

    fn apply_sv_module(
        &mut self,
        h_node: &mut HierarchyNode,
        signals: &[SvSignalInfo],
        sv_children: &[SvElaboratedChild],
        prefix: &str,
        stack: &mut Vec<String>,
        depth: usize,
    ) {
        self.record_sv_signals(signals, prefix);
        h_node.children = self.build_sv_children(sv_children, prefix, stack, depth);
    }

    fn record_sv_signals(&mut self, signals: &[SvSignalInfo], prefix: &str) {
        let mut widths = HashMap::new();
        let mut out_sigs = Vec::with_capacity(signals.len());
        for sig in signals {
            let resolved_str = if let Some(lbl) = &sig.width_label {
                Some(lbl.clone())
            } else {
                sig.width_bits.map(|b| format!("[{b}]"))
            };
            if let Some(r) = resolved_str {
                widths.insert(sig.name.clone(), r);
            }
            out_sigs.push(HierarchySignal {
                name: sig.name.clone(),
                kind_label: sig.kind.label(),
                width_bits: sig.width_bits,
                width_label: sig.width_label.clone(),
                signed: sig.signed,
            });
        }
        if !widths.is_empty() {
            self.resolved_signal_widths
                .insert(prefix.to_owned(), widths);
        }
        if !out_sigs.is_empty() {
            self.instance_signals.insert(prefix.to_owned(), out_sigs);
        }
    }

    fn build_sv_children(
        &mut self,
        sv_children: &[SvElaboratedChild],
        prefix: &str,
        stack: &mut Vec<String>,
        depth: usize,
    ) -> Vec<HierarchyNode> {
        if depth >= MAX_HIERARCHY_DEPTH {
            return Vec::new();
        }
        let index = project_index(self.db, self.project);
        let mut out = Vec::new();

        for child in sv_children {
            match child {
                SvElaboratedChild::GenerateBlock { label, children } => {
                    let next_prefix = join_prefix(prefix, label);
                    let nested = self.build_sv_children(children, &next_prefix, stack, depth + 1);
                    if !nested.is_empty() {
                        out.push(HierarchyNode {
                            instance_name: label.clone(),
                            module_name: String::new(),
                            array_dims: Vec::new(),
                            definition: None,
                            instantiation: None,
                            origin: HierarchyModuleOrigin::Source,
                            is_cycle: false,
                            is_generate_block: true,
                            children: nested,
                        });
                    }
                }
                SvElaboratedChild::Instance {
                    instance_name,
                    module_name,
                    dims,
                    instantiation_file,
                    instantiation_range,
                    definition_file,
                    definition_range,
                    signals,
                    children,
                    lucid_params,
                    is_lucid_stub,
                } => {
                    let array_dims: Vec<String> = dims
                        .as_deref()
                        .unwrap_or(&[])
                        .iter()
                        .map(|(l, r)| format!("{l}:{r}"))
                        .collect();
                    let seg = if array_dims.is_empty() {
                        instance_name.clone()
                    } else {
                        format!("{instance_name}[0]")
                    };
                    let next_prefix = join_prefix(prefix, &seg);
                    let instantiation = instantiation_file.map(|file| HierarchyLocation {
                        file,
                        range: *instantiation_range,
                    });

                    if *is_lucid_stub
                        && let Some(ModuleRef::Lucid(child_mod_id)) = index.module(module_name)
                    {
                        let file_id = child_mod_id.file(self.db).id(self.db);
                        let origin = self
                            .file_roles
                            .get(&file_id)
                            .copied()
                            .map(origin_for_role)
                            .unwrap_or(HierarchyModuleOrigin::Source);
                        let is_cycle = stack.contains(module_name);
                        let def_range = lucid_module_name_range(self.db, child_mod_id, module_name)
                            .unwrap_or_else(|| TextRange::empty(0.into()));
                        let parsed_children = if is_cycle {
                            Vec::new()
                        } else {
                            self.syntactic_lucid_children(child_mod_id, module_name)
                        };
                        let mut node = HierarchyNode {
                            instance_name: instance_name.clone(),
                            module_name: module_name.clone(),
                            array_dims,
                            definition: Some(HierarchyLocation {
                                file: file_id,
                                range: def_range,
                            }),
                            instantiation,
                            origin,
                            is_cycle,
                            is_generate_block: false,
                            children: parsed_children,
                        };
                        if !is_cycle {
                            let env = resolve_lucid_env_from_sv(
                                self.db,
                                self.project,
                                child_mod_id,
                                module_name,
                                lucid_params,
                                self.globals,
                            );
                            stack.push(module_name.clone());
                            self.elaborate_lucid_node(
                                &mut node,
                                child_mod_id,
                                env,
                                &next_prefix,
                                stack,
                                depth + 1,
                            );
                            stack.pop();
                        }
                        out.push(node);
                    } else {
                        let definition = definition_file.map(|file| HierarchyLocation {
                            file,
                            range: *definition_range,
                        });
                        let origin = if let Some(file) = definition_file {
                            self.file_roles
                                .get(file)
                                .copied()
                                .map(origin_for_role)
                                .unwrap_or(HierarchyModuleOrigin::Source)
                        } else if self.primitive_names.contains(module_name) {
                            HierarchyModuleOrigin::Primitive
                        } else {
                            HierarchyModuleOrigin::Unresolved
                        };
                        let is_cycle = definition.is_some() && stack.contains(module_name);
                        let mut node = HierarchyNode {
                            instance_name: instance_name.clone(),
                            module_name: module_name.clone(),
                            array_dims,
                            definition,
                            instantiation,
                            origin,
                            is_cycle,
                            is_generate_block: false,
                            children: Vec::new(),
                        };
                        if !is_cycle && definition.is_some() {
                            stack.push(module_name.clone());
                            self.apply_sv_module(
                                &mut node,
                                signals,
                                children,
                                &next_prefix,
                                stack,
                                depth + 1,
                            );
                            stack.pop();
                        }
                        out.push(node);
                    }
                }
            }
        }

        out
    }

    fn syntactic_lucid_children(
        &self,
        module_id: ModuleId<'db>,
        module_name: &str,
    ) -> Vec<HierarchyNode> {
        let source = module_id.file(self.db);
        let file_id = source.id(self.db);
        let parsed = parse_file(self.db, source);
        let mut edges = Vec::new();
        for item in parsed.tree().items() {
            match item {
                ast::Item::Module(m) if m.name().is_some_and(|n| n.text() == module_name) => {
                    edges = collect_lucid_module_instances(&m, file_id);
                    break;
                }
                ast::Item::HlsModule(m) if m.name().is_some_and(|n| n.text() == module_name) => {
                    if let Some(body) = m.body() {
                        for inst in body
                            .syntax()
                            .descendants()
                            .filter_map(ast::ModuleInst::cast)
                        {
                            push_lucid_instance(&inst, file_id, &mut edges);
                        }
                    }
                    break;
                }
                _ => {}
            }
        }

        let index = project_index(self.db, self.project);
        edges
            .into_iter()
            .map(|edge| {
                let (definition, origin) = match index.module(&edge.module_name) {
                    Some(ModuleRef::Lucid(cid)) => {
                        let cfile = cid.file(self.db).id(self.db);
                        let crange = lucid_module_name_range(self.db, cid, &edge.module_name)
                            .unwrap_or_else(|| TextRange::empty(0.into()));
                        let origin = self
                            .file_roles
                            .get(&cfile)
                            .copied()
                            .map(origin_for_role)
                            .unwrap_or(HierarchyModuleOrigin::Source);
                        (
                            Some(HierarchyLocation {
                                file: cfile,
                                range: crange,
                            }),
                            origin,
                        )
                    }
                    Some(ModuleRef::External(_)) => {
                        let origin = if self.primitive_names.contains(&edge.module_name) {
                            HierarchyModuleOrigin::Primitive
                        } else {
                            HierarchyModuleOrigin::Source
                        };
                        (None, origin)
                    }
                    None => (None, HierarchyModuleOrigin::Unresolved),
                };
                HierarchyNode {
                    instance_name: edge.instance_name,
                    module_name: edge.module_name,
                    array_dims: edge.array_dims,
                    definition,
                    instantiation: Some(edge.location),
                    origin,
                    is_cycle: false,
                    is_generate_block: false,
                    children: Vec::new(),
                }
            })
            .collect()
    }

    fn record_external_port_widths(
        &mut self,
        interface: &lucid_analysis::ModuleInterface,
        env_values: &[(String, ExprInfo)],
        prefix: &str,
    ) {
        let mut widths = HashMap::new();
        for port in &interface.ports {
            let resolved = if let Some(sv_dims) = &port.sv_dims {
                format_resolved_sv_dims(sv_dims, env_values)
                    .or_else(|| format_resolved_width(&port.width, &[], &self.globals.structs))
            } else {
                format_resolved_width(&port.width, &[], &self.globals.structs)
            };
            if let Some(formatted) = resolved {
                widths.insert(port.name.clone(), formatted);
            }
        }
        if !widths.is_empty() {
            self.resolved_signal_widths
                .insert(prefix.to_owned(), widths);
        }
    }
}

fn join_prefix(prefix: &str, seg: &str) -> String {
    if prefix.is_empty() {
        seg.to_owned()
    } else {
        format!("{prefix}.{seg}")
    }
}

fn lucid_module_name_range(
    db: &dyn lucid_analysis::Db,
    module_id: ModuleId<'_>,
    module_name: &str,
) -> Option<TextRange> {
    let parsed = parse_file(db, module_id.file(db));
    parsed.tree().items().find_map(|item| match item {
        ast::Item::Module(m) if m.name().is_some_and(|n| n.text() == module_name) => {
            m.name().map(|n| n.syntax().text_range())
        }
        ast::Item::HlsModule(m) if m.name().is_some_and(|n| n.text() == module_name) => {
            m.name().map(|n| n.syntax().text_range())
        }
        _ => None,
    })
}

fn resolve_lucid_env_from_sv<'db>(
    db: &'db dyn lucid_analysis::Db,
    project: lucid_analysis::Project,
    module_id: ModuleId<'db>,
    module_name: &str,
    sv_overrides: &[(String, SvBits)],
    globals: &GlobalScope,
) -> ParamEnv<'db> {
    if sv_overrides.is_empty() {
        return *default_env(db, project, module_id);
    }
    let sig = module_signature(db, project, module_id);
    let parsed = parse_file(db, module_id.file(db));
    let param_list = parsed.tree().items().find_map(|item| match item {
        ast::Item::Module(m) if m.name().is_some_and(|n| n.text() == module_name) => m.param_list(),
        ast::Item::HlsModule(m) if m.name().is_some_and(|n| n.text() == module_name) => {
            m.param_list()
        }
        _ => None,
    });
    let override_map: HashMap<&str, Value> = sv_overrides
        .iter()
        .map(|(k, bits)| (k.as_str(), sv_bits_to_lucid_param(bits)))
        .collect();
    let mut scope = Scope::new(globals.clone());
    let mut env_entries = Vec::with_capacity(sig.params.len());
    let ast_params: Vec<_> = param_list
        .map(|list| list.params().collect())
        .unwrap_or_default();

    for (idx, param) in sig.params.iter().enumerate() {
        let info = if let Some(val) = override_map.get(param.name.as_str()) {
            ExprInfo::new(val.clone(), Constness::Constant)
        } else if let Some(default_expr) = ast_params
            .get(idx)
            .and_then(|p| p.default())
            .and_then(|d| d.expr())
        {
            let mut diags = Vec::new();
            let mut eval = Evaluator::new(&scope, &mut diags);
            eval.evaluate(&default_expr)
        } else if let Some(default_info) = &param.default {
            default_info.clone()
        } else {
            ExprInfo::undefined(Width::Unknown, Constness::Fixed)
        };
        scope.add_param(param.name.clone(), info.clone());
        env_entries.push((param.name.clone(), info));
    }
    ParamEnv::new(db, env_entries)
}

fn width_bit_count(
    width: &Width,
    local_structs: &[StructType],
    global_structs: &[StructType],
) -> Option<u32> {
    match width {
        Width::Bits(bits) => (*bits > 0).then_some(*bits),
        Width::Array(size, element) => {
            let elem_bits = width_bit_count(element, local_structs, global_structs)?;
            size.checked_mul(elem_bits)
        }
        Width::Struct(id) => {
            let st = local_structs
                .iter()
                .chain(global_structs.iter())
                .find(|s| s.id == *id)?;
            let mut total = 0u32;
            for member in &st.members {
                let mb = width_bit_count(&member.width, local_structs, global_structs)?;
                total = total.checked_add(mb)?;
            }
            (total > 0).then_some(total)
        }
        Width::UnknownBits | Width::UnknownArray(_) | Width::Unknown => None,
    }
}

fn format_resolved_width(
    width: &Width,
    local_structs: &[StructType],
    global_structs: &[StructType],
) -> Option<String> {
    let mut out = String::new();
    let mut current = width;
    loop {
        match current {
            Width::Bits(bits) => {
                out.push_str(&format!("[{bits}]"));
                return Some(out);
            }
            Width::Array(size, element) => {
                out.push_str(&format!("[{size}]"));
                current = element;
            }
            Width::Struct(id) => {
                let st = local_structs
                    .iter()
                    .chain(global_structs.iter())
                    .find(|s| s.id == *id)?;
                out.push_str(&format!("<{}>", st.name));
                return Some(out);
            }
            Width::UnknownBits | Width::UnknownArray(_) | Width::Unknown => return None,
        }
    }
}

fn format_resolved_sv_dims(dims: &[String], env: &[(String, ExprInfo)]) -> Option<String> {
    if dims.is_empty() {
        return None;
    }
    let mut out = String::new();
    for dim_expr in dims {
        let size = evaluate_sv_dim_expr(dim_expr, env)?;
        out.push_str(&format!("[{size}]"));
    }
    Some(out)
}

fn evaluate_sv_dim_expr(expr_text: &str, env: &[(String, ExprInfo)]) -> Option<u32> {
    let wrapped = format!("module eval () {{\n    const X = {expr_text}\n}}\n");
    let parsed = lucid_syntax::parse(&wrapped);
    if !parsed.errors().is_empty() {
        return None;
    }
    let expr = parsed
        .tree()
        .items()
        .find_map(|item| match item {
            ast::Item::Module(module) => module.body(),
            _ => None,
        })
        .and_then(|body| {
            body.stats().find_map(|stat| match stat {
                ast::Stat::Const(c) => c.value(),
                _ => None,
            })
        })?;
    let mut scope = Scope::new(GlobalScope::default());
    for (name, info) in env {
        scope.add_param(name.clone(), info.clone());
    }
    let mut diagnostics = Vec::new();
    let mut evaluator = Evaluator::new(&scope, &mut diagnostics);
    let info = evaluator.evaluate(&expr);
    if !info.constness.is_known() {
        return None;
    }
    u32::try_from(info.value.integer()?)
        .ok()
        .filter(|&size| size > 0)
}

fn insert_module_def(defs: &mut HashMap<String, ModuleDef>, def: ModuleDef) {
    match defs.get(&def.name) {
        Some(existing) if existing.origin <= def.origin => {}
        _ => {
            defs.insert(def.name.clone(), def);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_node(
    instance_name: &str,
    module_name: &str,
    array_dims: Vec<String>,
    instantiation: Option<HierarchyLocation>,
    defs: &HashMap<String, ModuleDef>,
    primitive_names: &HashSet<&str>,
    ancestors: &mut Vec<String>,
    visited: &mut HashSet<String>,
    depth: usize,
) -> HierarchyNode {
    if let Some(def) = defs.get(module_name) {
        visited.insert(def.name.clone());
        if depth >= MAX_HIERARCHY_DEPTH || ancestors.iter().any(|item| item == module_name) {
            return HierarchyNode {
                instance_name: instance_name.to_owned(),
                module_name: module_name.to_owned(),
                array_dims,
                definition: Some(def.definition),
                instantiation,
                origin: def.origin,
                is_cycle: true,
                is_generate_block: false,
                children: Vec::new(),
            };
        }
        ancestors.push(def.name.clone());
        let children = def
            .instances
            .iter()
            .map(|edge| {
                build_node(
                    &edge.instance_name,
                    &edge.module_name,
                    edge.array_dims.clone(),
                    Some(edge.location),
                    defs,
                    primitive_names,
                    ancestors,
                    visited,
                    depth + 1,
                )
            })
            .collect();
        ancestors.pop();
        HierarchyNode {
            instance_name: instance_name.to_owned(),
            module_name: def.name.clone(),
            array_dims,
            definition: Some(def.definition),
            instantiation,
            origin: def.origin,
            is_cycle: false,
            is_generate_block: false,
            children,
        }
    } else if primitive_names.contains(module_name) {
        HierarchyNode {
            instance_name: instance_name.to_owned(),
            module_name: module_name.to_owned(),
            array_dims,
            definition: None,
            instantiation,
            origin: HierarchyModuleOrigin::Primitive,
            is_cycle: false,
            is_generate_block: false,
            children: Vec::new(),
        }
    } else {
        HierarchyNode {
            instance_name: instance_name.to_owned(),
            module_name: module_name.to_owned(),
            array_dims,
            definition: None,
            instantiation,
            origin: HierarchyModuleOrigin::Unresolved,
            is_cycle: false,
            is_generate_block: false,
            children: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::HierarchyModuleOrigin;
    use crate::{FileRole, Workspace};

    #[test]
    fn extracts_lucid_sv_component_arrayed_and_unresolved_hierarchy() {
        let mut ws = Workspace::new_empty();
        let top_file = ws
            .upsert_file(
                "source/top.luc",
                r#"
module top (
    input clk,
    input rst_n,
    output led[8]
) {
    sig rst
    .clk(clk) {
        reset_conditioner reset_cond
        .rst(rst) {
            counter ctr[2]
            sv_alu u_alu
            missing_core u_missing
        }
    }
    always {
        reset_cond.in = ~rst_n
        rst = reset_cond.out
        led = 0
    }
}
"#,
                FileRole::Source,
            )
            .unwrap();
        let comp_file = ws
            .upsert_file(
                "alchitry-component:/Conditioning/reset_conditioner.luc",
                "module reset_conditioner (input clk, input in, output out) { always { out = in } }\n",
                FileRole::Library,
            )
            .unwrap();
        let counter_file = ws
            .upsert_file(
                "source/counter.luc",
                "module counter (input clk, input rst) { always {} }\n",
                FileRole::Source,
            )
            .unwrap();
        let sv_file = ws
            .upsert_file(
                "source/sv_alu.sv",
                r#"
module sv_alu (input logic clk, input logic rst);
    leaf_mod u_leaf (.clk(clk));
endmodule
"#,
                FileRole::Source,
            )
            .unwrap();
        let leaf_file = ws
            .upsert_file(
                "source/leaf_mod.luc",
                "module leaf_mod (input clk) { always {} }\n",
                FileRole::Source,
            )
            .unwrap();
        let unused_file = ws
            .upsert_file(
                "source/unused.luc",
                "module unused () { always {} }\n",
                FileRole::Source,
            )
            .unwrap();
        let _tb_file = ws
            .upsert_file(
                "tests/top_tb.sv",
                "module top_tb; top dut(); endmodule\n",
                FileRole::Test,
            )
            .unwrap();

        ws.set_top(Some("top".to_owned()));
        let hierarchy = ws.design_hierarchy();

        assert_eq!(hierarchy.top_module.as_deref(), Some("top"));
        let root = hierarchy.root.expect("root node");
        assert_eq!(root.module_name, "top");
        assert_eq!(root.definition.unwrap().file, top_file);
        assert_eq!(root.children.len(), 4);

        let reset_node = &root.children[0];
        assert_eq!(reset_node.instance_name, "reset_cond");
        assert_eq!(reset_node.module_name, "reset_conditioner");
        assert_eq!(reset_node.origin, HierarchyModuleOrigin::Component);
        assert_eq!(reset_node.definition.unwrap().file, comp_file);
        assert_eq!(reset_node.instantiation.unwrap().file, top_file);

        let ctr_node = &root.children[1];
        assert_eq!(ctr_node.instance_name, "ctr");
        assert_eq!(ctr_node.module_name, "counter");
        assert_eq!(ctr_node.array_dims, vec!["2"]);
        assert_eq!(ctr_node.definition.unwrap().file, counter_file);

        let alu_node = &root.children[2];
        assert_eq!(alu_node.instance_name, "u_alu");
        assert_eq!(alu_node.module_name, "sv_alu");
        assert_eq!(alu_node.definition.unwrap().file, sv_file);
        assert_eq!(alu_node.children.len(), 1);
        assert_eq!(alu_node.children[0].instance_name, "u_leaf");
        assert_eq!(alu_node.children[0].module_name, "leaf_mod");
        assert_eq!(alu_node.children[0].definition.unwrap().file, leaf_file);

        let missing_node = &root.children[3];
        assert_eq!(missing_node.instance_name, "u_missing");
        assert_eq!(missing_node.module_name, "missing_core");
        assert_eq!(missing_node.origin, HierarchyModuleOrigin::Unresolved);
        assert!(missing_node.definition.is_none());
        assert_eq!(missing_node.instantiation.unwrap().file, top_file);

        assert_eq!(hierarchy.unreferenced.len(), 1);
        assert_eq!(hierarchy.unreferenced[0].module_name, "unused");
        assert_eq!(
            hierarchy.unreferenced[0].definition.unwrap().file,
            unused_file
        );
    }

    #[test]
    fn handles_cycles_and_multiple_instances_of_same_module_safely() {
        let mut ws = Workspace::new_empty();
        ws.upsert_file(
            "source/a.luc",
            r#"
module a () {
    b b1
    b b2
    always {}
}
"#,
            FileRole::Source,
        )
        .unwrap();
        ws.upsert_file(
            "source/b.luc",
            r#"
module b () {
    a back_ref
    c leaf
    always {}
}
"#,
            FileRole::Source,
        )
        .unwrap();
        ws.upsert_file(
            "source/c.luc",
            "module c () { always {} }\n",
            FileRole::Source,
        )
        .unwrap();
        ws.set_top(Some("a".to_owned()));

        let hierarchy = ws.design_hierarchy();
        let root = hierarchy.root.expect("root");
        assert_eq!(root.children.len(), 2);

        // Both b1 and b2 expand fully (not falsely marked as cycles)
        for inst in &root.children {
            assert_eq!(inst.module_name, "b");
            assert!(!inst.is_cycle);
            assert_eq!(inst.children.len(), 2);
            assert_eq!(inst.children[0].instance_name, "back_ref");
            assert!(inst.children[0].is_cycle);
            assert!(inst.children[0].children.is_empty());
            assert_eq!(inst.children[1].instance_name, "leaf");
            assert!(!inst.children[1].is_cycle);
        }
        assert!(hierarchy.unreferenced.is_empty());
    }

    #[test]
    fn resolves_parameterized_signal_widths_per_instance() {
        let mut ws = Workspace::new_empty();
        ws.upsert_file(
            "source/child.luc",
            r#"
module child #(
    OUT_SIZE = 4 : OUT_SIZE > 0,
    ROWS = 2 : ROWS > 0
)(
    input clk,
    output out[OUT_SIZE]
) {
    .clk(clk) {
        dff cnt[OUT_SIZE]
    }
    sig mat[ROWS][OUT_SIZE]
    always {
        cnt.d = cnt.q + 1
        mat = ROWS x {{cnt.q}}
        out = cnt.q
    }
}
"#,
            FileRole::Source,
        )
        .unwrap();
        ws.upsert_file(
            "source/sv_buf.sv",
            r#"
module sv_buf #(
    parameter WIDTH = 8
)(
    input logic clk,
    input logic [WIDTH-1:0] din,
    output logic [WIDTH-1:0] dout
);
    always_ff @(posedge clk) dout <= din;
endmodule
"#,
            FileRole::Source,
        )
        .unwrap();
        ws.upsert_file(
            "source/top.luc",
            r#"
module top (
    input clk,
    output led[8]
) {
    const BASE_W = 8
    sig wide[BASE_W + 4]
    .clk(clk) {
        dff log_cnt[$clog2(16)]
        child c8(#OUT_SIZE(8))
        child c16(#OUT_SIZE(16))
        child c1(#OUT_SIZE(1))
        child uarr[2](#OUT_SIZE(6))
        child arr[2](#OUT_SIZE({4, 12}))
        sv_buf u_sv(#WIDTH(12))
    }
    always {
        wide = 0
        log_cnt.d = log_cnt.q + 1
        u_sv.din = wide
        led = c8.out ^ c16.out[7:0] ^ {7b0, c1.out[0]} ^ {2b0, uarr.out[0]} ^ {4b0, arr.out[0]} ^ u_sv.dout[7:0]
    }
}
"#,
            FileRole::Source,
        )
        .unwrap();
        ws.set_top(Some("top".to_owned()));

        let hierarchy = ws.design_hierarchy_with_resolved_widths();
        assert_eq!(hierarchy.resolved_signal_width("", "clk"), Some("[1]"));
        assert_eq!(hierarchy.resolved_signal_width("", "led"), Some("[8]"));
        assert_eq!(hierarchy.resolved_signal_width("", "wide"), Some("[12]"));
        assert_eq!(
            hierarchy.resolved_signal_width("", "log_cnt.q"),
            Some("[4]")
        );

        assert_eq!(hierarchy.resolved_signal_width("c8", "out"), Some("[8]"));
        assert_eq!(hierarchy.resolved_signal_width("c8", "cnt.q"), Some("[8]"));
        assert_eq!(hierarchy.resolved_signal_width("c8", "mat"), Some("[2][8]"));

        assert_eq!(hierarchy.resolved_signal_width("c16", "out"), Some("[16]"));
        assert_eq!(
            hierarchy.resolved_signal_width("c16", "cnt.q"),
            Some("[16]")
        );
        assert_eq!(
            hierarchy.resolved_signal_width("c16", "mat"),
            Some("[2][16]")
        );

        assert_eq!(hierarchy.resolved_signal_width("c1", "out"), Some("[1]"));
        assert_eq!(
            hierarchy.resolved_signal_width("uarr[0]", "out"),
            Some("[6]")
        );
        // Lucid array literals are MSB-first, so `{4, 12}` gives index 0 = 12.
        assert_eq!(
            hierarchy.resolved_signal_width("arr[0]", "out"),
            Some("[12]")
        );

        assert_eq!(hierarchy.resolved_signal_width("u_sv", "clk"), Some("[1]"));
        assert_eq!(hierarchy.resolved_signal_width("u_sv", "din"), Some("[12]"));
        assert_eq!(
            hierarchy.resolved_signal_width("u_sv", "dout"),
            Some("[12]")
        );
    }

    #[test]
    fn resolves_arbitrary_four_level_sv_lucid_sv_lucid_signals_and_generate_blocks() {
        let mut ws = Workspace::new_empty();
        ws.upsert_file(
            "source/lucid_leaf.luc",
            r#"
module lucid_leaf #(
    SIZE = 4 : SIZE > 0
)(
    input clk,
    output out[SIZE]
) {
    .clk(clk) {
        dff cnt[SIZE]
    }
    always {
        cnt.d = cnt.q + 1
        out = cnt.q
    }
}
"#,
            FileRole::Source,
        )
        .unwrap();
        let sv_mid_file = ws
            .upsert_file(
                "source/sv_mid.sv",
                r#"
module sv_mid #(
    parameter int W = 8
)(
    input logic clk,
    output logic [W-1:0] y
);
    logic [W-1:0] mid_acc;
    lucid_leaf #(.SIZE(W)) u_leaf (.clk(clk), .out(mid_acc));
    assign y = mid_acc;
endmodule
"#,
                FileRole::Source,
            )
            .unwrap();
        ws.upsert_file(
            "source/lucid_outer.luc",
            r#"
module lucid_outer #(
    WIDTH = 6 : WIDTH > 0
)(
    input clk,
    output z[WIDTH]
) {
    sv_mid u_sv_mid(#W(WIDTH), .clk(clk))
    always {
        z = u_sv_mid.y
    }
}
"#,
            FileRole::Source,
        )
        .unwrap();
        ws.upsert_file(
            "source/sv_top.sv",
            r#"
module sv_top (
    input logic clk,
    output logic [9:0] led
);
    localparam int USE_WIDE = 1;
    logic [9:0] top_bus;
    generate
        if (USE_WIDE) begin : g_wide
            lucid_outer #(.WIDTH(10)) u_outer (.clk(clk), .z(top_bus));
        end
    endgenerate
    assign led = top_bus;
endmodule
"#,
            FileRole::Source,
        )
        .unwrap();
        ws.set_top(Some("sv_top".to_owned()));

        let hierarchy = ws.design_hierarchy_with_resolved_widths();
        let root = hierarchy.root.as_ref().expect("root");
        assert_eq!(root.module_name, "sv_top");
        assert_eq!(
            hierarchy
                .signal_info("", "top_bus")
                .and_then(|s| s.width_bits),
            Some(10)
        );

        // Generate block preserved as explicit node in hierarchy
        assert_eq!(root.children.len(), 1);
        let gen_node = &root.children[0];
        assert!(gen_node.is_generate_block);
        assert_eq!(gen_node.instance_name, "g_wide");

        // SV -> Lucid -> SV -> Lucid all resolved with WIDTH=10!
        let outer = &gen_node.children[0];
        assert_eq!(outer.instance_name, "u_outer");
        assert_eq!(
            hierarchy
                .signal_info("g_wide.u_outer", "z")
                .and_then(|s| s.width_bits),
            Some(10)
        );

        let sv_mid = &outer.children[0];
        assert_eq!(sv_mid.instance_name, "u_sv_mid");
        assert_eq!(sv_mid.definition.map(|d| d.file), Some(sv_mid_file));
        assert_eq!(
            hierarchy
                .signal_info("g_wide.u_outer.u_sv_mid", "mid_acc")
                .and_then(|s| s.width_bits),
            Some(10)
        );

        assert_eq!(
            hierarchy
                .signal_info("g_wide.u_outer.u_sv_mid.u_leaf", "cnt.q")
                .and_then(|s| s.width_bits),
            Some(10)
        );
    }
}
