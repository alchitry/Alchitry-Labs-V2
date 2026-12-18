use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::OnceLock,
};

use alchitry_library::{ComponentLibrary, LibraryComponent};
use alchitry_project::ProjectInfo;
use gpui_kit::{
    base::{Disableable, StyledExt},
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
        scroll::ScrollableElement,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    SmoothScrollExt, SmoothScrollHandle,
    alchitry_dialog::AlchitryDialogOptions,
    shell::WorkspaceShell,
    tree_view::{TreeItem, TreeView, TreeViewState},
};

static COMPONENT_CATALOG: OnceLock<Vec<LibraryComponent>> = OnceLock::new();

fn component_catalog() -> &'static [LibraryComponent] {
    COMPONENT_CATALOG
        .get_or_init(|| ComponentLibrary::default().catalog())
        .as_slice()
}

pub(crate) fn warm_component_catalog() {
    std::thread::spawn(|| {
        let _ = component_catalog();
    });
}

#[derive(Default)]
struct ComponentTreeNode {
    components: Vec<&'static LibraryComponent>,
    categories: BTreeMap<String, ComponentTreeNode>,
}

pub(crate) struct ComponentLibraryWindow {
    shell: WeakEntity<WorkspaceShell>,
    main_window: AnyWindowHandle,
    catalog: Vec<&'static LibraryComponent>,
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
        catalog: Vec<&'static LibraryComponent>,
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

    fn tree_items(&self, collapsed: &mut Vec<String>) -> Vec<TreeItem<Self>> {
        let mut root = ComponentTreeNode::default();
        for component in &self.catalog {
            let mut node = &mut root;
            for category in &component.categories {
                node = node.categories.entry(category.clone()).or_default();
            }
            node.components.push(component);
        }
        component_tree_items(
            &root,
            "",
            &self.installed,
            self.selected.as_deref(),
            collapsed,
        )
    }

    fn checked_component_paths(&self) -> Vec<String> {
        let mut paths = BTreeSet::new();
        for selected in self
            .tree_state
            .checked_leaves()
            .filter(|path| !self.installed.contains(*path))
        {
            if let Some(component) = self.catalog.iter().find(|entry| entry.file == selected) {
                paths.insert(component.file.clone());
                paths.extend(
                    component
                        .dependencies
                        .iter()
                        .filter(|path| !self.installed.contains(*path))
                        .cloned(),
                );
            }
        }
        paths.into_iter().collect()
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
        let mut content = div().flex().flex_col().gap_4().p_4();
        if let Some(component) = component {
            content = content
                .child(
                    div()
                        .text_xl()
                        .font_semibold()
                        .child(component.component.name.clone()),
                )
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
                        .text_color(cx.theme().muted_foreground)
                        .child("None"),
                );
            } else {
                let mut dependencies = div().flex().flex_col().gap_1();
                for dependency in &component.dependencies {
                    let name = self
                        .catalog
                        .iter()
                        .find(|entry| entry.file == *dependency)
                        .map(|entry| entry.component.name.as_str())
                        .unwrap_or(dependency);
                    dependencies = dependencies.child(div().text_sm().child(format!("• {name}")));
                }
                content = content.child(dependencies);
            }
        } else {
            content = content.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Select a component to view its description and dependencies."),
            );
        }
        content
    }
}

fn component_tree_items(
    node: &ComponentTreeNode,
    prefix: &str,
    installed: &HashSet<String>,
    selected: Option<&str>,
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
                    child, &path, installed, selected, collapsed,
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
        items.push(
            TreeItem::leaf(
                key.clone(),
                format!("component-{key}"),
                component.component.name.clone(),
            )
            .checkbox(true)
            .check_locked(is_installed)
            .large(true)
            .selected(selected_row)
            .on_click(move |this: &mut ComponentLibraryWindow, _, _, cx| {
                this.selected = Some(key.clone());
                cx.notify();
            }),
        );
    }
    items
}

impl Render for ComponentLibraryWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border_color = cx.theme().border;
        let danger_color = cx.theme().danger;
        let details = self.render_details(cx).into_any_element();
        let mut collapsed = Vec::new();
        let tree_items = self.tree_items(&mut collapsed);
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
                        div()
                            .id("component-library-tree-region")
                            .w(px(250.))
                            .flex_shrink_0()
                            .min_h_0()
                            .relative()
                            .overflow_hidden()
                            .border_r_1()
                            .border_color(border_color)
                            .child(
                                div()
                                    .id("component-library-tree-scroll")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .restrict_scroll_to_axis()
                                    .child(div().p_2().child(tree))
                                    .smooth_scroll(&self.tree_scroll),
                            )
                            .vertical_scrollbar(self.tree_scroll.scroll_handle()),
                    )
                    .child(
                        div()
                            .id("component-library-details-region")
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .relative()
                            .overflow_hidden()
                            .child(
                                div()
                                    .id("component-library-details-scroll")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .restrict_scroll_to_axis()
                                    .child(details)
                                    .smooth_scroll(&self.detail_scroll),
                            )
                            .vertical_scrollbar(self.detail_scroll.scroll_handle()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .border_t_1()
                    .border_color(border_color)
                    .when_some(self.error.clone(), |this, error| {
                        this.child(
                            div()
                                .flex_1()
                                .text_sm()
                                .text_color(danger_color)
                                .child(error),
                        )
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
        let session = self.shared.session.borrow();
        let project_open = session.is_some();
        let installed_components = session
            .as_ref()
            .map(|session| installed_catalog_components(&session.info))
            .unwrap_or_default();
        let installed = installed_components
            .iter()
            .map(|component| component.file.clone())
            .collect::<HashSet<_>>();
        let board = session.as_ref().and_then(|session| session.info.board);
        let catalog = component_catalog()
            .iter()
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

pub(super) fn installed_catalog_components(
    project: &ProjectInfo,
) -> Vec<&'static LibraryComponent> {
    let project_files = project
        .files
        .iter()
        .map(|file| file.path.to_string_lossy().into_owned())
        .collect::<HashSet<_>>();
    component_catalog()
        .iter()
        .filter(|component| project_files.contains(&component.component.path))
        .collect()
}
