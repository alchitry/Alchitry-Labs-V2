use std::collections::{HashMap, HashSet};

use alchitry_diagnostics::{FileId, Severity};
use alchitry_project::{DesignHierarchy, HierarchyModuleOrigin, HierarchyNode};
use gpui_kit::{Context, Hsla, component::ActiveTheme};

use crate::{theme::syntax_style, ui::TreeItem};

use super::{GoToHierarchyInstantiation, OpenHierarchyDefinition, ProjectPanel, severity_color};

pub(super) fn propagated_severity(
    node: &HierarchyNode,
    file_severities: &HashMap<FileId, Severity>,
) -> Option<Severity> {
    let mut best = node
        .definition
        .and_then(|def| file_severities.get(&def.file).copied());
    for child in &node.children {
        if let Some(child_sev) = propagated_severity(child, file_severities) {
            best = match (best, child_sev) {
                (Some(Severity::Error), _) | (_, Severity::Error) => Some(Severity::Error),
                (Some(Severity::Warning), _) | (_, Severity::Warning) => Some(Severity::Warning),
                (existing, _) => existing.or(Some(child_sev)),
            };
        }
    }
    best
}

pub(super) fn collect_default_collapsed_hierarchy_keys(
    hierarchy: &DesignHierarchy,
    keys: &mut HashSet<String>,
) {
    // Keep the top-level root expanded and collapse every branch underneath it
    // (as well as the unreferenced modules group and any branches inside it).
    if let Some(root) = &hierarchy.root {
        collect_collapsed_descendant_keys(root, &root.instance_name, false, keys);
    }
    if !hierarchy.unreferenced.is_empty() {
        keys.insert("hierarchy:unreferenced".to_owned());
        let mut seen_names: HashMap<&str, usize> = HashMap::new();
        for node in &hierarchy.unreferenced {
            let count = seen_names.entry(node.module_name.as_str()).or_insert(0);
            let segment = if *count == 0 {
                node.module_name.clone()
            } else {
                format!("{}#{}", node.module_name, *count)
            };
            *count += 1;
            let path = format!("unreferenced/{segment}");
            collect_collapsed_descendant_keys(node, &path, true, keys);
        }
    }
}

fn collect_collapsed_descendant_keys(
    node: &HierarchyNode,
    path_key: &str,
    collapse_self: bool,
    keys: &mut HashSet<String>,
) {
    if collapse_self && !node.children.is_empty() {
        keys.insert(format!("hierarchy:{path_key}"));
    }
    let mut seen_children: HashMap<&str, usize> = HashMap::new();
    for child in &node.children {
        let count = seen_children
            .entry(child.instance_name.as_str())
            .or_insert(0);
        let segment = if *count == 0 {
            child.instance_name.clone()
        } else {
            format!("{}#{}", child.instance_name, *count)
        };
        *count += 1;
        let child_path = format!("{path_key}/{segment}");
        collect_collapsed_descendant_keys(child, &child_path, true, keys);
    }
}

pub(super) fn build_hierarchy_items(
    panel: &ProjectPanel,
    hierarchy: &DesignHierarchy,
    file_severities: &HashMap<FileId, Severity>,
    active_file: Option<FileId>,
    cx: &mut Context<ProjectPanel>,
) -> Vec<TreeItem<ProjectPanel>> {
    let mut items = Vec::new();
    if let Some(root) = &hierarchy.root {
        items.push(build_hierarchy_node(
            panel,
            root,
            None,
            true,
            file_severities,
            active_file,
            cx,
        ));
    }
    if !hierarchy.unreferenced.is_empty() {
        let mut seen_names: HashMap<&str, usize> = HashMap::new();
        let unreferenced_children: Vec<TreeItem<ProjectPanel>> = hierarchy
            .unreferenced
            .iter()
            .map(|node| {
                let count = seen_names.entry(node.module_name.as_str()).or_insert(0);
                let segment = if *count == 0 {
                    node.module_name.clone()
                } else {
                    format!("{}#{}", node.module_name, *count)
                };
                *count += 1;
                build_hierarchy_node(
                    panel,
                    node,
                    Some(&format!("unreferenced/{segment}")),
                    false,
                    file_severities,
                    active_file,
                    cx,
                )
            })
            .collect();
        let unref_severity = hierarchy
            .unreferenced
            .iter()
            .filter_map(|node| propagated_severity(node, file_severities))
            .fold(None, |acc, sev| match (acc, sev) {
                (Some(Severity::Error), _) | (_, Severity::Error) => Some(Severity::Error),
                (Some(Severity::Warning), _) | (_, Severity::Warning) => Some(Severity::Warning),
                (existing, _) => existing.or(Some(sev)),
            });
        let group_color = severity_color(unref_severity, cx.theme().muted_foreground, cx);
        let group_key = "hierarchy:unreferenced".to_owned();
        let toggle_key = group_key.clone();
        items.push(
            TreeItem::branch(
                group_key,
                "hierarchy-group-unreferenced",
                "Unreferenced Modules",
            )
            .no_icon()
            .text_color(group_color)
            .secondary_label(
                format!("({})", hierarchy.unreferenced.len()),
                cx.theme().muted_foreground,
            )
            .on_click(move |this: &mut ProjectPanel, _, _, cx| {
                this.toggle_hierarchy_node(&toggle_key, cx);
            })
            .children(unreferenced_children),
        );
    }
    items
}

fn origin_badge(
    origin: HierarchyModuleOrigin,
    is_root: bool,
    cx: &gpui_kit::App,
) -> (&'static str, Hsla) {
    if is_root && origin != HierarchyModuleOrigin::Unresolved {
        return ("TOP", cx.theme().primary);
    }
    match origin {
        HierarchyModuleOrigin::Source => (
            "M",
            syntax_style("module").color.unwrap_or(cx.theme().primary),
        ),
        HierarchyModuleOrigin::Component => (
            "LIB",
            syntax_style("keyword").color.unwrap_or(cx.theme().info),
        ),
        HierarchyModuleOrigin::IpCore => ("IP", cx.theme().info),
        HierarchyModuleOrigin::Primitive => ("PRM", cx.theme().muted_foreground),
        HierarchyModuleOrigin::Unresolved => ("?", cx.theme().muted_foreground),
    }
}

fn build_hierarchy_node(
    panel: &ProjectPanel,
    node: &HierarchyNode,
    path_override: Option<&str>,
    is_root: bool,
    file_severities: &HashMap<FileId, Severity>,
    active_file: Option<FileId>,
    cx: &mut Context<ProjectPanel>,
) -> TreeItem<ProjectPanel> {
    let path_key = match path_override {
        Some(path) => path.to_owned(),
        None => node.instance_name.clone(),
    };
    let tree_key = format!("hierarchy:{path_key}");
    let element_id = format!("hierarchy-node-{path_key}");

    let primary_label = if node.is_generate_block {
        node.instance_name.clone()
    } else if is_root || node.instantiation.is_none() {
        node.module_name.clone()
    } else if node.array_dims.is_empty() {
        node.instance_name.clone()
    } else {
        format!("{} [{}]", node.instance_name, node.array_dims.join("]["))
    };

    let severity = propagated_severity(node, file_severities);
    let default_color =
        if node.is_generate_block || node.origin == HierarchyModuleOrigin::Unresolved {
            cx.theme().muted_foreground
        } else {
            cx.theme().foreground
        };
    let text_color = severity_color(severity, default_color, cx);
    let is_active = node
        .definition
        .is_some_and(|def| active_file == Some(def.file));

    let (badge_label, badge_color) = if node.is_generate_block {
        ("GEN", cx.theme().muted_foreground)
    } else {
        origin_badge(node.origin, is_root, cx)
    };
    let definition = node.definition;
    let instantiation = node.instantiation;
    let click_target = definition.or(instantiation);

    let mut seen_children: HashMap<&str, usize> = HashMap::new();
    let children: Vec<TreeItem<ProjectPanel>> = node
        .children
        .iter()
        .map(|child| {
            let count = seen_children
                .entry(child.instance_name.as_str())
                .or_insert(0);
            let segment = if *count == 0 {
                child.instance_name.clone()
            } else {
                format!("{}#{}", child.instance_name, *count)
            };
            *count += 1;
            let child_path = format!("{path_key}/{segment}");
            build_hierarchy_node(
                panel,
                child,
                Some(&child_path),
                false,
                file_severities,
                active_file,
                cx,
            )
        })
        .collect();

    let is_selected = panel
        .selected_hierarchy_key
        .as_deref()
        .map_or(is_active, |selected| selected == tree_key);

    let mut item = if children.is_empty() {
        TreeItem::leaf(tree_key.clone(), element_id, primary_label)
    } else {
        TreeItem::branch(tree_key.clone(), element_id, primary_label)
            .chevron_toggles(true)
            .children(children)
    };

    item = item
        .leading_badge(
            badge_label,
            badge_color.alpha(0.15),
            badge_color.alpha(0.35),
            badge_color,
        )
        .text_color(text_color)
        .emphasized(is_root)
        .selected(is_selected);

    if !is_root
        && !node.is_generate_block
        && !node.module_name.is_empty()
        && node.instantiation.is_some()
    {
        item = item.secondary_label(
            format!(": {}", node.module_name),
            cx.theme().muted_foreground,
        );
    }

    if node.is_cycle {
        let warn = cx.theme().warning;
        item = item.badge("cycle", warn.alpha(0.15), warn.alpha(0.4), warn);
    } else if !node.is_generate_block && node.origin == HierarchyModuleOrigin::Unresolved {
        let muted = cx.theme().muted_foreground;
        item = item.badge("missing", muted.alpha(0.12), muted.alpha(0.3), muted);
    }

    if let Some(target) = click_target {
        let select_key = tree_key;
        item = item.on_click(move |this: &mut ProjectPanel, event, window, cx| {
            if event.click_count() >= 2 {
                this.selected_hierarchy_key = None;
                this.navigate_to_location(
                    target.file,
                    usize::from(target.range.start()),
                    window,
                    cx,
                );
            } else if this.selected_hierarchy_key.as_deref() != Some(select_key.as_str()) {
                this.selected_hierarchy_key = Some(select_key.clone());
                cx.notify();
            }
        });
    }

    if definition.is_some() || instantiation.is_some() {
        let def_cell = panel.context_hierarchy_definition.clone();
        let inst_cell = panel.context_hierarchy_instantiation.clone();
        let action_context = panel.focus_handle.clone();
        item = item.context_menu(move |menu| {
            def_cell.set(definition);
            inst_cell.set(instantiation);
            menu.action_context(action_context.clone())
                .menu_with_enable(
                    "Open Module Definition",
                    Box::new(OpenHierarchyDefinition),
                    definition.is_some(),
                )
                .menu_with_enable(
                    "Go to Instantiation",
                    Box::new(GoToHierarchyInstantiation),
                    instantiation.is_some(),
                )
        });
    }

    item
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use alchitry_diagnostics::{FileId, Severity};
    use alchitry_project::{
        DesignHierarchy, HierarchyLocation, HierarchyModuleOrigin, HierarchyNode,
    };
    use text_size::{TextRange, TextSize};

    use super::{collect_default_collapsed_hierarchy_keys, propagated_severity};

    fn loc(file: u32) -> HierarchyLocation {
        HierarchyLocation {
            file: FileId(file),
            range: TextRange::empty(TextSize::from(0)),
        }
    }

    #[test]
    fn propagates_highest_severity_from_descendants() {
        let leaf_error = HierarchyNode {
            instance_name: "u_leaf".to_owned(),
            module_name: "leaf".to_owned(),
            array_dims: Vec::new(),
            definition: Some(loc(3)),
            instantiation: Some(loc(2)),
            origin: HierarchyModuleOrigin::Source,
            is_cycle: false,
            is_generate_block: false,
            children: Vec::new(),
        };
        let mid_warning = HierarchyNode {
            instance_name: "u_mid".to_owned(),
            module_name: "mid".to_owned(),
            array_dims: Vec::new(),
            definition: Some(loc(2)),
            instantiation: Some(loc(1)),
            origin: HierarchyModuleOrigin::Source,
            is_cycle: false,
            is_generate_block: false,
            children: vec![leaf_error],
        };
        let root = HierarchyNode {
            instance_name: "top".to_owned(),
            module_name: "top".to_owned(),
            array_dims: Vec::new(),
            definition: Some(loc(1)),
            instantiation: None,
            origin: HierarchyModuleOrigin::Source,
            is_cycle: false,
            is_generate_block: false,
            children: vec![mid_warning],
        };

        let mut severities = HashMap::new();
        severities.insert(FileId(2), Severity::Warning);
        assert_eq!(
            propagated_severity(&root, &severities),
            Some(Severity::Warning)
        );

        severities.insert(FileId(3), Severity::Error);
        assert_eq!(
            propagated_severity(&root, &severities),
            Some(Severity::Error)
        );
    }

    #[test]
    fn default_collapsed_keys_expand_only_top_level_root() {
        let grandchild = HierarchyNode {
            instance_name: "u_grand".to_owned(),
            module_name: "grand".to_owned(),
            array_dims: Vec::new(),
            definition: Some(loc(4)),
            instantiation: Some(loc(3)),
            origin: HierarchyModuleOrigin::Source,
            is_cycle: false,
            is_generate_block: false,
            children: Vec::new(),
        };
        let mid = HierarchyNode {
            instance_name: "u_mid".to_owned(),
            module_name: "mid".to_owned(),
            array_dims: Vec::new(),
            definition: Some(loc(3)),
            instantiation: Some(loc(1)),
            origin: HierarchyModuleOrigin::Source,
            is_cycle: false,
            is_generate_block: false,
            children: vec![grandchild],
        };
        let leaf = HierarchyNode {
            instance_name: "u_leaf".to_owned(),
            module_name: "leaf".to_owned(),
            array_dims: Vec::new(),
            definition: Some(loc(2)),
            instantiation: Some(loc(1)),
            origin: HierarchyModuleOrigin::Source,
            is_cycle: false,
            is_generate_block: false,
            children: Vec::new(),
        };
        let root = HierarchyNode {
            instance_name: "top".to_owned(),
            module_name: "top".to_owned(),
            array_dims: Vec::new(),
            definition: Some(loc(1)),
            instantiation: None,
            origin: HierarchyModuleOrigin::Source,
            is_cycle: false,
            is_generate_block: false,
            children: vec![leaf, mid],
        };
        let orphan_child = HierarchyNode {
            instance_name: "u_sub".to_owned(),
            module_name: "sub".to_owned(),
            array_dims: Vec::new(),
            definition: Some(loc(6)),
            instantiation: Some(loc(5)),
            origin: HierarchyModuleOrigin::Source,
            is_cycle: false,
            is_generate_block: false,
            children: Vec::new(),
        };
        let orphan = HierarchyNode {
            instance_name: "orphan".to_owned(),
            module_name: "orphan".to_owned(),
            array_dims: Vec::new(),
            definition: Some(loc(5)),
            instantiation: None,
            origin: HierarchyModuleOrigin::Source,
            is_cycle: false,
            is_generate_block: false,
            children: vec![orphan_child],
        };
        let hierarchy = DesignHierarchy {
            top_module: Some("top".to_owned()),
            root: Some(root),
            unreferenced: vec![orphan],
            resolved_signal_widths: Default::default(),
            instance_signals: Default::default(),
            sv_probe_sites: Default::default(),
        };

        let mut keys = HashSet::new();
        collect_default_collapsed_hierarchy_keys(&hierarchy, &mut keys);

        assert!(!keys.contains("hierarchy:top"));
        assert!(!keys.contains("hierarchy:top/u_leaf"));
        assert!(keys.contains("hierarchy:top/u_mid"));
        assert!(keys.contains("hierarchy:unreferenced"));
        assert!(keys.contains("hierarchy:unreferenced/orphan"));
    }
}
