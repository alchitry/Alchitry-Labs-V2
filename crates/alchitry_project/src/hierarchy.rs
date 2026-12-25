use std::collections::{HashMap, HashSet};

use alchitry_diagnostics::FileId;
use lucid_analysis::parse_file;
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
        }
    }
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
}
