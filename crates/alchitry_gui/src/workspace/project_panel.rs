use std::{
    cell::Cell,
    collections::{BTreeMap, HashMap, HashSet},
    path::{Component, Path},
    rc::Rc,
};

use alchitry_diagnostics::{FileId, Severity};
use alchitry_project::{FileRole, Language, ProjectFileInfo};
use gpui_kit::{
    base::TestSupportExt,
    component::{
        ActiveTheme, IconName,
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
        menu::ContextMenuExt,
        scroll::ScrollableElement,
    },
    *,
};

use super::{
    SharedWorkspace, SmoothScrollExt, SmoothScrollHandle, WorkspaceShell,
    actions::{
        CreateModuleTestbench, NewAcfFile, NewLucidFile, NewPythonTestbench, NewSystemVerilogFile,
    },
    project_workflows::module_names_in_document,
    tree_view::{TreeItem, TreeView, TreeViewState},
};

actions!(
    alchitry_project_tree,
    [OpenContextFile, RenameContextFile, DeleteContextFile]
);

pub(crate) struct ProjectPanel {
    pub(super) focus_handle: FocusHandle,
    pub(super) shared: SharedWorkspace,
    pub(super) shell: WeakEntity<WorkspaceShell>,
    pub(crate) scroll: SmoothScrollHandle,
    tree_state: TreeViewState,
    context_target_file: Rc<Cell<Option<FileId>>>,
    #[cfg(test)]
    render_count: Cell<usize>,
}

impl ProjectPanel {
    pub(crate) fn new(
        focus_handle: FocusHandle,
        shared: SharedWorkspace,
        shell: WeakEntity<WorkspaceShell>,
    ) -> Self {
        Self {
            focus_handle,
            shared,
            shell,
            scroll: SmoothScrollHandle::default(),
            tree_state: TreeViewState::default(),
            context_target_file: Rc::new(Cell::new(None)),
            #[cfg(test)]
            render_count: Cell::new(0),
        }
    }

    pub(crate) fn reset_scroll(&self) {
        self.scroll.reset_to_origin();
    }

    pub(crate) fn toggle_folder(&mut self, key: &str, cx: &mut Context<Self>) {
        self.tree_state.toggle(key);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn is_folder_collapsed(&self, key: &str) -> bool {
        self.tree_state.is_collapsed(key)
    }

    #[cfg(test)]
    pub(crate) fn render_count(&self) -> usize {
        self.render_count.get()
    }
}

impl EventEmitter<PanelEvent> for ProjectPanel {}

impl Focusable for ProjectPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for ProjectPanel {
    fn panel_name(&self) -> &'static str {
        "ProjectPanel"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for ProjectPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Project"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CategoryKind {
    Sources,
    Constraints,
    Testbenches,
}

impl CategoryKind {
    fn title(self) -> &'static str {
        match self {
            Self::Sources => "Sources",
            Self::Constraints => "Constraints",
            Self::Testbenches => "Testbenches",
        }
    }

    fn default_folder(self) -> &'static str {
        match self {
            Self::Sources => "source",
            Self::Constraints => "constraint",
            Self::Testbenches => "testbench",
        }
    }
}

#[derive(Default)]
struct FolderBuilder {
    subfolders: BTreeMap<String, FolderBuilder>,
    files: Vec<FileNodeData>,
}

#[derive(Clone)]
struct FileNodeData {
    id: FileId,
    name: String,
    read_only: bool,
    renamable: bool,
    deletable: bool,
}

enum TreeNode {
    Folder {
        key: String,
        name: String,
        category: Option<CategoryKind>,
        is_root: bool,
        subtitle: Option<String>,
        children: Vec<TreeNode>,
    },
    File(FileNodeData),
    IpCore {
        key: String,
        name: String,
        stub: Option<FileNodeData>,
    },
}

fn insert_into_folder(builder: &mut FolderBuilder, segments: &[String], file: FileNodeData) {
    if let Some((first, rest)) = segments.split_first() {
        let child = builder.subfolders.entry(first.clone()).or_default();
        insert_into_folder(child, rest, file);
    } else {
        builder.files.push(file);
    }
}

fn finalize_folder(
    prefix_key: &str,
    builder: FolderBuilder,
    category: Option<CategoryKind>,
) -> Vec<TreeNode> {
    let mut nodes = Vec::new();
    let mut files = builder.files;
    files.sort_by(|left, right| left.name.cmp(&right.name));
    let mut components_folder = None;
    for (name, child_builder) in builder.subfolders {
        let key = format!("{prefix_key}/{name}");
        let children = finalize_folder(&key, child_builder, category);
        let folder = TreeNode::Folder {
            key,
            name: name.clone(),
            category,
            is_root: false,
            subtitle: None,
            children,
        };
        if name == "Components" {
            components_folder = Some(folder);
        } else {
            nodes.push(folder);
        }
    }
    for file in files {
        nodes.push(TreeNode::File(file));
    }
    if let Some(components) = components_folder {
        nodes.push(components);
    }
    nodes
}

fn file_tree_segments(
    file: &ProjectFileInfo,
    project_root: &Path,
    category: CategoryKind,
) -> (Vec<String>, String, bool) {
    let raw = file.path.to_string_lossy();
    if let Some(component_path) = raw.strip_prefix("alchitry-component:/") {
        let mut parts: Vec<String> = component_path
            .split('/')
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect();
        let file_name = parts.pop().unwrap_or_else(|| component_path.to_owned());
        let mut folders = vec!["Components".to_owned()];
        folders.extend(parts);
        return (folders, file_name, false);
    }
    if let Some(virtual_name) = raw.strip_prefix("alchitry-string:/") {
        let file_name = Path::new(virtual_name)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(virtual_name)
            .to_owned();
        return (Vec::new(), file_name, false);
    }
    let is_local = file.path.starts_with(project_root);
    let relative = file.path.strip_prefix(project_root).unwrap_or(&file.path);
    let mut parts: Vec<String> = relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(value) => Some(value.to_string_lossy().into_owned()),
            Component::ParentDir => Some("..".to_owned()),
            _ => None,
        })
        .collect();
    if parts
        .first()
        .is_some_and(|first| first.eq_ignore_ascii_case(category.default_folder()))
    {
        parts.remove(0);
    }
    let file_name = parts
        .pop()
        .unwrap_or_else(|| relative.display().to_string());
    let read_only = matches!(file.role, FileRole::Library | FileRole::IpStub);
    let renamable = !read_only && is_local;
    (parts, file_name, renamable)
}

fn build_project_tree(session: &crate::project::ProjectSession) -> TreeNode {
    let project_root = session.info.path.parent().unwrap_or_else(|| Path::new("."));
    let mut sources = FolderBuilder::default();
    let mut constraints = FolderBuilder::default();
    let mut tests = FolderBuilder::default();
    let mut ip_stubs: HashMap<FileId, FileNodeData> = HashMap::new();

    for file in &session.info.files {
        if file.role == FileRole::IpStub {
            let name = file
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| file.path.display().to_string());
            ip_stubs.insert(
                file.id,
                FileNodeData {
                    id: file.id,
                    name,
                    read_only: true,
                    renamable: false,
                    deletable: false,
                },
            );
            continue;
        }
        let category = match file.role {
            FileRole::Test => CategoryKind::Testbenches,
            _ if file.language == Language::Acf => CategoryKind::Constraints,
            _ => CategoryKind::Sources,
        };
        let (folders, name, renamable) = file_tree_segments(file, project_root, category);
        let read_only = file.role == FileRole::Library;
        let node = FileNodeData {
            id: file.id,
            name,
            read_only,
            renamable,
            deletable: true,
        };
        let target = match category {
            CategoryKind::Sources => &mut sources,
            CategoryKind::Constraints => &mut constraints,
            CategoryKind::Testbenches => &mut tests,
        };
        insert_into_folder(target, &folders, node);
    }

    let mut root_children = vec![
        TreeNode::Folder {
            key: "group:Sources".to_owned(),
            name: CategoryKind::Sources.title().to_owned(),
            category: Some(CategoryKind::Sources),
            is_root: false,
            subtitle: None,
            children: finalize_folder("group:Sources", sources, Some(CategoryKind::Sources)),
        },
        TreeNode::Folder {
            key: "group:Constraints".to_owned(),
            name: CategoryKind::Constraints.title().to_owned(),
            category: Some(CategoryKind::Constraints),
            is_root: false,
            subtitle: None,
            children: finalize_folder(
                "group:Constraints",
                constraints,
                Some(CategoryKind::Constraints),
            ),
        },
        TreeNode::Folder {
            key: "group:Testbenches".to_owned(),
            name: CategoryKind::Testbenches.title().to_owned(),
            category: Some(CategoryKind::Testbenches),
            is_root: false,
            subtitle: None,
            children: finalize_folder("group:Testbenches", tests, Some(CategoryKind::Testbenches)),
        },
    ];

    if !session.info.ip_cores.is_empty() {
        let mut cores: Vec<(usize, &alchitry_project::IpCoreInfo)> =
            session.info.ip_cores.iter().enumerate().collect();
        cores.sort_by(|left, right| left.1.name.cmp(&right.1.name));
        let ip_children = cores
            .into_iter()
            .map(|(index, core)| TreeNode::IpCore {
                key: format!("ip:{index}:{}", core.name),
                name: core.name.clone(),
                stub: core.stub.and_then(|id| ip_stubs.get(&id).cloned()),
            })
            .collect();
        root_children.push(TreeNode::Folder {
            key: "group:IpCores".to_owned(),
            name: "IP Cores".to_owned(),
            category: None,
            is_root: false,
            subtitle: None,
            children: ip_children,
        });
    }

    TreeNode::Folder {
        key: "root".to_owned(),
        name: session.info.name.clone(),
        category: None,
        is_root: true,
        subtitle: Some(project_root.display().to_string()),
        children: root_children,
    }
}

/// Collects the keys of nodes that start collapsed: the "Components" folder
/// together with every folder nested inside it, plus each IP core that has a
/// stub file so the stub is hidden until the core is expanded.
fn collect_default_collapsed_keys(node: &TreeNode, keys: &mut HashSet<String>) {
    match node {
        TreeNode::Folder {
            key,
            name,
            children,
            ..
        } => {
            if name == "Components" || key.contains("/Components/") {
                keys.insert(key.clone());
            }
            for child in children {
                collect_default_collapsed_keys(child, keys);
            }
        }
        TreeNode::IpCore {
            key, stub: Some(_), ..
        } => {
            keys.insert(key.clone());
        }
        TreeNode::File(_) | TreeNode::IpCore { stub: None, .. } => {}
    }
}

fn severity_color(severity: Option<Severity>, default: Hsla, cx: &App) -> Hsla {
    match severity {
        Some(Severity::Error) => cx.theme().danger,
        Some(Severity::Warning) => cx.theme().warning,
        _ => default,
    }
}

fn build_new_file_menu(
    menu: gpui_kit::component::menu::PopupMenu,
    category: Option<CategoryKind>,
    action_context: FocusHandle,
) -> gpui_kit::component::menu::PopupMenu {
    let menu = menu.action_context(action_context);
    match category {
        Some(CategoryKind::Sources) => menu
            .menu("New Lucid File…", Box::new(NewLucidFile))
            .menu("New SystemVerilog File…", Box::new(NewSystemVerilogFile)),
        Some(CategoryKind::Constraints) => menu.menu("New ACF File…", Box::new(NewAcfFile)),
        Some(CategoryKind::Testbenches) => {
            menu.menu("New Python Testbench…", Box::new(NewPythonTestbench))
        }
        None => menu
            .menu("New Lucid File…", Box::new(NewLucidFile))
            .menu("New SystemVerilog File…", Box::new(NewSystemVerilogFile))
            .menu("New ACF File…", Box::new(NewAcfFile))
            .menu("New Python Testbench…", Box::new(NewPythonTestbench)),
    }
}

impl ProjectPanel {
    fn tree_item(
        &self,
        node: &TreeNode,
        file_severities: &HashMap<FileId, Severity>,
        active_file: Option<FileId>,
        cx: &mut Context<Self>,
    ) -> TreeItem<Self> {
        match node {
            TreeNode::Folder {
                key,
                name,
                category,
                is_root,
                subtitle,
                children,
            } => {
                let text_color = cx.theme().foreground;
                let category_copy = *category;
                let action_context = self.focus_handle.clone();
                let toggle_key = key.clone();
                let item =
                    TreeItem::branch(key.clone(), format!("project-folder-{key}"), name.clone())
                        .icons(IconName::FolderClosed, IconName::FolderOpen)
                        .text_color(text_color)
                        .large(*is_root)
                        .emphasized(*is_root)
                        .on_click(move |this: &mut ProjectPanel, _, _, cx| {
                            this.toggle_folder(&toggle_key, cx);
                        })
                        .children(
                            children.iter().map(|child| {
                                self.tree_item(child, file_severities, active_file, cx)
                            }),
                        )
                        .context_menu(move |menu| {
                            build_new_file_menu(menu, category_copy, action_context.clone())
                        });
                let item = if *is_root { item.no_icon() } else { item };
                if let Some(subtitle) = subtitle {
                    item.secondary_label(format!("- {subtitle}"), text_color.alpha(0.5))
                } else {
                    item
                }
            }
            TreeNode::File(file) => {
                let id = file.id;
                let is_dirty = self
                    .shared
                    .documents
                    .borrow()
                    .get(id)
                    .is_some_and(|document| document.dirty);
                let label = if is_dirty {
                    format!("{} *", file.name)
                } else {
                    file.name.clone()
                };
                let is_active = active_file == Some(id);
                let severity = file_severities.get(&id).copied();
                let default_color = cx.theme().foreground;
                let text_color = severity_color(severity, default_color, cx);
                let target_cell = self.context_target_file.clone();
                let action_context = self.focus_handle.clone();
                let shared = self.shared.clone();
                let renamable = file.renamable;
                let deletable = file.deletable;
                let read_only = file.read_only;
                TreeItem::leaf(
                    format!("project-file:{}", id.0),
                    format!("project-file-{}", id.0),
                    label,
                )
                .icon(IconName::File)
                .text_color(text_color)
                .selected(is_active)
                .aria_label(if is_active {
                    "Active project file"
                } else {
                    "Project file"
                })
                .on_click(move |this: &mut ProjectPanel, _, window, cx| {
                    *this.shared.active_file.borrow_mut() = Some(id);
                    let _ = this.shell.update(cx, |shell, cx| {
                        shell.open_file(id, window, cx);
                    });
                })
                .context_menu(move |menu| {
                    target_cell.set(Some(id));
                    let module_names = shared
                        .documents
                        .borrow()
                        .get(id)
                        .map(module_names_in_document)
                        .unwrap_or_default();
                    let delete_label = if read_only {
                        "Remove from Project"
                    } else {
                        "Delete…"
                    };
                    let mut menu = menu
                        .action_context(action_context.clone())
                        .menu("Open", Box::new(OpenContextFile));
                    if renamable || deletable {
                        menu = menu.separator().menu_with_enable(
                            "Rename…",
                            Box::new(RenameContextFile),
                            renamable,
                        );
                        if deletable {
                            menu = menu.menu(delete_label, Box::new(DeleteContextFile));
                        }
                    }
                    let mut menu = menu;
                    if !module_names.is_empty() {
                        menu = menu.separator();
                        for module in module_names {
                            menu = menu.menu(
                                format!("Create Testbench for {module}…"),
                                Box::new(CreateModuleTestbench {
                                    module: module.into(),
                                }),
                            );
                        }
                    }
                    menu.separator()
                        .menu("New Lucid File…", Box::new(NewLucidFile))
                        .menu("New SystemVerilog File…", Box::new(NewSystemVerilogFile))
                        .menu("New ACF File…", Box::new(NewAcfFile))
                        .menu("New Python Testbench…", Box::new(NewPythonTestbench))
                })
            }
            TreeNode::IpCore { key, name, stub } => {
                let text_color = cx.theme().foreground;
                if let Some(stub_file) = stub {
                    let action_context = self.focus_handle.clone();
                    let toggle_key = key.clone();
                    TreeItem::branch(key.clone(), format!("project-ip-core-{key}"), name.clone())
                        .icon(IconName::Cpu)
                        .text_color(text_color)
                        .on_click(move |this: &mut ProjectPanel, _, _, cx| {
                            this.toggle_folder(&toggle_key, cx);
                        })
                        .children([self.tree_item(
                            &TreeNode::File(stub_file.clone()),
                            file_severities,
                            active_file,
                            cx,
                        )])
                        .context_menu(move |menu| {
                            build_new_file_menu(menu, None, action_context.clone())
                        })
                } else {
                    TreeItem::leaf(key.clone(), format!("project-ip-core-{key}"), name.clone())
                        .icon(IconName::Cpu)
                        .text_color(text_color)
                }
            }
        }
    }

    fn tree_state_mut(&mut self) -> &mut TreeViewState {
        &mut self.tree_state
    }
}

impl Render for ProjectPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        self.render_count.set(self.render_count.get() + 1);
        let mut file_severities: HashMap<FileId, Severity> = HashMap::new();
        for diagnostic in self.shared.diagnostics.borrow().iter() {
            if !matches!(diagnostic.severity, Severity::Error | Severity::Warning) {
                continue;
            }
            file_severities
                .entry(diagnostic.file)
                .and_modify(|existing| {
                    if diagnostic.severity == Severity::Error {
                        *existing = Severity::Error;
                    }
                })
                .or_insert(diagnostic.severity);
        }
        let active_file = *self.shared.active_file.borrow();

        let session = self.shared.session.borrow();
        let mut content = div().flex().flex_col().gap_0p5().p_2().text_sm();
        if let Some(session) = session.as_ref() {
            let tree = build_project_tree(session);
            let mut default_collapsed = HashSet::new();
            collect_default_collapsed_keys(&tree, &mut default_collapsed);
            self.tree_state.seed_collapsed(default_collapsed);
            let item = self.tree_item(&tree, &file_severities, active_file, cx);
            content = content.child(
                TreeView::new("project-tree", vec![item], Self::tree_state_mut)
                    .indent_step(14.0)
                    .render(&self.tree_state, window, cx),
            );
        } else {
            content = content.child(
                div()
                    .p_2()
                    .text_color(cx.theme().muted_foreground)
                    .child("Open or create a project"),
            );
        }
        let has_project = session.is_some();
        drop(session);

        let action_context = self.focus_handle.clone();
        let scroll_area = div()
            .id("project-scroll-area")
            .size_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .child(content.flex_none().w_full().h_auto().min_h_full());
        let scroll_area = if has_project {
            div()
                .size_full()
                .context_menu(move |menu, _, _| {
                    build_new_file_menu(menu, None, action_context.clone())
                })
                .child(scroll_area.smooth_scroll(&self.scroll))
                .into_any_element()
        } else {
            scroll_area.smooth_scroll(&self.scroll).into_any_element()
        };
        div()
            .id("project-region")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_hidden()
            .relative()
            .bg(cx.theme().tab_active)
            .on_action(cx.listener(|this, _: &OpenContextFile, window, cx| {
                if let Some(id) = this.context_target_file.get() {
                    *this.shared.active_file.borrow_mut() = Some(id);
                    let _ = this.shell.update(cx, |shell, cx| {
                        shell.open_file(id, window, cx);
                    });
                }
            }))
            .on_action(cx.listener(|this, _: &RenameContextFile, window, cx| {
                if let Some(id) = this.context_target_file.get() {
                    let _ = this.shell.update(cx, |shell, cx| {
                        shell.start_rename_file(id, window, cx);
                    });
                }
            }))
            .on_action(cx.listener(|this, _: &DeleteContextFile, window, cx| {
                if let Some(id) = this.context_target_file.get() {
                    let _ = this.shell.update(cx, |shell, cx| {
                        shell.request_delete_file(id, window, cx);
                    });
                }
            }))
            .child(scroll_area)
            .vertical_scrollbar(self.scroll.scroll_handle())
            .test_support()
    }
}
