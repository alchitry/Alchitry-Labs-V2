use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet},
    path::{Component, Path},
    rc::Rc,
};

use alchitry_diagnostics::{FileId, Severity};
use alchitry_project::{FileRole, Language, ProjectFileInfo};
use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
        menu::ContextMenuExt,
        scroll::ScrollableElement,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    SharedWorkspace, SmoothScrollArea, SmoothScrollState, WorkspaceShell,
    actions::{NewAcfFile, NewLucidFile, NewPythonTestbench, NewSystemVerilogFile},
};

actions!(
    alchitry_project_tree,
    [OpenContextFile, RenameContextFile, DeleteContextFile]
);

pub(crate) struct ProjectPanel {
    pub(super) focus_handle: FocusHandle,
    pub(super) shared: SharedWorkspace,
    pub(super) shell: WeakEntity<WorkspaceShell>,
    pub(crate) scroll_handle: ScrollHandle,
    smooth_scroll: Rc<RefCell<SmoothScrollState>>,
    collapsed_folders: HashSet<String>,
    /// Keys whose default-collapsed state has already been seeded, so user
    /// toggles are not overwritten on subsequent renders.
    default_collapsed_applied: HashSet<String>,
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
            scroll_handle: ScrollHandle::new(),
            smooth_scroll: Rc::new(RefCell::new(SmoothScrollState::default())),
            collapsed_folders: HashSet::new(),
            default_collapsed_applied: HashSet::new(),
            context_target_file: Rc::new(Cell::new(None)),
            #[cfg(test)]
            render_count: Cell::new(0),
        }
    }

    pub(crate) fn reset_scroll(&self) {
        self.smooth_scroll.borrow_mut().reset();
        self.scroll_handle.set_offset(point(px(0.), px(0.)));
    }

    pub(crate) fn toggle_folder(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.collapsed_folders.remove(key) {
            self.collapsed_folders.insert(key.to_owned());
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn is_folder_collapsed(&self, key: &str) -> bool {
        self.collapsed_folders.contains(key)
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
            Self::Testbenches => "tests",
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
            children: finalize_folder("group:Sources", sources, Some(CategoryKind::Sources)),
        },
        TreeNode::Folder {
            key: "group:Constraints".to_owned(),
            name: CategoryKind::Constraints.title().to_owned(),
            category: Some(CategoryKind::Constraints),
            is_root: false,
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
            children: ip_children,
        });
    }

    TreeNode::Folder {
        key: "root".to_owned(),
        name: session.info.name.clone(),
        category: None,
        is_root: true,
        children: root_children,
    }
}

/// Collects the keys of nodes that start collapsed: the "Components" folder
/// together with every folder nested inside it, plus each IP core that has a
/// stub file so the stub is hidden until the core is expanded.
fn collect_default_collapsed_keys(node: &TreeNode, keys: &mut HashSet<String>) {
    match node {
        TreeNode::Folder {
            key, name, children, ..
        } => {
            if name == "Components" || key.contains("/Components/") {
                keys.insert(key.clone());
            }
            for child in children {
                collect_default_collapsed_keys(child, keys);
            }
        }
        TreeNode::IpCore { key, stub: Some(_), .. } => {
            keys.insert(key.clone());
        }
        TreeNode::File(_) | TreeNode::IpCore { stub: None, .. } => {}
    }
}

fn node_severity(node: &TreeNode, file_severities: &HashMap<FileId, Severity>) -> Option<Severity> {
    match node {
        TreeNode::File(file) => file_severities.get(&file.id).copied(),
        TreeNode::Folder { children, .. } => {
            let mut worst = None;
            for child in children {
                if let Some(severity) = node_severity(child, file_severities) {
                    worst = Some(match (worst, severity) {
                        (Some(Severity::Error), _) | (_, Severity::Error) => Severity::Error,
                        (Some(Severity::Warning), _) | (_, Severity::Warning) => Severity::Warning,
                        _ => severity,
                    });
                }
            }
            worst
        }
        TreeNode::IpCore { stub, .. } => stub
            .as_ref()
            .and_then(|file| file_severities.get(&file.id).copied()),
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
    fn render_tree_node(
        &self,
        node: &TreeNode,
        depth: usize,
        file_severities: &HashMap<FileId, Severity>,
        active_file: Option<FileId>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let indent = px((depth as f32) * 14.0);
        match node {
            TreeNode::Folder {
                key,
                name,
                category,
                is_root,
                children,
            } => {
                let collapsed = self.collapsed_folders.contains(key);
                let severity = node_severity(node, file_severities);
                let default_color = if *is_root {
                    cx.theme().foreground
                } else {
                    cx.theme().muted_foreground
                };
                let text_color = severity_color(severity, default_color, cx);
                let chevron = if collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                };
                let folder_icon = if collapsed {
                    IconName::FolderClosed
                } else {
                    IconName::FolderOpen
                };
                let toggle_key = key.clone();
                let category_copy = *category;
                let action_context = self.focus_handle.clone();

                let mut row = div()
                    .id(format!("project-folder-{key}"))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .w_full()
                    .pl(indent + px(6.))
                    .pr_2()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|style| style.bg(cx.theme().muted.alpha(0.5)))
                    .text_color(text_color)
                    .when(*is_root, |this| this.font_semibold())
                    .child(
                        Icon::new(chevron)
                            .xsmall()
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(Icon::new(folder_icon).xsmall().text_color(text_color))
                    .child(div().truncate().child(name.clone()))
                    .test_support()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_folder(&toggle_key, cx);
                    }))
                    .context_menu(move |menu, _, _| {
                        build_new_file_menu(menu, category_copy, action_context.clone())
                    });

                if !*is_root {
                    row = row.text_xs();
                }

                let mut elements = vec![row.into_any_element()];
                if !collapsed {
                    for child in children {
                        elements.extend(self.render_tree_node(
                            child,
                            depth + 1,
                            file_severities,
                            active_file,
                            cx,
                        ));
                    }
                }
                elements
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
                let default_color = if file.read_only {
                    cx.theme().muted_foreground
                } else {
                    cx.theme().foreground
                };
                let text_color = severity_color(severity, default_color, cx);
                let target_cell = self.context_target_file.clone();
                let action_context = self.focus_handle.clone();
                let renamable = file.renamable;
                let deletable = file.deletable;
                let read_only = file.read_only;

                let row = div()
                    .id(format!("project-file-{}", id.0))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .w_full()
                    .pl(indent + px(22.))
                    .pr_2()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .when(is_active, |this| this.bg(cx.theme().selection.alpha(0.35)))
                    .hover(|style| style.bg(cx.theme().muted.alpha(0.5)))
                    .text_color(text_color)
                    .child(Icon::new(IconName::File).xsmall().text_color(text_color))
                    .child(div().truncate().child(label))
                    .test_support()
                    .aria_label(if is_active {
                        "Active project file"
                    } else {
                        "Project file"
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        *this.shared.active_file.borrow_mut() = Some(id);
                        let _ = this.shell.update(cx, |shell, cx| {
                            shell.open_file(id, window, cx);
                        });
                    }))
                    .context_menu(move |menu, _, _| {
                        target_cell.set(Some(id));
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
                        menu.separator()
                            .menu("New Lucid File…", Box::new(NewLucidFile))
                            .menu("New SystemVerilog File…", Box::new(NewSystemVerilogFile))
                            .menu("New ACF File…", Box::new(NewAcfFile))
                            .menu("New Python Testbench…", Box::new(NewPythonTestbench))
                    });

                vec![row.into_any_element()]
            }
            TreeNode::IpCore { key, name, stub } => {
                let severity = node_severity(node, file_severities);
                let text_color = severity_color(severity, cx.theme().muted_foreground, cx);
                if let Some(stub_file) = stub {
                    let collapsed = self.collapsed_folders.contains(key);
                    let chevron = if collapsed {
                        IconName::ChevronRight
                    } else {
                        IconName::ChevronDown
                    };
                    let toggle_key = key.clone();
                    let action_context = self.focus_handle.clone();
                    let row = div()
                        .id(format!("project-ip-core-{key}"))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .w_full()
                        .pl(indent + px(6.))
                        .pr_2()
                        .py_1()
                        .rounded_sm()
                        .text_xs()
                        .cursor_pointer()
                        .hover(|style| style.bg(cx.theme().muted.alpha(0.5)))
                        .text_color(text_color)
                        .child(
                            Icon::new(chevron)
                                .xsmall()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(Icon::new(IconName::Cpu).xsmall().text_color(text_color))
                        .child(div().truncate().child(name.clone()))
                        .test_support()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_folder(&toggle_key, cx);
                        }))
                        .context_menu(move |menu, _, _| {
                            build_new_file_menu(menu, None, action_context.clone())
                        });
                    let mut elements = vec![row.into_any_element()];
                    if !collapsed {
                        elements.extend(self.render_tree_node(
                            &TreeNode::File(stub_file.clone()),
                            depth + 1,
                            file_severities,
                            active_file,
                            cx,
                        ));
                    }
                    elements
                } else {
                    let row = div()
                        .id(format!("project-ip-core-{key}"))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .w_full()
                        .pl(indent + px(22.))
                        .pr_2()
                        .py_1()
                        .text_xs()
                        .text_color(text_color)
                        .child(Icon::new(IconName::Cpu).xsmall().text_color(text_color))
                        .child(div().truncate().child(name.clone()))
                        .test_support();
                    vec![row.into_any_element()]
                }
            }
        }
    }
}

impl Render for ProjectPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            for key in default_collapsed {
                if self.default_collapsed_applied.insert(key.clone()) {
                    self.collapsed_folders.insert(key);
                }
            }
            for element in self.render_tree_node(&tree, 0, &file_severities, active_file, cx) {
                content = content.child(element);
            }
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
            .track_scroll(&self.scroll_handle)
            .child(content.flex_none().w_full().h_auto().min_h_full());
        let scroll_area = if has_project {
            scroll_area
                .context_menu(move |menu, _, _| {
                    build_new_file_menu(menu, None, action_context.clone())
                })
                .into_any_element()
        } else {
            scroll_area.into_any_element()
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
            .child(SmoothScrollArea::new(
                "smooth-scroll-project",
                &self.scroll_handle,
                &self.smooth_scroll,
                scroll_area,
            ))
            .vertical_scrollbar(&self.scroll_handle)
            .test_support()
    }
}
