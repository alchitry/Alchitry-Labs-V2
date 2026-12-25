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
        let mut uses = Vec::with_capacity(components.len());

        for (index, component) in components.iter().enumerate() {
            let (names, component_uses) = component_names_and_uses(component);
            for name in names {
                declarations.entry(name).or_insert(index);
            }
            uses.push(component_uses);
        }

        let direct_dependencies = uses
            .into_iter()
            .enumerate()
            .map(|(index, component_uses)| {
                component_uses
                    .into_iter()
                    .filter_map(|name| declarations.get(&name).copied())
                    .filter(|dependency| *dependency != index)
                    .collect::<BTreeSet<_>>()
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

fn component_names_and_uses(component: &Component) -> (Vec<String>, HashSet<String>) {
    let extension = std::path::Path::new(&component.path)
        .extension()
        .and_then(|extension| extension.to_str());
    match extension {
        Some("luc") => lucid_names_and_uses(&component.text),
        Some("v" | "sv") => verilog_names_and_uses(&component.text),
        _ => (Vec::new(), HashSet::new()),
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

fn verilog_names_and_uses(text: &str) -> (Vec<String>, HashSet<String>) {
    let tokens = verilog_tokens(text);
    let declarations = tokens
        .windows(2)
        .filter(|tokens| tokens[0] == "module" && is_identifier(&tokens[1]))
        .map(|tokens| tokens[1].clone())
        .collect::<Vec<_>>();
    let uses = tokens
        .windows(2)
        .filter(|tokens| {
            is_identifier(&tokens[0]) && (is_identifier(&tokens[1]) || tokens[1] == "#")
        })
        .map(|tokens| tokens[0].clone())
        .collect();
    (declarations, uses)
}

fn verilog_tokens(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index].is_ascii_whitespace() {
            index += 1;
        } else if bytes[index..].starts_with(b"//") {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
        } else if bytes[index..].starts_with(b"/*") {
            index += 2;
            while index + 1 < bytes.len() && !bytes[index..].starts_with(b"*/") {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
        } else if bytes[index] == b'"' {
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b'\\' {
                    index = (index + 2).min(bytes.len());
                } else if bytes[index] == b'"' {
                    index += 1;
                    break;
                } else {
                    index += 1;
                }
            }
        } else if is_identifier_start(bytes[index]) {
            let start = index;
            index += 1;
            while index < bytes.len() && is_identifier_continue(bytes[index]) {
                index += 1;
            }
            tokens.push(text[start..index].to_owned());
        } else {
            tokens.push((bytes[index] as char).to_string());
            index += 1;
        }
    }
    tokens
}

fn is_identifier(token: &str) -> bool {
    let mut bytes = token.bytes();
    bytes.next().is_some_and(is_identifier_start) && bytes.all(is_identifier_continue)
}

fn is_identifier_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || matches!(byte, b'_' | b'$')
}

fn is_identifier_continue(byte: u8) -> bool {
    is_identifier_start(byte) || byte.is_ascii_digit()
}

#[cfg(test)]
mod tests {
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
        let (declarations, uses) = verilog_names_and_uses(text);

        assert_eq!(declarations, ["wrapper"]);
        assert!(uses.contains("child_instance"));
        assert!(uses.contains("parameterized"));
        assert!(!uses.contains("comment_fake"));
        assert!(!uses.contains("block_fake"));
        assert!(!uses.contains("string_fake"));
    }

    #[test]
    fn verilog_use_scan_handles_escaped_quotes_and_dollar_identifiers() {
        let text = r#"
            module $top_mod;
                initial $display("escaped \" quote fake_mod fake_inst()");
                $helper_mod helper_inst();
            endmodule
        "#;
        let (declarations, uses) = verilog_names_and_uses(text);

        assert_eq!(declarations, ["$top_mod"]);
        assert!(uses.contains("$helper_mod"));
        assert!(!uses.contains("fake_mod"));
    }
}
