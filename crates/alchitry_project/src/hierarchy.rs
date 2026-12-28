use std::collections::{HashMap, HashSet};

use alchitry_diagnostics::FileId;
use lucid_analysis::{
    GlobalScope, InstanceNode, ModuleRef, Scope, SignalKind, elaborate,
    eval::Evaluator,
    global_scope, module_interface, module_types_in, parse_file, project_index,
    value::{ExprInfo, StructType, Width},
};
use lucid_syntax::ast;
use text_size::TextRange;

use crate::{FileRole, Language, Workspace};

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HierarchyNode {
    pub instance_name: String,
    pub module_name: String,
    pub array_dims: Vec<String>,
    pub definition: Option<HierarchyLocation>,
    pub instantiation: Option<HierarchyLocation>,
    pub origin: HierarchyModuleOrigin,
    pub is_cycle: bool,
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
        }
    }

    /// Computes [`Self::design_hierarchy`] enriched with fully elaborated signal
    /// widths for each reachable module instance in its instantiated parameter
    /// context (e.g. `out[OUT_SIZE]` resolves to `[8]` when `#OUT_SIZE(8)`).
    pub fn design_hierarchy_with_resolved_widths(&mut self) -> DesignHierarchy {
        self.refresh_sv_analysis();
        let externals = self.sync_external_modules();
        self.sync_lucid_project_inputs(externals);

        let mut hierarchy = self.design_hierarchy();
        let Some(root_node) = hierarchy.root.as_ref() else {
            return hierarchy;
        };
        let Some(elab) = elaborate(&self.db, self.project) else {
            return hierarchy;
        };
        let index = project_index(&self.db, self.project);
        let global_structs: Vec<StructType> = index
            .globals
            .first()
            .map(|(_, global)| {
                global_scope(&self.db, self.project, *global)
                    .structs
                    .clone()
            })
            .unwrap_or_default();

        collect_resolved_signal_widths(
            &self.db,
            self.project,
            root_node,
            &elab.root,
            "",
            &global_structs,
            &mut hierarchy.resolved_signal_widths,
        );
        hierarchy
    }
}

fn collect_resolved_signal_widths<'db>(
    db: &'db dyn lucid_analysis::Db,
    project: lucid_analysis::Project,
    h_node: &HierarchyNode,
    elab_node: &InstanceNode<'db>,
    prefix: &str,
    global_structs: &[StructType],
    out: &mut HashMap<String, HashMap<String, String>>,
) {
    if h_node.is_cycle {
        return;
    }

    let mut widths = HashMap::new();
    match elab_node.module {
        ModuleRef::Lucid(module_id) => {
            if project.extern_files(db).contains(&module_id.file(db)) {
                let interface =
                    module_interface(db, project, ModuleRef::Lucid(module_id), elab_node.env);
                for port in &interface.ports {
                    if let Some(formatted) = format_resolved_width(&port.width, &[], global_structs)
                    {
                        widths.insert(port.name.clone(), formatted);
                    }
                }
            } else {
                let types = module_types_in(db, project, module_id, elab_node.env);
                for decl in &types.declarations {
                    if !matches!(
                        decl.kind,
                        SignalKind::Input
                            | SignalKind::Output
                            | SignalKind::InOut
                            | SignalKind::Sig
                            | SignalKind::DffQ
                    ) {
                        continue;
                    }
                    if let Some(formatted) =
                        format_resolved_width(&decl.width, &types.structs, global_structs)
                    {
                        widths.insert(decl.name.clone(), formatted);
                    }
                }
            }
        }
        ModuleRef::External(external) => {
            let interface = external.interface(db);
            let env_values = elab_node.env.values(db);
            for port in &interface.ports {
                let resolved = if let Some(sv_dims) = &port.sv_dims {
                    format_resolved_sv_dims(sv_dims, env_values)
                        .or_else(|| format_resolved_width(&port.width, &[], global_structs))
                } else {
                    format_resolved_width(&port.width, &[], global_structs)
                };
                if let Some(formatted) = resolved {
                    widths.insert(port.name.clone(), formatted);
                }
            }
        }
    }

    if !widths.is_empty() {
        out.insert(prefix.to_owned(), widths);
    }

    for h_child in &h_node.children {
        let seg = if h_child.array_dims.is_empty() {
            h_child.instance_name.clone()
        } else {
            format!("{}[0]", h_child.instance_name)
        };
        let next_prefix = if prefix.is_empty() {
            seg.clone()
        } else {
            format!("{prefix}.{seg}")
        };
        let elab_child = elab_node
            .children
            .iter()
            .find(|child| last_path_segment(&child.path) == seg)
            .or_else(|| {
                (!h_child.array_dims.is_empty()).then(|| {
                    elab_node
                        .children
                        .iter()
                        .find(|child| last_path_segment(&child.path) == h_child.instance_name)
                })?
            });
        if let Some(elab_child) = elab_child {
            collect_resolved_signal_widths(
                db,
                project,
                h_child,
                elab_child,
                &next_prefix,
                global_structs,
                out,
            );
        }
    }
}

fn last_path_segment(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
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
}
