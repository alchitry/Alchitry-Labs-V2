use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::OnceLock,
};

use alchitry_library::{ComponentLibrary, LibraryComponent};
use alchitry_project::ProjectInfo;
use gpui_kit::{
    base::{Disableable, StyledExt, TestSupportExt},
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::ui::{
    AlchitryDialogOptions, SmoothScrollHandle, TreeItem, TreeView, TreeViewState, dialog_footer,
    form_error, smooth_vertical_scroll_region,
};

use crate::workspace::WorkspaceShell;

static BUILTIN_COMPONENT_CATALOG: OnceLock<Vec<LibraryComponent>> = OnceLock::new();

fn builtin_component_catalog() -> &'static [LibraryComponent] {
    BUILTIN_COMPONENT_CATALOG
        .get_or_init(|| ComponentLibrary::default().catalog())
        .as_slice()
}

pub(crate) fn component_catalog_for(library: &ComponentLibrary) -> Vec<LibraryComponent> {
    if library.component_directories().is_empty() {
        builtin_component_catalog().to_vec()
    } else {
        library.catalog()
    }
}

pub(crate) fn warm_component_catalog() {
    std::thread::spawn(|| {
        let _ = builtin_component_catalog();
    });
}

#[derive(Default)]
struct ComponentTreeNode<'a> {
    components: Vec<&'a LibraryComponent>,
    categories: BTreeMap<String, ComponentTreeNode<'a>>,
}

pub(crate) struct ComponentLibraryWindow {
    shell: WeakEntity<WorkspaceShell>,
    main_window: AnyWindowHandle,
    catalog: Vec<LibraryComponent>,
    installed: HashSet<String>,
    project_open: bool,
    tree_state: TreeViewState,
    selected: Option<String>,
    tree_scroll: SmoothScrollHandle,
    detail_scroll: SmoothScrollHandle,
    error: Option<String>,
}

impl ComponentLibraryWindow {
    fn new(
        shell: WeakEntity<WorkspaceShell>,
        main_window: AnyWindowHandle,
        catalog: Vec<LibraryComponent>,
        installed: HashSet<String>,
        project_open: bool,
    ) -> Self {
        let mut tree_state = TreeViewState::default();
        for path in &installed {
            tree_state.set_checked_leaf(path.clone(), true);
        }
        Self {
            shell,
            main_window,
            catalog,
            installed,
            project_open,
            tree_state,
            selected: None,
            tree_scroll: SmoothScrollHandle::default(),
            detail_scroll: SmoothScrollHandle::default(),
            error: None,
        }
    }

    fn tree_state_mut(&mut self) -> &mut TreeViewState {
        &mut self.tree_state
    }

    fn tree_items(&self, collapsed: &mut Vec<String>, cx: &Context<Self>) -> Vec<TreeItem<Self>> {
        let mut root = ComponentTreeNode::default();
        for component in &self.catalog {
            let mut node = &mut root;
            for category in &component.categories {
                node = node.categories.entry(category.clone()).or_default();
            }
            node.components.push(component);
        }
        let theme = cx.theme();
        let user_badge_colors = (
            theme.primary.alpha(0.18),
            theme.primary.alpha(0.5),
            theme.foreground,
        );
        component_tree_items(
            &root,
            "",
            &self.installed,
            self.selected.as_deref(),
            user_badge_colors,
            collapsed,
        )
    }

    fn checked_component_paths(&self) -> Vec<String> {
        checked_component_paths_for(&self.tree_state, &self.installed, &self.catalog)
    }

    fn add_components(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.checked_component_paths();
        if paths.is_empty() || !self.project_open {
            return;
        }
        let shell = self.shell.clone();
        match self.main_window.update(cx, |_, main_window, cx| {
            shell.update(cx, |shell, cx| {
                shell.add_library_components(&paths, main_window, cx)
            })
        }) {
            Ok(Ok(Ok(()))) => window.remove_window(),
            Ok(Ok(Err(error))) => self.error = Some(error),
            Ok(Err(error)) | Err(error) => self.error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn render_details(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let component = self
            .selected
            .as_deref()
            .and_then(|path| self.catalog.iter().find(|component| component.file == path));
        let theme = cx.theme();
        let mut content = div().flex().flex_col().gap_4().p_4();
        if let Some(component) = component {
            let is_user = component.is_user();
            let source_label = if is_user {
                "User Library"
            } else {
                "Built-in Library"
            };
            let source_badge = div()
                .id("component-source-badge")
                .test_support()
                .aria_label(source_label)
                .px_2()
                .py_0p5()
                .rounded_sm()
                .border_1()
                .border_color(if is_user {
                    theme.primary.alpha(0.5)
                } else {
                    theme.border
                })
                .bg(if is_user {
                    theme.primary.alpha(0.18)
                } else {
                    theme.muted
                })
                .text_xs()
                .font_medium()
                .text_color(if is_user {
                    theme.foreground
                } else {
                    theme.muted_foreground
                })
                .child(source_label);

            let mut header = div().flex().flex_col().gap_1p5().child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .text_xl()
                            .font_semibold()
                            .child(component.component.name.clone()),
                    )
                    .child(source_badge),
            );
            if is_user {
                header = header.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(component.component.path.clone()),
                );
            }

            content = content
                .child(header)
                .child(
                    div()
                        .text_sm()
                        .child(if component.component.description.is_empty() {
                            "No description available.".to_owned()
                        } else {
                            component.component.description.clone()
                        }),
                )
                .child(div().text_sm().font_medium().child("Dependencies"));
            if component.dependencies.is_empty() {
                content = content.child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("None"),
                );
            } else {
                let mut dependencies = div().flex().flex_col().gap_1();
                for dependency in &component.dependencies {
                    let entry = self.catalog.iter().find(|entry| entry.file == *dependency);
                    let label = match entry {
                        Some(entry) if entry.is_user() => {
                            format!("• {} (User Library)", entry.component.name)
                        }
                        Some(entry) => format!("• {}", entry.component.name),
                        None => format!("• {dependency}"),
                    };
                    dependencies = dependencies.child(div().text_sm().child(label));
                }
                content = content.child(dependencies);
            }
        } else {
            content = content.child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("Select a component to view its description and dependencies."),
            );
        }
        content
    }
}

fn component_tree_items(
    node: &ComponentTreeNode<'_>,
    prefix: &str,
    installed: &HashSet<String>,
    selected: Option<&str>,
    user_badge_colors: (Hsla, Hsla, Hsla),
    collapsed: &mut Vec<String>,
) -> Vec<TreeItem<ComponentLibraryWindow>> {
    let mut items = Vec::new();
    for (name, child) in &node.categories {
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let key = format!("category:{path}");
        collapsed.push(key.clone());
        items.push(
            TreeItem::branch(key.clone(), key.clone(), name.clone())
                .no_icon()
                .large(true)
                .children(component_tree_items(
                    child,
                    &path,
                    installed,
                    selected,
                    user_badge_colors,
                    collapsed,
                )),
        );
    }

    let mut components = node.components.clone();
    components.sort_by(|left, right| {
        left.component
            .name
            .cmp(&right.component.name)
            .then_with(|| left.file.cmp(&right.file))
    });
    for component in components {
        let key = component.file.clone();
        let selected_row = selected == Some(key.as_str());
        let is_installed = installed.contains(&key);
        let origin_label = if component.is_user() {
            "User Library"
        } else {
            "Built-in Library"
        };
        let mut item = TreeItem::leaf(
            key.clone(),
            format!("component-{key}"),
            component.component.name.clone(),
        )
        .aria_label(format!("{} ({origin_label})", component.component.name))
        .checkbox(true)
        .check_locked(is_installed)
        .large(true)
        .selected(selected_row)
        .on_click(move |this: &mut ComponentLibraryWindow, _, _, cx| {
            this.selected = Some(key.clone());
            cx.notify();
        });
        if component.is_user() {
            item = item.badge(
                "User",
                user_badge_colors.0,
                user_badge_colors.1,
                user_badge_colors.2,
            );
        }
        items.push(item);
    }
    items
}

impl Render for ComponentLibraryWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border_color = cx.theme().border;
        let details = self.render_details(cx).into_any_element();
        let mut collapsed = Vec::new();
        let tree_items = self.tree_items(&mut collapsed, cx);
        self.tree_state.seed_collapsed(collapsed);
        let tree = TreeView::new("component-library-tree", tree_items, Self::tree_state_mut)
            .indent_step(8.0)
            .render(&self.tree_state, window, cx)
            .into_any_element();
        let can_add = self.project_open && !self.checked_component_paths().is_empty();

        div()
            .id("component-library-window")
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(
                        smooth_vertical_scroll_region(
                            "component-library-tree-region",
                            "component-library-tree-scroll",
                            &self.tree_scroll,
                            div().p_2().child(tree),
                        )
                        .w(px(270.))
                        .flex_shrink_0()
                        .min_h_0()
                        .border_r_1()
                        .border_color(border_color),
                    )
                    .child(
                        smooth_vertical_scroll_region(
                            "component-library-details-region",
                            "component-library-details-scroll",
                            &self.detail_scroll,
                            details,
                        )
                        .flex_1()
                        .min_w_0()
                        .min_h_0(),
                    ),
            )
            .child(
                dialog_footer(cx)
                    .gap_3()
                    .px_4()
                    .when_some(self.error.clone(), |this, error| {
                        this.child(form_error(error, cx).flex_1())
                    })
                    .child(
                        Button::new("add-components")
                            .primary()
                            .label("Add Components")
                            .disabled(!can_add)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add_components(window, cx)),
                            ),
                    ),
            )
    }
}

impl WorkspaceShell {
    pub(crate) fn open_component_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let library = self.settings_store.settings().component_library();
        let full_catalog = component_catalog_for(&library);
        let session = self.shared.session.borrow();
        let project_open = session.is_some();
        let installed_components = session
            .as_ref()
            .map(|session| installed_catalog_components_in(&session.info, &full_catalog))
            .unwrap_or_default();
        let installed = installed_components
            .iter()
            .map(|component| component.file.clone())
            .collect::<HashSet<_>>();
        let board = session.as_ref().and_then(|session| session.info.board);
        let catalog = full_catalog
            .into_iter()
            .filter(|component| {
                board.is_none_or(|board| component.component.supports_board(board))
                    || installed.contains(&component.file)
            })
            .collect::<Vec<_>>();
        drop(session);
        if !project_open {
            *self.shared.status.borrow_mut() =
                "Open a project before adding components.".to_owned();
        }

        let shell = cx.entity().downgrade();
        let main_window = window.window_handle();
        self.open_dialog(
            AlchitryDialogOptions::new("Component Library")
                .default_size(size(px(800.), px(550.)))
                .min_size(size(px(600.), px(400.))),
            window,
            cx,
            move |_, _| {
                ComponentLibraryWindow::new(shell, main_window, catalog, installed, project_open)
            },
        );
        cx.notify();
    }
}

pub(crate) fn installed_catalog_components(
    project: &ProjectInfo,
    library: &ComponentLibrary,
) -> Vec<LibraryComponent> {
    let catalog = component_catalog_for(library);
    installed_catalog_components_in(project, &catalog)
}

fn checked_component_paths_for(
    tree_state: &TreeViewState,
    installed: &HashSet<String>,
    catalog: &[LibraryComponent],
) -> Vec<String> {
    let mut paths = BTreeSet::new();
    for selected in tree_state
        .checked_leaves()
        .filter(|path| !installed.contains(*path))
    {
        if let Some(component) = catalog.iter().find(|entry| entry.file == selected) {
            paths.insert(component.file.clone());
            paths.extend(
                component
                    .dependencies
                    .iter()
                    .filter(|path| !installed.contains(*path))
                    .cloned(),
            );
        }
    }
    paths.into_iter().collect()
}

fn installed_catalog_components_in(
    project: &ProjectInfo,
    catalog: &[LibraryComponent],
) -> Vec<LibraryComponent> {
    let project_files = project
        .files
        .iter()
        .map(|file| file.path.to_string_lossy().into_owned())
        .collect::<HashSet<_>>();
    catalog
        .iter()
        .filter(|component| project_files.contains(&component.component.path))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, path::PathBuf};

    use alchitry_diagnostics::FileId;
    use alchitry_library::{Component, ComponentOrigin, LibraryComponent};
    use alchitry_project::{FileRole, Language, ProjectFileInfo, ProjectInfo};
    use gpui_kit::transparent_black;

    use super::{
        ComponentTreeNode, checked_component_paths_for, component_tree_items,
        installed_catalog_components_in,
    };
    use crate::ui::TreeViewState;

    fn make_component(
        file: &str,
        name: &str,
        categories: &[&str],
        dependencies: &[&str],
    ) -> LibraryComponent {
        LibraryComponent {
            component: Component {
                path: format!("alchitry-component:/{file}"),
                name: name.to_owned(),
                description: String::new(),
                supported_boards: Vec::new(),
                text: String::new(),
                origin: ComponentOrigin::Builtin,
            },
            categories: categories.iter().map(|c| (*c).to_owned()).collect(),
            file: file.to_owned(),
            dependencies: dependencies.iter().map(|d| (*d).to_owned()).collect(),
        }
    }

    #[test]
    fn installed_catalog_components_in_matches_project_file_paths() {
        let catalog = vec![
            make_component("io/button.luc", "Button", &["io"], &[]),
            make_component("io/uart.luc", "UART", &["io"], &[]),
        ];
        let project = ProjectInfo {
            path: PathBuf::from("/tmp/demo/demo.alp"),
            name: "demo".to_owned(),
            board: None,
            top: None,
            top_file: None,
            files: vec![ProjectFileInfo {
                id: FileId(1),
                path: PathBuf::from("alchitry-component:/io/uart.luc"),
                language: Language::Lucid,
                role: FileRole::Library,
            }],
            ip_cores: Vec::new(),
            candidates: Vec::new(),
            bitstream_xdc: None,
        };

        let installed = installed_catalog_components_in(&project, &catalog);
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].file, "io/uart.luc");
    }

    #[test]
    fn checked_component_paths_pulls_dependencies_dedups_and_skips_installed() {
        let catalog = vec![
            make_component("dep/shared.luc", "Shared", &["dep"], &[]),
            make_component("dep/already.luc", "Already", &["dep"], &[]),
            make_component(
                "top/a.luc",
                "A",
                &["top"],
                &["dep/shared.luc", "dep/already.luc"],
            ),
            make_component("top/b.luc", "B", &["top"], &["dep/shared.luc"]),
        ];
        let installed = HashSet::from(["dep/already.luc".to_owned()]);
        let mut tree = TreeViewState::default();
        tree.set_checked_leaf("dep/already.luc", true);
        tree.set_checked_leaf("top/a.luc", true);
        tree.set_checked_leaf("top/b.luc", true);
        tree.set_checked_leaf("unknown/missing.luc", true);

        let paths = checked_component_paths_for(&tree, &installed, &catalog);
        assert_eq!(paths, vec!["dep/shared.luc", "top/a.luc", "top/b.luc"]);
    }

    #[test]
    fn component_tree_items_nest_categories_and_sort_deterministically() {
        let catalog = vec![
            make_component("comm/spi/master.luc", "SPI Master", &["comm", "spi"], &[]),
            make_component("comm/uart_b.luc", "UART", &["comm"], &[]),
            make_component("comm/uart_a.luc", "UART", &["comm"], &[]),
            make_component("basic/counter.luc", "Counter", &["basic"], &[]),
        ];
        let mut root = ComponentTreeNode::default();
        for component in &catalog {
            let mut node = &mut root;
            for category in &component.categories {
                node = node.categories.entry(category.clone()).or_default();
            }
            node.components.push(component);
        }
        let installed = HashSet::from(["basic/counter.luc".to_owned()]);
        let mut collapsed = Vec::new();
        let colors = (
            transparent_black(),
            transparent_black(),
            transparent_black(),
        );
        let items = component_tree_items(&root, "", &installed, None, colors, &mut collapsed);

        // Categories come in BTreeMap alphabetical order.
        let top_keys: Vec<&str> = items.iter().map(|i| i.key()).collect();
        assert_eq!(top_keys, vec!["category:basic", "category:comm"]);
        assert_eq!(
            collapsed,
            vec!["category:basic", "category:comm", "category:comm/spi"]
        );

        let basic_children = items[0].child_items().unwrap();
        assert_eq!(basic_children.len(), 1);
        assert_eq!(basic_children[0].key(), "basic/counter.luc");
        assert!(basic_children[0].is_check_locked());

        let comm_children = items[1].child_items().unwrap();
        // Nested subcategory precedes direct leaf components; ties in name break by file path.
        let comm_keys: Vec<&str> = comm_children.iter().map(|i| i.key()).collect();
        assert_eq!(
            comm_keys,
            vec!["category:comm/spi", "comm/uart_a.luc", "comm/uart_b.luc"]
        );
        assert_eq!(comm_children[0].label(), "spi");
        assert_eq!(
            comm_children[0].child_items().unwrap()[0].key(),
            "comm/spi/master.luc"
        );
    }
}
