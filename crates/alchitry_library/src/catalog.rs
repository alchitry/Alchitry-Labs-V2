use std::collections::{BTreeSet, HashMap, HashSet};

use lucid_syntax::{SyntaxKind, ast};

use crate::{Component, ComponentLibrary, ComponentOrigin};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryComponent {
    pub component: Component,
    pub categories: Vec<String>,
    pub file: String,
    pub dependencies: Vec<String>,
}

impl LibraryComponent {
    pub fn is_user(&self) -> bool {
        matches!(self.component.origin, ComponentOrigin::Directory(_))
    }
}

impl ComponentLibrary {
    pub fn catalog(&self) -> Vec<LibraryComponent> {
        let mut seen_files = HashSet::new();
        let mut components = Vec::new();
        let mut files = Vec::new();
        for component in self.list() {
            let file = component_relative_path(&component);
            if seen_files.insert(file.clone()) {
                files.push(file);
                components.push(component);
            }
        }
        let mut declarations = HashMap::new();
        let mut header_paths: HashMap<String, usize> = HashMap::new();
        let mut header_basenames: HashMap<String, Option<usize>> = HashMap::new();
        let mut uses = Vec::with_capacity(components.len());
        let mut includes = Vec::with_capacity(components.len());

        for (index, component) in components.iter().enumerate() {
            let file = &files[index];
            if std::path::Path::new(file)
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("svh") || ext.eq_ignore_ascii_case("vh")
                })
            {
                header_paths.entry(file.clone()).or_insert(index);
                if let Some(base) = std::path::Path::new(file)
                    .file_name()
                    .and_then(|name| name.to_str())
                {
                    header_basenames
                        .entry(base.to_owned())
                        .and_modify(|slot| *slot = None)
                        .or_insert(Some(index));
                }
            }
            let (names, component_uses, component_includes) = component_names_and_uses(component);
            for name in names {
                declarations.entry(name).or_insert(index);
            }
            uses.push(component_uses);
            includes.push(component_includes);
        }

        let direct_dependencies = uses
            .into_iter()
            .zip(includes)
            .enumerate()
            .map(|(index, (component_uses, component_includes))| {
                let mut deps = component_uses
                    .into_iter()
                    .filter_map(|name| declarations.get(&name).copied())
                    .filter(|dependency| *dependency != index)
                    .collect::<BTreeSet<_>>();
                let parent_dir = files[index].rsplit_once('/').map(|(parent, _)| parent);
                for include_path in component_includes {
                    let normalized = include_path.replace('\\', "/");
                    let resolved = parent_dir
                        .and_then(|parent| {
                            normalize_relative_catalog_path(&format!("{parent}/{normalized}"))
                        })
                        .and_then(|relative| header_paths.get(&relative).copied())
                        .or_else(|| {
                            normalize_relative_catalog_path(&normalized)
                                .and_then(|root_rel| header_paths.get(&root_rel).copied())
                        })
                        .or_else(|| {
                            let base = std::path::Path::new(&normalized)
                                .file_name()
                                .and_then(|n| n.to_str())?;
                            header_basenames.get(base).copied().flatten()
                        });
                    if let Some(dep) = resolved
                        && dep != index
                    {
                        deps.insert(dep);
                    }
                }
                deps
            })
            .collect::<Vec<_>>();

        components
            .into_iter()
            .enumerate()
            .map(|(index, component)| {
                let mut dependencies = BTreeSet::new();
                let mut pending = direct_dependencies[index]
                    .iter()
                    .copied()
                    .collect::<Vec<_>>();
                while let Some(dependency) = pending.pop() {
                    if dependency == index || !dependencies.insert(dependency) {
                        continue;
                    }
                    pending.extend(direct_dependencies[dependency].iter().copied());
                }

                let file = files[index].clone();
                LibraryComponent {
                    component,
                    categories: file
                        .rsplit_once('/')
                        .map(|(categories, _)| categories.split('/').map(str::to_owned).collect())
                        .unwrap_or_default(),
                    file,
                    dependencies: dependencies
                        .into_iter()
                        .map(|dependency| files[dependency].clone())
                        .collect(),
                }
            })
            .collect()
    }
}

fn component_relative_path(component: &Component) -> String {
    let path = match &component.origin {
        ComponentOrigin::Builtin => component
            .path
            .strip_prefix("alchitry-component:/")
            .unwrap_or(&component.path)
            .to_owned(),
        ComponentOrigin::Directory(directory) => std::path::Path::new(&component.path)
            .strip_prefix(directory)
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|_| component.path.clone()),
    };
    path.replace('\\', "/")
}

fn component_names_and_uses(
    component: &Component,
) -> (Vec<String>, HashSet<String>, HashSet<String>) {
    let extension = std::path::Path::new(&component.path)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("luc") => {
            let (decls, uses) = lucid_names_and_uses(&component.text);
            (decls, uses, HashSet::new())
        }
        Some("v" | "sv" | "svh" | "vh") => verilog_names_and_uses(&component.text),
        _ => (Vec::new(), HashSet::new(), HashSet::new()),
    }
}

fn lucid_names_and_uses(text: &str) -> (Vec<String>, HashSet<String>) {
    let parsed = lucid_syntax::parse(text);
    let tree = parsed.tree();
    let mut declarations = Vec::new();
    let mut uses = HashSet::new();

    for item in tree.items() {
        match item {
            ast::Item::Global(global) => {
                if let Some(name) = global.name() {
                    declarations.push(name.text());
                }
            }
            ast::Item::Module(module) => {
                if let Some(name) = module.name() {
                    declarations.push(name.text());
                }
                for instance in module
                    .syntax()
                    .descendants()
                    .filter_map(ast::ModuleInst::cast)
                {
                    if let Some(name) = instance.module_name() {
                        uses.insert(name.text());
                    }
                }
            }
            ast::Item::HlsModule(module) => {
                if let Some(name) = module.name() {
                    declarations.push(name.text());
                }
                for instance in module
                    .syntax()
                    .descendants()
                    .filter_map(ast::ModuleInst::cast)
                {
                    if let Some(name) = instance.module_name() {
                        uses.insert(name.text());
                    }
                }
            }
        }
    }

    for (_, text) in tree
        .syntax()
        .descendants()
        .flat_map(|node| {
            ast::support::tokens(&node)
                .map(|token| (token.kind(), token.text().to_owned()))
                .collect::<Vec<_>>()
        })
        .filter(|(kind, _)| *kind == SyntaxKind::SPACE_ID)
    {
        uses.insert(text);
    }
    (declarations, uses)
}

fn verilog_names_and_uses(text: &str) -> (Vec<String>, HashSet<String>, HashSet<String>) {
    let deps = sv_adapter::extract_sv_component_deps(text);
    (deps.declarations, deps.uses, deps.includes)
}

fn normalize_relative_catalog_path(raw: &str) -> Option<String> {
    let mut parts = Vec::new();
    for segment in raw.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::{ComponentLibrary, ComponentSource};

    use super::verilog_names_and_uses;

    #[test]
    fn verilog_use_scan_includes_external_modules_and_skips_comments_and_strings() {
        let text = r#"
            module wrapper;
                child_instance child_i();
                parameterized #(.WIDTH(8)) parameterized_i();
                // comment_fake comment_instance();
                /* block_fake block_instance(); */
                initial $display("string_fake string_instance");
            endmodule
        "#;
        let (declarations, uses, includes) = verilog_names_and_uses(text);

        assert_eq!(declarations, ["wrapper"]);
        assert!(uses.contains("child_instance"));
        assert!(uses.contains("parameterized"));
        assert!(!uses.contains("comment_fake"));
        assert!(!uses.contains("block_fake"));
        assert!(!uses.contains("string_fake"));
        assert!(includes.is_empty());
    }

    #[test]
    fn verilog_use_scan_tracks_packages_interfaces_imports_includes_and_escaped_strings() {
        let text = r#"
            `include "defs.svh"
            package my_pkg;
                import base_pkg::*;
                typedef logic [7:0] byte_t;
            endpackage

            interface my_if;
                logic valid;
            endinterface

            module top_mod (
                input logic clk,
                my_if bus
            );
                logic [7:0] local_var;
                initial $display("escaped \" quote fake_mod fake_inst()");
                helper_mod helper_inst(.clk(clk));
            endmodule
        "#;
        let (declarations, uses, includes) = verilog_names_and_uses(text);

        assert_eq!(declarations, ["my_pkg", "my_if", "top_mod"]);
        assert!(uses.contains("base_pkg"));
        assert!(uses.contains("my_if"));
        assert!(uses.contains("helper_mod"));
        assert!(!uses.contains("local_var"));
        assert!(!uses.contains("fake_mod"));
        assert!(includes.contains("defs.svh"));
    }

    #[test]
    fn catalog_resolves_transitive_sv_package_interface_and_header_dependencies() {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "alchitry-sv-catalog-test-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("Bus")).unwrap();

        fs::write(root.join("Bus/bus_defs.svh"), "`define BUS_WIDTH 8\n").unwrap();
        fs::write(
            root.join("Bus/bus_pkg.sv"),
            "`include \"bus_defs.svh\"\npackage bus_pkg;\n  typedef logic [`BUS_WIDTH-1:0] word_t;\nendpackage\n",
        )
        .unwrap();
        fs::write(
            root.join("Bus/bus_if.sv"),
            "interface bus_if;\n  import bus_pkg::*;\n  word_t data;\n  modport m (output data);\nendinterface\n",
        )
        .unwrap();
        fs::write(
            root.join("Bus/bus_master.sv"),
            "module bus_master (input logic clk, bus_if.m bus);\n  assign bus.data = 8'h00;\nendmodule\n",
        )
        .unwrap();

        let library =
            ComponentLibrary::from_sources(vec![ComponentSource::Directory(root.clone())]);
        let catalog = library.catalog();
        let master = catalog
            .iter()
            .find(|entry| entry.file == "Bus/bus_master.sv")
            .expect("bus_master component");
        assert!(master.dependencies.contains(&"Bus/bus_if.sv".to_owned()));
        assert!(master.dependencies.contains(&"Bus/bus_pkg.sv".to_owned()));
        assert!(master.dependencies.contains(&"Bus/bus_defs.svh".to_owned()));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn catalog_resolves_sibling_headers_when_basenames_collide_and_handles_backslashes() {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "alchitry-sv-catalog-sibling-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("Alpha")).unwrap();
        fs::create_dir_all(root.join("Beta")).unwrap();

        fs::write(root.join("Alpha/defs.svh"), "`define A 1\n").unwrap();
        fs::write(
            root.join("Alpha/alpha_mod.sv"),
            "`include \".\\defs.svh\"\nmodule alpha_mod(input logic clk);\nendmodule\n",
        )
        .unwrap();
        fs::write(root.join("Beta/defs.svh"), "`define B 2\n").unwrap();
        fs::write(
            root.join("Beta/beta_mod.sv"),
            "`include \"defs.svh\"\nmodule beta_mod(input logic clk);\nendmodule\n",
        )
        .unwrap();

        let library =
            ComponentLibrary::from_sources(vec![ComponentSource::Directory(root.clone())]);
        let catalog = library.catalog();
        let alpha = catalog
            .iter()
            .find(|entry| entry.file == "Alpha/alpha_mod.sv")
            .expect("alpha_mod component");
        let beta = catalog
            .iter()
            .find(|entry| entry.file == "Beta/beta_mod.sv")
            .expect("beta_mod component");

        assert_eq!(alpha.dependencies, vec!["Alpha/defs.svh"]);
        assert_eq!(beta.dependencies, vec!["Beta/defs.svh"]);

        // Verify `../Alpha/defs.svh` from Beta resolves explicitly despite colliding `defs.svh` basenames.
        fs::write(
            root.join("Beta/cross_mod.sv"),
            "`include \"../Alpha/defs.svh\"\nmodule cross_mod(input logic clk);\nendmodule\n",
        )
        .unwrap();
        let library2 =
            ComponentLibrary::from_sources(vec![ComponentSource::Directory(root.clone())]);
        let catalog2 = library2.catalog();
        let cross = catalog2
            .iter()
            .find(|entry| entry.file == "Beta/cross_mod.sv")
            .expect("cross_mod component");
        assert_eq!(cross.dependencies, vec!["Alpha/defs.svh"]);

        let _ = fs::remove_dir_all(&root);
    }
}
