mod hierarchy;
mod outline;
mod tree;

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
};

use alchitry_boards::FpgaFamily;
use alchitry_diagnostics::{FileId, Severity};
use alchitry_library::mig_project;
use alchitry_project::{FileRole, HierarchyLocation, Language};
use alchitry_sim::TestStatus;
use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
        menu::ContextMenuExt,
        resizable::{ResizableState, resizable_panel, v_resizable},
        scroll::ScrollableElement,
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::{
    services::{document::ExternalFileState, jobs::SimulationJobConfig},
    ui::{
        SmoothScrollExt, SmoothScrollHandle, TreeItem, TreeView, TreeViewState,
        sash_handle_appearance,
    },
    workspace::{
        SharedWorkspace, WorkspaceShell,
        actions::{
            CreateModuleTestbench, CreateSystemVerilogTestbench, ImportConstraintFiles,
            ImportFiles, ImportSourceFiles, NewAcfFile, NewLucidFile, NewPcfFile,
            NewPythonTestbench, NewSdcFile, NewSystemVerilogFile, NewSystemVerilogTestbench,
            NewXdcFile, OpenPinPlanner,
        },
        workflows::project::module_names_in_document,
    },
};

use hierarchy::{build_hierarchy_items, collect_default_collapsed_hierarchy_keys};
use outline::{OutlineCache, build_outline_items};
use tree::{CategoryKind, TreeNode, build_project_tree, collect_default_collapsed_keys};

actions!(
    alchitry_project_tree,
    [
        OpenContextFile,
        RunContextTestbench,
        RunAllTestbenches,
        RenameContextFile,
        DeleteContextFile,
        RegenerateContextIpCore,
        DeleteContextIpCore,
        RegenerateAllIpCores,
        SyncIpCores,
        OpenVivadoIpCatalog,
        GenerateMigCore,
        OpenHierarchyDefinition,
        GoToHierarchyInstantiation
    ]
);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SidebarMode {
    #[default]
    Files,
    Hierarchy,
}

pub(crate) struct ProjectPanel {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) shared: SharedWorkspace,
    pub(crate) shell: WeakEntity<WorkspaceShell>,
    pub(crate) scroll: SmoothScrollHandle,
    hierarchy_scroll: SmoothScrollHandle,
    pub(crate) outline_scroll: SmoothScrollHandle,
    mode: SidebarMode,
    tree_state: TreeViewState,
    hierarchy_tree_state: TreeViewState,
    outline_tree_state: TreeViewState,
    outline_collapsed: bool,
    outline_resizable: Entity<ResizableState>,
    outline_cache: Option<OutlineCache>,
    context_target_file: Rc<Cell<Option<FileId>>>,
    context_target_ip_core: Rc<RefCell<Option<String>>>,
    pub(super) context_hierarchy_definition: Rc<Cell<Option<HierarchyLocation>>>,
    pub(super) context_hierarchy_instantiation: Rc<Cell<Option<HierarchyLocation>>>,
    #[cfg(test)]
    render_count: Cell<usize>,
}

impl ProjectPanel {
    pub(crate) fn new(
        shared: SharedWorkspace,
        shell: WeakEntity<WorkspaceShell>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            shared,
            shell,
            scroll: SmoothScrollHandle::default(),
            hierarchy_scroll: SmoothScrollHandle::default(),
            outline_scroll: SmoothScrollHandle::default(),
            mode: SidebarMode::Files,
            tree_state: TreeViewState::default(),
            hierarchy_tree_state: TreeViewState::default(),
            outline_tree_state: TreeViewState::default(),
            outline_collapsed: false,
            outline_resizable: cx.new(|_| ResizableState::default()),
            outline_cache: None,
            context_target_file: Rc::new(Cell::new(None)),
            context_target_ip_core: Rc::new(RefCell::new(None)),
            context_hierarchy_definition: Rc::new(Cell::new(None)),
            context_hierarchy_instantiation: Rc::new(Cell::new(None)),
            #[cfg(test)]
            render_count: Cell::new(0),
        }
    }

    pub(crate) fn reset_scroll(&self) {
        self.scroll.reset_to_origin();
        self.hierarchy_scroll.reset_to_origin();
        self.outline_scroll.reset_to_origin();
    }

    pub(crate) fn set_mode(&mut self, mode: SidebarMode, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.mode = mode;
            cx.notify();
        }
    }

    pub(crate) fn toggle_outline(&mut self, cx: &mut Context<Self>) {
        self.outline_collapsed = !self.outline_collapsed;
        cx.notify();
    }

    pub(crate) fn toggle_folder(&mut self, key: &str, cx: &mut Context<Self>) {
        self.tree_state.toggle(key);
        cx.notify();
    }

    pub(super) fn toggle_hierarchy_node(&mut self, key: &str, cx: &mut Context<Self>) {
        self.hierarchy_tree_state.toggle(key);
        cx.notify();
    }

    pub(super) fn navigate_to_location(
        &self,
        file: FileId,
        offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        *self.shared.active_file.borrow_mut() = Some(file);
        let _ = self.shell.update(cx, |shell, cx| {
            shell.open_file_at_offset(file, offset, window, cx);
        });
    }

    #[cfg(test)]
    pub(crate) fn is_folder_collapsed(&self, key: &str) -> bool {
        self.tree_state.is_collapsed(key)
    }

    #[cfg(test)]
    pub(crate) fn mode(&self) -> SidebarMode {
        self.mode
    }

    #[cfg(test)]
    pub(crate) fn is_outline_collapsed(&self) -> bool {
        self.outline_collapsed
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

pub(super) fn severity_color(severity: Option<Severity>, default: Hsla, cx: &App) -> Hsla {
    match severity {
        Some(Severity::Error) => cx.theme().danger,
        Some(Severity::Warning) => cx.theme().warning,
        _ => default,
    }
}

fn add_native_constraint_menu_items(
    menu: gpui_kit::component::menu::PopupMenu,
    board_family: Option<FpgaFamily>,
) -> gpui_kit::component::menu::PopupMenu {
    match board_family {
        Some(FpgaFamily::Artix7) => menu.menu("New XDC File…", Box::new(NewXdcFile)),
        Some(FpgaFamily::Ice40) => menu
            .menu("New PCF File…", Box::new(NewPcfFile))
            .menu("New SDC File…", Box::new(NewSdcFile)),
        None => menu,
    }
}

fn build_new_file_menu(
    menu: gpui_kit::component::menu::PopupMenu,
    category: Option<CategoryKind>,
    board_family: Option<FpgaFamily>,
    action_context: FocusHandle,
) -> gpui_kit::component::menu::PopupMenu {
    let menu = menu.action_context(action_context);
    match category {
        Some(CategoryKind::Sources) => menu
            .menu("New Lucid File…", Box::new(NewLucidFile))
            .menu("New SystemVerilog File…", Box::new(NewSystemVerilogFile))
            .separator()
            .menu("Import Source Files…", Box::new(ImportSourceFiles)),
        Some(CategoryKind::Constraints) => add_native_constraint_menu_items(
            menu.menu("Open Pin Planner", Box::new(OpenPinPlanner))
                .separator()
                .menu("New ACF File…", Box::new(NewAcfFile)),
            board_family,
        )
        .separator()
        .menu("Import Constraint Files…", Box::new(ImportConstraintFiles)),
        Some(CategoryKind::Testbenches) => menu
            .menu("Run All Testbenches", Box::new(RunAllTestbenches))
            .separator()
            .menu("New Python Testbench…", Box::new(NewPythonTestbench))
            .menu(
                "New SystemVerilog Testbench…",
                Box::new(NewSystemVerilogTestbench),
            ),
        None => {
            let menu = menu
                .menu("New Lucid File…", Box::new(NewLucidFile))
                .menu("New SystemVerilog File…", Box::new(NewSystemVerilogFile))
                .menu("New ACF File…", Box::new(NewAcfFile));
            add_native_constraint_menu_items(menu, board_family)
                .menu("New Python Testbench…", Box::new(NewPythonTestbench))
                .menu(
                    "New SystemVerilog Testbench…",
                    Box::new(NewSystemVerilogTestbench),
                )
                .separator()
                .menu("Import Files…", Box::new(ImportFiles))
        }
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
                let is_ip_group = key == "group:IpCores";
                let action_context = self.focus_handle.clone();
                let shared = self.shared.clone();
                let toggle_key = key.clone();
                let item =
                    TreeItem::branch(key.clone(), format!("project-folder-{key}"), name.clone())
                        .icons(IconName::FolderClosed, IconName::FolderOpen)
                        .text_color(text_color)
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
                            if is_ip_group {
                                let (is_artix7, has_regenerable, supports_mig) = shared
                                    .session
                                    .borrow()
                                    .as_ref()
                                    .map(|session| {
                                        let board = session.info.board;
                                        let is_artix7 = board.is_some_and(|board| {
                                            board.family() == FpgaFamily::Artix7
                                        });
                                        let has_regenerable =
                                            session.info.ip_cores.iter().any(|core| {
                                                core.xci.as_ref().is_some_and(|path| path.is_file())
                                            });
                                        let supports_mig =
                                            board.is_some_and(|board| mig_project(board).is_some());
                                        (is_artix7, has_regenerable, supports_mig)
                                    })
                                    .unwrap_or((false, false, false));
                                menu.action_context(action_context.clone())
                                    .menu_with_enable(
                                        "Regenerate All IP Cores",
                                        Box::new(RegenerateAllIpCores),
                                        is_artix7 && has_regenerable,
                                    )
                                    .menu("Sync IP Cores from Disk", Box::new(SyncIpCores))
                                    .separator()
                                    .menu_with_enable(
                                        "Vivado IP Catalog",
                                        Box::new(OpenVivadoIpCatalog),
                                        is_artix7,
                                    )
                                    .menu_with_enable(
                                        "Generate MIG Core (DDR)",
                                        Box::new(GenerateMigCore),
                                        is_artix7 && supports_mig,
                                    )
                            } else {
                                let board_family = shared
                                    .session
                                    .borrow()
                                    .as_ref()
                                    .and_then(|session| session.info.board)
                                    .map(|board| board.family());
                                build_new_file_menu(
                                    menu,
                                    category_copy,
                                    board_family,
                                    action_context.clone(),
                                )
                            }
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
                let label = file.name.clone();
                let is_active = active_file == Some(id);
                let severity = file_severities.get(&id).copied();
                let default_color = cx.theme().foreground;
                let target_cell = self.context_target_file.clone();
                let action_context = self.focus_handle.clone();
                let shared = self.shared.clone();
                let renamable = file.renamable;
                let deletable = file.deletable;
                let read_only = file.read_only;
                let (is_deleted, test_badge) = shared
                    .documents
                    .borrow()
                    .get(id)
                    .map(|doc| {
                        let deleted = doc.external_state == ExternalFileState::DeletedOnDisk;
                        let badge = (doc.role == FileRole::Test)
                            .then(|| shared.simulation.borrow().file_status(&doc.path))
                            .flatten();
                        (deleted, badge)
                    })
                    .unwrap_or((false, None));
                let text_color = if is_deleted {
                    cx.theme().danger
                } else {
                    severity_color(severity, default_color, cx)
                };
                let icon = if is_deleted {
                    IconName::CircleAlert
                } else {
                    IconName::File
                };
                let aria_label = match (is_active, is_deleted) {
                    (true, true) => "Active missing project file",
                    (false, true) => "Missing project file",
                    (true, false) => "Active project file",
                    (false, false) => "Project file",
                };
                let item = TreeItem::leaf(
                    format!("project-file:{}", id.0),
                    format!("project-file-{}", id.0),
                    label,
                )
                .icon(icon)
                .text_color(text_color)
                .selected(is_active)
                .aria_label(aria_label)
                .on_click(move |this: &mut ProjectPanel, _, window, cx| {
                    *this.shared.active_file.borrow_mut() = Some(id);
                    let _ = this.shell.update(cx, |shell, cx| {
                        shell.open_file(id, window, cx);
                    });
                })
                .context_menu(move |menu| {
                    target_cell.set(Some(id));
                    let (module_names, is_runnable_test, is_deleted_now, is_acf) = shared
                        .documents
                        .borrow()
                        .get(id)
                        .map(|doc| {
                            let deleted = doc.external_state == ExternalFileState::DeletedOnDisk;
                            let runnable = !deleted
                                && doc.role == FileRole::Test
                                && matches!(
                                    doc.language,
                                    Language::Python | Language::SystemVerilog
                                );
                            let is_acf = !deleted && doc.language == Language::Acf;
                            let modules = if doc.role == FileRole::Test || deleted {
                                Vec::new()
                            } else {
                                module_names_in_document(doc)
                            };
                            (modules, runnable, deleted, is_acf)
                        })
                        .unwrap_or_default();
                    let delete_label = if read_only || is_deleted_now {
                        "Remove from Project"
                    } else {
                        "Delete…"
                    };
                    let mut menu = menu
                        .action_context(action_context.clone())
                        .menu("Open", Box::new(OpenContextFile));
                    if is_acf {
                        menu = menu.menu("Open Pin Planner", Box::new(OpenPinPlanner));
                    }
                    if is_runnable_test {
                        menu = menu.menu("Run Testbench", Box::new(RunContextTestbench));
                    }
                    if renamable || deletable {
                        menu = menu.separator().menu_with_enable(
                            "Rename…",
                            Box::new(RenameContextFile),
                            renamable && !is_deleted_now,
                        );
                        if deletable {
                            menu = menu.menu(delete_label, Box::new(DeleteContextFile));
                        }
                    }
                    let mut menu = menu;
                    if !module_names.is_empty() {
                        menu = menu.separator();
                        for module in module_names {
                            menu = menu
                                .menu(
                                    format!("Create Python Testbench for {module}…"),
                                    Box::new(CreateModuleTestbench {
                                        module: module.clone().into(),
                                    }),
                                )
                                .menu(
                                    format!("Create SystemVerilog Testbench for {module}…"),
                                    Box::new(CreateSystemVerilogTestbench {
                                        module: module.into(),
                                    }),
                                );
                        }
                    }
                    let board_family = shared
                        .session
                        .borrow()
                        .as_ref()
                        .and_then(|session| session.info.board)
                        .map(|board| board.family());
                    let menu = menu
                        .separator()
                        .menu("New Lucid File…", Box::new(NewLucidFile))
                        .menu("New SystemVerilog File…", Box::new(NewSystemVerilogFile))
                        .menu("New ACF File…", Box::new(NewAcfFile));
                    add_native_constraint_menu_items(menu, board_family)
                        .menu("New Python Testbench…", Box::new(NewPythonTestbench))
                        .menu(
                            "New SystemVerilog Testbench…",
                            Box::new(NewSystemVerilogTestbench),
                        )
                        .separator()
                        .menu("Import Files…", Box::new(ImportFiles))
                });
                if is_deleted {
                    item.secondary_label("(missing)", cx.theme().danger)
                } else {
                    match test_badge {
                        Some(TestStatus::Passed | TestStatus::ExpectedFailure) => {
                            item.secondary_label("✓", cx.theme().success)
                        }
                        Some(TestStatus::Failed | TestStatus::Errored) => {
                            item.secondary_label("✕", cx.theme().danger)
                        }
                        _ => item,
                    }
                }
            }
            TreeNode::IpCore {
                key,
                name,
                stub,
                xci_file,
                has_xci,
                status_note,
            } => {
                let severity = xci_file.and_then(|id| file_severities.get(&id).copied());
                let text_color = if status_note.is_some() {
                    cx.theme().danger
                } else {
                    severity_color(severity, cx.theme().foreground, cx)
                };
                let target_ip_cell = self.context_target_ip_core.clone();
                let action_context = self.focus_handle.clone();
                let shared = self.shared.clone();
                let core_name = name.clone();
                let has_xci = *has_xci;
                let item = if let Some(stub_file) = stub {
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
                } else {
                    TreeItem::leaf(key.clone(), format!("project-ip-core-{key}"), name.clone())
                        .icon(IconName::Cpu)
                        .text_color(text_color)
                };
                let item = if let Some(note) = status_note {
                    item.secondary_label(*note, cx.theme().danger)
                } else {
                    item
                };
                item.context_menu(move |menu| {
                    *target_ip_cell.borrow_mut() = Some(core_name.clone());
                    let is_artix7 = shared
                        .session
                        .borrow()
                        .as_ref()
                        .and_then(|session| session.info.board)
                        .is_some_and(|board| board.family() == FpgaFamily::Artix7);
                    menu.action_context(action_context.clone())
                        .menu_with_enable(
                            "Regenerate IP Core",
                            Box::new(RegenerateContextIpCore),
                            is_artix7 && has_xci,
                        )
                        .menu("Delete IP Core…", Box::new(DeleteContextIpCore))
                        .separator()
                        .menu("Sync IP Cores from Disk", Box::new(SyncIpCores))
                })
            }
        }
    }

    fn defer_shell(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut WorkspaceShell, &mut Window, &mut Context<WorkspaceShell>) + 'static,
    ) {
        let shell = self.shell.clone();
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| action(shell, window, cx));
        });
    }

    fn tree_state_mut(&mut self) -> &mut TreeViewState {
        &mut self.tree_state
    }

    fn hierarchy_tree_state_mut(&mut self) -> &mut TreeViewState {
        &mut self.hierarchy_tree_state
    }

    fn outline_tree_state_mut(&mut self) -> &mut TreeViewState {
        &mut self.outline_tree_state
    }

    fn render_mode_switcher(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let active_mode = self.mode;
        let segment = |id: &'static str, label: &'static str, mode: SidebarMode| {
            let selected = active_mode == mode;
            div()
                .id(id)
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .px_2()
                .py_1()
                .rounded_sm()
                .text_xs()
                .cursor_pointer()
                .when(selected, |this| {
                    this.bg(theme.tab_active)
                        .text_color(theme.foreground)
                        .font_semibold()
                })
                .when(!selected, |this| {
                    this.text_color(theme.muted_foreground)
                        .hover(|style| style.text_color(theme.foreground))
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_mode(mode, cx);
                }))
                .test_support()
                .child(label)
        };

        div()
            .flex_none()
            .w_full()
            .px_2()
            .py_1p5()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.tab_active)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_0p5()
                    .p_0p5()
                    .rounded_sm()
                    .bg(theme.muted)
                    .child(segment("project-mode-files", "Files", SidebarMode::Files))
                    .child(segment(
                        "project-mode-hierarchy",
                        "Hierarchy",
                        SidebarMode::Hierarchy,
                    )),
            )
            .into_any_element()
    }

    fn render_files_pane(
        &mut self,
        file_severities: &HashMap<FileId, Severity>,
        active_file: Option<FileId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let session = self.shared.session.borrow();
        let mut content = div().flex().flex_col().gap_0p5().p_2().text_sm();
        if let Some(session) = session.as_ref() {
            let tree = build_project_tree(session);
            let mut default_collapsed = HashSet::new();
            collect_default_collapsed_keys(&tree, &mut default_collapsed);
            self.tree_state.seed_collapsed(default_collapsed);
            let item = self.tree_item(&tree, file_severities, active_file, cx);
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
        let board_family = session
            .as_ref()
            .and_then(|session| session.info.board)
            .map(|board| board.family());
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
        let scroll_body = if has_project {
            div()
                .size_full()
                .context_menu(move |menu, _, _| {
                    build_new_file_menu(menu, None, board_family, action_context.clone())
                })
                .child(scroll_area.smooth_scroll(&self.scroll))
                .into_any_element()
        } else {
            scroll_area.smooth_scroll(&self.scroll).into_any_element()
        };

        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .child(scroll_body)
            .vertical_scrollbar(self.scroll.scroll_handle())
            .into_any_element()
    }

    fn render_hierarchy_pane(
        &mut self,
        file_severities: &HashMap<FileId, Severity>,
        active_file: Option<FileId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_project = self.shared.session.borrow().is_some();
        let mut content = div().flex().flex_col().gap_0p5().p_2().text_sm();
        if !has_project {
            content = content.child(
                div()
                    .p_2()
                    .text_color(cx.theme().muted_foreground)
                    .child("Open or create a project"),
            );
        } else {
            let hierarchy = self.shared.hierarchy.borrow().clone();
            let mut default_collapsed = HashSet::new();
            collect_default_collapsed_hierarchy_keys(&hierarchy, &mut default_collapsed);
            self.hierarchy_tree_state.seed_collapsed(default_collapsed);
            let items = build_hierarchy_items(self, &hierarchy, file_severities, active_file, cx);
            if items.is_empty() {
                content = content.child(
                    div()
                        .p_2()
                        .text_color(cx.theme().muted_foreground)
                        .child("No modules found in project"),
                );
            } else {
                content = content.child(
                    TreeView::new("hierarchy-tree", items, Self::hierarchy_tree_state_mut)
                        .indent_step(14.0)
                        .render(&self.hierarchy_tree_state, window, cx),
                );
            }
        }

        let scroll_area = div()
            .id("hierarchy-scroll-area")
            .size_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .child(content.flex_none().w_full().h_auto().min_h_full());

        div()
            .id("project-hierarchy-view")
            .test_support()
            .size_full()
            .relative()
            .overflow_hidden()
            .child(scroll_area.smooth_scroll(&self.hierarchy_scroll))
            .vertical_scrollbar(self.hierarchy_scroll.scroll_handle())
            .into_any_element()
    }

    fn render_outline_section(
        &mut self,
        active_file: Option<FileId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active_doc = active_file.and_then(|id| self.shared.documents.borrow().get(id).cloned());
        let active_file_name = active_doc.as_ref().and_then(|doc| {
            doc.path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        });
        let collapsed = self.outline_collapsed;
        let chevron = if collapsed {
            IconName::ChevronRight
        } else {
            IconName::ChevronDown
        };
        let theme = cx.theme();
        let header = div()
            .id("project-outline-toggle")
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .w_full()
            .px_2()
            .py_1()
            .border_t_1()
            .when(!collapsed, |this| this.border_b_1())
            .border_color(theme.border)
            .bg(theme.title_bar)
            .cursor_pointer()
            .hover(|style| style.bg(theme.muted))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                this.toggle_outline(cx);
            }))
            .test_support()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .flex_none()
                    .child(
                        Icon::new(chevron)
                            .small()
                            .text_color(theme.muted_foreground),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(theme.foreground)
                            .child("Outline"),
                    ),
            )
            .when_some(active_file_name, |this, file_name| {
                this.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_right()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(file_name),
                )
            });

        if collapsed {
            return header.into_any_element();
        }

        let mut content = div().flex().flex_col().gap_0p5().p_1p5().text_sm();
        if let Some(doc) = active_doc.as_ref() {
            let outline_items = OutlineCache::get_or_update(&mut self.outline_cache, doc).to_vec();
            if outline_items.is_empty() {
                content = content.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("No symbols in this file"),
                );
            } else {
                let items = build_outline_items(doc.id, &outline_items, cx);
                content = content.child(
                    TreeView::new("outline-tree", items, Self::outline_tree_state_mut)
                        .indent_step(12.0)
                        .compact(true)
                        .render(&self.outline_tree_state, window, cx),
                );
            }
        } else {
            content = content.child(
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("Open a file to view outline"),
            );
        }

        let scroll_area = div()
            .id("outline-scroll-area")
            .size_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .child(content.flex_none().w_full().h_auto().min_h_full());

        div()
            .id("project-outline-section")
            .test_support()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .relative()
                    .overflow_hidden()
                    .child(scroll_area.smooth_scroll(&self.outline_scroll))
                    .vertical_scrollbar(self.outline_scroll.scroll_handle()),
            )
            .into_any_element()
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

        let mode_switcher = self.render_mode_switcher(cx);
        let primary_pane = match self.mode {
            SidebarMode::Files => self.render_files_pane(&file_severities, active_file, window, cx),
            SidebarMode::Hierarchy => {
                self.render_hierarchy_pane(&file_severities, active_file, window, cx)
            }
        };
        let outline_section = self.render_outline_section(active_file, window, cx);

        let body = if self.outline_collapsed {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(div().flex_1().min_h_0().w_full().child(primary_pane))
                .child(outline_section)
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(
                    v_resizable("project-panel-vertical")
                        .with_state(&self.outline_resizable)
                        .with_handle_appearance(sash_handle_appearance())
                        .child(resizable_panel().child(primary_pane))
                        .child(
                            resizable_panel()
                                .size(px(185.0))
                                .size_range(px(80.0)..px(480.0))
                                .child(outline_section),
                        ),
                )
                .into_any_element()
        };

        div()
            .id("project-region")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(cx.theme().tab_active)
            .on_action(cx.listener(|this, _: &OpenContextFile, window, cx| {
                if let Some(id) = this.context_target_file.get() {
                    *this.shared.active_file.borrow_mut() = Some(id);
                    this.defer_shell(window, cx, move |shell, window, cx| {
                        shell.open_file(id, window, cx);
                    });
                }
            }))
            .on_action(
                cx.listener(|this, _: &OpenHierarchyDefinition, window, cx| {
                    if let Some(target) = this.context_hierarchy_definition.get() {
                        *this.shared.active_file.borrow_mut() = Some(target.file);
                        let offset = usize::from(target.range.start());
                        this.defer_shell(window, cx, move |shell, window, cx| {
                            shell.open_file_at_offset(target.file, offset, window, cx);
                        });
                    }
                }),
            )
            .on_action(
                cx.listener(|this, _: &GoToHierarchyInstantiation, window, cx| {
                    if let Some(target) = this.context_hierarchy_instantiation.get() {
                        *this.shared.active_file.borrow_mut() = Some(target.file);
                        let offset = usize::from(target.range.start());
                        this.defer_shell(window, cx, move |shell, window, cx| {
                            shell.open_file_at_offset(target.file, offset, window, cx);
                        });
                    }
                }),
            )
            .on_action(cx.listener(|this, _: &RunContextTestbench, window, cx| {
                if let Some(id) = this.context_target_file.get()
                    && let Some(path) = this
                        .shared
                        .documents
                        .borrow()
                        .get(id)
                        .map(|doc| doc.path.clone())
                {
                    let simulator = this.shared.simulation.borrow().preferred_simulator;
                    this.defer_shell(window, cx, move |shell, window, cx| {
                        shell.start_simulation_with_config(
                            SimulationJobConfig::for_file(path).with_simulator(simulator),
                            window,
                            cx,
                        );
                    });
                }
            }))
            .on_action(cx.listener(|this, _: &RunAllTestbenches, window, cx| {
                let simulator = this.shared.simulation.borrow().preferred_simulator;
                this.defer_shell(window, cx, move |shell, window, cx| {
                    shell.start_simulation_with_config(
                        SimulationJobConfig::all().with_simulator(simulator),
                        window,
                        cx,
                    );
                });
            }))
            .on_action(cx.listener(|this, _: &RenameContextFile, window, cx| {
                if let Some(id) = this.context_target_file.get() {
                    this.defer_shell(window, cx, move |shell, window, cx| {
                        shell.start_rename_file(id, window, cx);
                    });
                }
            }))
            .on_action(cx.listener(|this, _: &DeleteContextFile, window, cx| {
                if let Some(id) = this.context_target_file.get() {
                    this.defer_shell(window, cx, move |shell, window, cx| {
                        shell.request_delete_file(id, window, cx);
                    });
                }
            }))
            .on_action(
                cx.listener(|this, _: &RegenerateContextIpCore, window, cx| {
                    let target = this.context_target_ip_core.borrow().clone();
                    if let Some(name) = target {
                        this.defer_shell(window, cx, move |shell, window, cx| {
                            shell.regenerate_ip_core(&name, window, cx);
                        });
                    }
                }),
            )
            .on_action(cx.listener(|this, _: &DeleteContextIpCore, window, cx| {
                let target = this.context_target_ip_core.borrow().clone();
                if let Some(name) = target {
                    this.defer_shell(window, cx, move |shell, window, cx| {
                        shell.request_delete_ip_core(name, window, cx);
                    });
                }
            }))
            .on_action(cx.listener(|this, _: &RegenerateAllIpCores, window, cx| {
                this.defer_shell(window, cx, |shell, window, cx| {
                    shell.regenerate_all_ip_cores(window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &SyncIpCores, window, cx| {
                this.defer_shell(window, cx, |shell, window, cx| {
                    shell.sync_ip_cores(window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &OpenVivadoIpCatalog, window, cx| {
                this.defer_shell(window, cx, |shell, window, cx| {
                    shell.open_vivado_ip_catalog(window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &GenerateMigCore, window, cx| {
                this.defer_shell(window, cx, |shell, window, cx| {
                    shell.request_mig_core(window, cx);
                });
            }))
            .child(mode_switcher)
            .child(body)
            .test_support()
    }
}
