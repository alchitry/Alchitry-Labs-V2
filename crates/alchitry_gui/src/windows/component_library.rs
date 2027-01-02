use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    ops::Range as ByteRange,
    path::Path,
    rc::Rc,
    sync::OnceLock,
};

use alchitry_boards::Board;
use alchitry_library::{ComponentLibrary, LibraryComponent};
use alchitry_lsp::lsp_convert::{LineIndex, to_lsp_inlay_hint};
use alchitry_project::{FileRole, ProjectInfo, Workspace};
use gpui_kit::{
    base::{
        StyledExt, TestSupportExt,
        input::{InlayHintProvider, Rope},
    },
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        input::{Editor, EditorState, InputEvent, InputState, TabSize},
        resizable::{ResizableState, h_resizable, resizable_panel},
        scroll::ScrollableElement,
    },
    prelude::FluentBuilder as _,
    *,
};
use lsp_types::InlayHint;
use text_size::{TextRange, TextSize};

use crate::{
    language::highlighter_factory,
    panels::{code_editor_style, code_gutter_style},
    ui::{
        AlchitryDialogOptions, EditorChrome, LabsButtonExt, MultiSliderOption, SmoothEditorScroll,
        SmoothScrollEditor, SmoothScrollExt, SmoothScrollHandle, TreeItem, TreeView, TreeViewState,
        dialog_footer, form_error, icon_button, multi_slider, primary_button,
        sash_handle_appearance, secondary_button, smooth_vertical_scroll_region, text_input,
    },
    workspace::WorkspaceShell,
};

use super::component_signature::{ModuleSignature, PortDirection, parse_component_signature};

static BUILTIN_COMPONENT_CATALOG: OnceLock<Vec<LibraryComponent>> = OnceLock::new();

fn builtin_component_catalog() -> &'static [LibraryComponent] {
    BUILTIN_COMPONENT_CATALOG
        .get_or_init(|| {
            ComponentLibrary::default()
                .catalog()
                .into_iter()
                .filter(|item| !item.component.internal)
                .collect()
        })
        .as_slice()
}

pub(crate) fn component_catalog_for(library: &ComponentLibrary) -> Vec<LibraryComponent> {
    if library.component_directories().is_empty() {
        builtin_component_catalog().to_vec()
    } else {
        library
            .catalog()
            .into_iter()
            .filter(|item| !item.component.internal)
            .collect()
    }
}

pub(crate) fn warm_component_catalog() {
    std::thread::spawn(|| {
        let _ = builtin_component_catalog();
    });
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DetailTab {
    #[default]
    Overview,
    Source,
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
    search_input: Entity<InputState>,
    _search_subscription: Subscription,
    saved_collapsed: Option<HashSet<String>>,
    tree_state: TreeViewState,
    selected: Option<String>,
    selected_signature: Option<ModuleSignature>,
    active_tab: DetailTab,
    source_editor: Entity<EditorState>,
    source_scroll: SmoothEditorScroll,
    tree_scroll: SmoothScrollHandle,
    detail_scroll: SmoothScrollHandle,
    params_table_scroll: SmoothScrollHandle,
    ports_table_scroll: SmoothScrollHandle,
    split_state: Entity<ResizableState>,
    error: Option<String>,
}

struct ComponentPreviewInlayHintProvider {
    board: Option<Board>,
}

impl InlayHintProvider for ComponentPreviewInlayHintProvider {
    fn inlay_hints(
        &self,
        text: &Rope,
        range: ByteRange<usize>,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<Vec<InlayHint>>> {
        let text = text.to_string();
        if !text.contains("hls") {
            return Task::ready(Ok(Vec::new()));
        }
        let board = self.board;
        let text_range = TextRange::new(
            TextSize::from(range.start.min(u32::MAX as usize) as u32),
            TextSize::from(range.end.min(u32::MAX as usize) as u32),
        );
        cx.background_executor().spawn(async move {
            let mut workspace = Workspace::new_empty();
            workspace.set_board(board);
            let Ok(file_id) =
                workspace.upsert_file("component.luc", text.clone(), FileRole::Library)
            else {
                return Ok(Vec::new());
            };
            let hints = workspace.inlay_hints(file_id, Some(text_range));
            let index = LineIndex::new(&text);
            Ok(hints
                .iter()
                .map(|hint| to_lsp_inlay_hint(&index, hint))
                .collect())
        })
    }
}

impl ComponentLibraryWindow {
    #[allow(clippy::too_many_arguments)]
    fn new(
        shell: WeakEntity<WorkspaceShell>,
        main_window: AnyWindowHandle,
        catalog: Vec<LibraryComponent>,
        installed: HashSet<String>,
        board: Option<Board>,
        project_open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut tree_state = TreeViewState::default();
        for path in &installed {
            tree_state.set_checked_leaf(path.clone(), true);
        }
        tree_state.seed_collapsed(category_keys_for_components(catalog.iter()));

        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search components…"));
        search_input.update(cx, |input, cx| {
            input.focus(window, cx);
        });
        let search_subscription = cx.subscribe(
            &search_input,
            |this: &mut Self, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.on_search_changed(cx);
                }
            },
        );

        let source_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("lucid")
                .searchable(false)
                .line_number(true)
                .folding(true)
                .indent_guides(true)
                .soft_wrap(false)
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                })
        });
        let inlay_hint_provider = Rc::new(ComponentPreviewInlayHintProvider { board });
        source_editor.update(cx, |state, cx| {
            state.set_highlighter_factory(highlighter_factory(), cx);
            state.set_highlighter("lucid", cx);
            state.lsp_mut().inlay_hint_provider = Some(inlay_hint_provider);
        });
        let source_scroll = SmoothEditorScroll::new(&source_editor);

        Self {
            shell,
            main_window,
            catalog,
            installed,
            project_open,
            search_input,
            _search_subscription: search_subscription,
            saved_collapsed: None,
            tree_state,
            selected: None,
            selected_signature: None,
            active_tab: DetailTab::Overview,
            source_editor,
            source_scroll,
            tree_scroll: SmoothScrollHandle::default(),
            detail_scroll: SmoothScrollHandle::default(),
            params_table_scroll: SmoothScrollHandle::default(),
            ports_table_scroll: SmoothScrollHandle::default(),
            split_state: cx.new(|_| ResizableState::default()),
            error: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn source_editor(&self) -> &Entity<EditorState> {
        &self.source_editor
    }

    #[cfg(test)]
    pub(crate) fn params_table_scroll(&self) -> &SmoothScrollHandle {
        &self.params_table_scroll
    }

    #[cfg(test)]
    pub(crate) fn ports_table_scroll(&self) -> &SmoothScrollHandle {
        &self.ports_table_scroll
    }

    #[cfg(test)]
    pub(crate) fn split_state(&self) -> &Entity<ResizableState> {
        &self.split_state
    }

    fn tree_state_mut(&mut self) -> &mut TreeViewState {
        &mut self.tree_state
    }

    fn search_query(&self, cx: &App) -> String {
        self.search_input.read(cx).value().to_string()
    }

    fn on_search_changed(&mut self, cx: &mut Context<Self>) {
        let query = self.search_query(cx);
        let trimmed = query.trim();
        if trimmed.is_empty() {
            if let Some(saved) = self.saved_collapsed.take() {
                self.tree_state.restore_collapsed(saved);
            }
        } else {
            if self.saved_collapsed.is_none() {
                self.saved_collapsed = Some(self.tree_state.snapshot_collapsed());
            }
            let matching = filter_components(&self.catalog, trimmed);
            let matching_categories = category_keys_for_components(matching.into_iter());
            self.tree_state.expand_keys(matching_categories);
        }
        self.tree_scroll.reset_to_origin();
        cx.notify();
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input.update(cx, |input, cx| {
            input.set_value(String::new(), window, cx);
            input.focus(window, cx);
        });
        self.on_search_changed(cx);
    }

    fn select_component(&mut self, file: String, window: &mut Window, cx: &mut Context<Self>) {
        let changed = self.selected.as_deref() != Some(file.as_str());
        self.selected = Some(file.clone());
        let component = self.catalog.iter().find(|component| component.file == file);
        self.selected_signature = component
            .and_then(|entry| parse_component_signature(&entry.file, &entry.component.text));
        if changed {
            self.detail_scroll.reset_to_origin();
            self.params_table_scroll.reset_to_origin();
            self.ports_table_scroll.reset_to_origin();
            if let Some(entry) = component {
                let lang = language_id_for_file(&entry.file);
                let text = entry.component.text.clone();
                self.source_editor.update(cx, |state, cx| {
                    state.set_highlighter(lang, cx);
                    state.set_value(text, window, cx);
                });
            }
        }
        cx.notify();
    }

    fn set_active_tab(&mut self, tab: DetailTab, cx: &mut Context<Self>) {
        if self.active_tab != tab {
            self.active_tab = tab;
            cx.notify();
        }
    }

    fn tree_items(
        &self,
        components: &[&LibraryComponent],
        collapsed: &mut Vec<String>,
        cx: &Context<Self>,
    ) -> Vec<TreeItem<Self>> {
        let mut root = ComponentTreeNode::default();
        for component in components {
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

    fn render_details(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let component = self
            .selected
            .as_deref()
            .and_then(|path| self.catalog.iter().find(|component| component.file == path));
        let theme = cx.theme().clone();

        let Some(component) = component else {
            return div()
                .size_full()
                .min_w_0()
                .min_h_0()
                .p_4()
                .child(div().text_sm().text_color(theme.muted_foreground).child(
                    "Select a component to view its description, parameters, ports, and source.",
                ))
                .into_any_element();
        };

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
            .text_sm()
            .font_medium()
            .text_color(if is_user {
                theme.foreground
            } else {
                theme.muted_foreground
            })
            .child(source_label);

        let path_subtitle = if is_user {
            component.component.path.clone()
        } else {
            component.file.clone()
        };

        let view = cx.weak_entity();
        let tab_slider = multi_slider(
            "component-tab-slider",
            vec![
                MultiSliderOption::new(DetailTab::Overview, "Overview", "component-tab-overview"),
                MultiSliderOption::new(DetailTab::Source, "Source", "component-tab-source"),
            ],
            self.active_tab,
            window,
            cx,
            move |tab, _window, cx| {
                let _ = view.update(cx, |this, cx| this.set_active_tab(tab, cx));
            },
        );

        let header = div()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .pt_4()
            .pb_3()
            .border_b_1()
            .border_color(theme.border)
            .child(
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
            )
            .child(
                div()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.muted_foreground)
                    .child(path_subtitle),
            )
            .child(div().flex().items_center().child(tab_slider));

        let body = match self.active_tab {
            DetailTab::Overview => {
                let overview = self.render_overview_tab(component, cx);
                smooth_vertical_scroll_region(
                    "component-library-details-region",
                    "component-library-details-scroll",
                    &self.detail_scroll,
                    overview,
                )
                .flex_1()
                .min_w_0()
                .min_h_0()
                .into_any_element()
            }
            DetailTab::Source => self.render_source_tab(component, cx).into_any_element(),
        };

        div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(header)
            .child(body)
            .into_any_element()
    }

    fn render_overview_tab(
        &self,
        component: &LibraryComponent,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let mono_font_family = theme.mono_font_family.clone();

        let mut content = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_4()
            .p_4()
            .child(
                div()
                    .text_sm()
                    .when(component.component.description.is_empty(), |this| {
                        this.text_color(theme.muted_foreground)
                    })
                    .child(if component.component.description.is_empty() {
                        "No description available.".to_owned()
                    } else {
                        component.component.description.clone()
                    }),
            );

        if let Some(signature) = &self.selected_signature {
            if !signature.params.is_empty() {
                let param_col_width = mono_column_width(
                    140.0,
                    signature
                        .params
                        .iter()
                        .map(|param| param.name.chars().count())
                        .max()
                        .unwrap_or(0)
                        .max("Parameter".len()),
                );
                let default_col_width = mono_column_width(
                    90.0,
                    signature
                        .params
                        .iter()
                        .map(|param| param.default.as_deref().unwrap_or("-").chars().count())
                        .max()
                        .unwrap_or(0)
                        .max("Default".len()),
                );

                let mut table_content = div().flex_none().min_w_full().flex().flex_col().child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_1p5()
                        .bg(theme.muted.alpha(0.5))
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground)
                        .child(
                            div()
                                .w(px(param_col_width))
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .child("Parameter"),
                        )
                        .child(
                            div()
                                .w(px(default_col_width))
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .child("Default"),
                        )
                        .child(
                            div()
                                .flex_grow(1.0)
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .child("Constraint"),
                        ),
                );

                for (idx, param) in signature.params.iter().enumerate() {
                    let default_text = param.default.as_deref().unwrap_or("-").to_owned();
                    let default_color = if param.default.is_some() {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    };
                    let constraint_text = param.constraint.as_deref().unwrap_or("-").to_owned();
                    table_content = table_content.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .py_1p5()
                            .border_t_1()
                            .border_color(theme.border)
                            .text_xs()
                            .font_family(mono_font_family.clone())
                            .child(
                                div()
                                    .w(px(param_col_width))
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .font_semibold()
                                    .child(param.name.clone()),
                            )
                            .child(
                                div()
                                    .id(format!("component-param-default-{idx}"))
                                    .test_support()
                                    .aria_label(default_text.clone())
                                    .w(px(default_col_width))
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_color(default_color)
                                    .child(default_text),
                            )
                            .child(
                                div()
                                    .id(format!("component-param-constraint-{idx}"))
                                    .test_support()
                                    .aria_label(constraint_text.clone())
                                    .flex_grow(1.0)
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_color(theme.muted_foreground)
                                    .child(constraint_text),
                            ),
                    );
                }

                let table = render_horizontal_scroll_table(
                    "component-parameters-table",
                    "component-parameters-table-scroll",
                    &self.params_table_scroll,
                    table_content,
                    theme.border,
                    theme.radius,
                );

                content = content.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            div()
                                .text_sm()
                                .font_medium()
                                .child(format!("Parameters ({})", signature.params.len())),
                        )
                        .child(table),
                );
            }

            if !signature.ports.is_empty() {
                let dir_col_width = mono_column_width(
                    74.0,
                    signature
                        .ports
                        .iter()
                        .map(|port| port.direction.label().chars().count() + 1)
                        .max()
                        .unwrap_or(0),
                );
                let port_col_width = mono_column_width(
                    150.0,
                    signature
                        .ports
                        .iter()
                        .map(|port| port.name.chars().count())
                        .max()
                        .unwrap_or(0)
                        .max("Port".len()),
                );

                let mut table_content = div().flex_none().min_w_full().flex().flex_col().child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_1p5()
                        .bg(theme.muted.alpha(0.5))
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground)
                        .child(
                            div()
                                .w(px(dir_col_width))
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .child("Direction"),
                        )
                        .child(
                            div()
                                .w(px(port_col_width))
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .child("Port"),
                        )
                        .child(
                            div()
                                .flex_grow(1.0)
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .child("Width / Type"),
                        ),
                );

                for (idx, port) in signature.ports.iter().enumerate() {
                    let (badge_bg, badge_border, badge_fg) = match port.direction {
                        PortDirection::Input => (
                            theme.info.alpha(0.16),
                            theme.info.alpha(0.45),
                            theme.foreground,
                        ),
                        PortDirection::Output => (
                            theme.primary.alpha(0.16),
                            theme.primary.alpha(0.45),
                            theme.foreground,
                        ),
                        PortDirection::Inout => (
                            theme.warning.alpha(0.18),
                            theme.warning.alpha(0.5),
                            theme.foreground,
                        ),
                        PortDirection::Ref => (
                            theme.accent.alpha(0.18),
                            theme.accent.alpha(0.5),
                            theme.foreground,
                        ),
                        PortDirection::Interface => (
                            theme.success.alpha(0.16),
                            theme.success.alpha(0.45),
                            theme.foreground,
                        ),
                    };
                    let dir_badge = div()
                        .w(px(dir_col_width))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .border_1()
                                .border_color(badge_border)
                                .bg(badge_bg)
                                .text_xs()
                                .whitespace_nowrap()
                                .font_family(mono_font_family.clone())
                                .text_color(badge_fg)
                                .child(port.direction.label()),
                        );
                    let formatted_type = port.formatted_type();

                    table_content = table_content.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .py_1p5()
                            .border_t_1()
                            .border_color(theme.border)
                            .text_xs()
                            .child(dir_badge)
                            .child(
                                div()
                                    .w(px(port_col_width))
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .font_family(mono_font_family.clone())
                                    .font_semibold()
                                    .child(port.name.clone()),
                            )
                            .child(
                                div()
                                    .id(format!("component-port-type-{idx}"))
                                    .test_support()
                                    .aria_label(formatted_type.clone())
                                    .flex_grow(1.0)
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .font_family(mono_font_family.clone())
                                    .text_color(theme.muted_foreground)
                                    .child(formatted_type),
                            ),
                    );
                }

                let table = render_horizontal_scroll_table(
                    "component-ports-table",
                    "component-ports-table-scroll",
                    &self.ports_table_scroll,
                    table_content,
                    theme.border,
                    theme.radius,
                );

                content = content.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            div()
                                .text_sm()
                                .font_medium()
                                .child(format!("Ports ({})", signature.ports.len())),
                        )
                        .child(table),
                );
            }
        }

        let mut deps_section = div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(div().text_sm().font_medium().child("Dependencies"));
        if component.dependencies.is_empty() {
            deps_section = deps_section.child(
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
            deps_section = deps_section.child(dependencies);
        }

        content.child(deps_section)
    }

    fn render_source_tab(
        &self,
        component: &LibraryComponent,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let editor_bg = theme
            .highlight_theme
            .style
            .editor_background
            .unwrap_or(theme.background);
        let mono_font_family = theme.mono_font_family.clone();
        let mono_font_size = theme.mono_font_size;

        let editor_view = SmoothScrollEditor::new(
            "component-source-editor-scroll",
            &self.source_scroll,
            Editor::new(&self.source_editor)
                .gutter_style(code_gutter_style(cx))
                .aria_label(format!("Source preview for {}", component.component.name))
                .size_full()
                .bordered(false)
                .rounded_none()
                .appearance(false)
                .readonly(true),
        );
        let editor_chrome =
            EditorChrome::new(&self.source_editor, &self.source_scroll, editor_view)
                .editor_style(Rc::new(code_editor_style));

        div()
            .id("component-source-preview")
            .test_support()
            .aria_label(format!("Source preview: {}", component.file))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .p_3()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .w_full()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(editor_bg)
                    .font_family(mono_font_family)
                    .text_size(mono_font_size)
                    .overflow_hidden()
                    .child(editor_chrome),
            )
    }
}

fn mono_column_width(min_width: f32, max_chars: usize) -> f32 {
    const MONO_XS_CHAR_WIDTH: f32 = 8.5;
    const CELL_SLACK: f32 = 16.0;
    min_width.max(max_chars as f32 * MONO_XS_CHAR_WIDTH + CELL_SLACK)
}

fn render_horizontal_scroll_table(
    table_id: impl Into<ElementId>,
    scroll_id: impl Into<ElementId>,
    scroll_handle: &SmoothScrollHandle,
    table_content: impl IntoElement,
    border_color: Hsla,
    radius: Pixels,
) -> impl IntoElement {
    div()
        .id(table_id)
        .test_support()
        .relative()
        .w_full()
        .min_w_0()
        .rounded(radius)
        .border_1()
        .border_color(border_color)
        .overflow_hidden()
        .child(
            div()
                .id(scroll_id)
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .child(table_content)
                .smooth_scroll(scroll_handle),
        )
        .horizontal_scrollbar(scroll_handle.scroll_handle())
}

pub(crate) fn component_matches_query(component: &LibraryComponent, query: &str) -> bool {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|token| token.to_ascii_lowercase())
        .collect();
    if tokens.is_empty() {
        return true;
    }
    let name = component.component.name.to_ascii_lowercase();
    let category_path = component.categories.join("/").to_ascii_lowercase();
    let file = component.file.to_ascii_lowercase();
    let description = component.component.description.to_ascii_lowercase();
    tokens.iter().all(|token| {
        name.contains(token.as_str())
            || category_path.contains(token.as_str())
            || file.contains(token.as_str())
            || description.contains(token.as_str())
    })
}

pub(crate) fn filter_components<'a>(
    catalog: &'a [LibraryComponent],
    query: &str,
) -> Vec<&'a LibraryComponent> {
    catalog
        .iter()
        .filter(|component| component_matches_query(component, query))
        .collect()
}

fn category_keys_for_components<'a>(
    components: impl Iterator<Item = &'a LibraryComponent>,
) -> Vec<String> {
    let mut keys = BTreeSet::new();
    for component in components {
        let mut path = String::new();
        for category in &component.categories {
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(category);
            keys.insert(format!("category:{path}"));
        }
    }
    keys.into_iter().collect()
}

fn language_id_for_file(file: &str) -> &'static str {
    let extension = Path::new(file)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase());
    match extension.as_deref() {
        Some("luc") => "lucid",
        Some("sv" | "svh" | "vh") => "systemverilog",
        Some("v") => "verilog",
        Some("acf") => "acf",
        Some("xdc") => "xdc",
        Some("pcf") => "pcf",
        Some("sdc") => "sdc",
        Some("py") => "python",
        _ => "text",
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
        .selected(selected_row)
        .on_click(move |this: &mut ComponentLibraryWindow, _, window, cx| {
            this.select_component(key.clone(), window, cx);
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
        let theme = cx.theme();
        let border_color = theme.border;
        let muted_foreground = theme.muted_foreground;

        let raw_query = self.search_query(cx);
        let trimmed_query = raw_query.trim();
        let is_filtering = !trimmed_query.is_empty();
        let filtered = filter_components(&self.catalog, trimmed_query);
        let match_count = filtered.len();
        let total_count = self.catalog.len();

        let details = self.render_details(window, cx);

        let mut search_field = text_input(&self.search_input)
            .id("component-library-search-input")
            .small()
            .w_full()
            .prefix(
                Icon::new(IconName::Search)
                    .small()
                    .text_color(muted_foreground),
            );
        if !raw_query.is_empty() {
            search_field = search_field.suffix(
                icon_button(
                    "component-library-search-clear",
                    IconName::Close,
                    "Clear search",
                )
                .xsmall()
                .on_click(cx.listener(|this, _, window, cx| this.clear_search(window, cx))),
            );
        }

        let match_summary = format!("{match_count} of {total_count} matching");
        let search_header = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .border_b_1()
            .border_color(border_color)
            .child(search_field)
            .when(is_filtering, |this| {
                this.child(
                    div()
                        .id("component-library-match-count")
                        .test_support()
                        .aria_label(match_summary.clone())
                        .px_1()
                        .text_xs()
                        .text_color(muted_foreground)
                        .child(match_summary),
                )
            });

        let tree_body = if is_filtering && filtered.is_empty() {
            div()
                .id("component-library-empty-state")
                .test_support()
                .aria_label("No matching components")
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .p_4()
                .child(Icon::new(IconName::Search).text_color(muted_foreground))
                .child(
                    div()
                        .text_sm()
                        .font_medium()
                        .child("No matching components"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted_foreground)
                        .child("Try a different name, category, or keyword."),
                )
                .child(
                    secondary_button("component-library-empty-clear", "Clear Search", cx)
                        .small()
                        .on_click(cx.listener(|this, _, window, cx| this.clear_search(window, cx))),
                )
                .into_any_element()
        } else {
            let mut collapsed = Vec::new();
            let tree_items = self.tree_items(&filtered, &mut collapsed, cx);
            self.tree_state.seed_collapsed(collapsed);
            let tree = TreeView::new("component-library-tree", tree_items, Self::tree_state_mut)
                .indent_step(8.0)
                .render(&self.tree_state, window, cx)
                .into_any_element();
            smooth_vertical_scroll_region(
                "component-library-tree-region",
                "component-library-tree-scroll",
                &self.tree_scroll,
                div().p_2().child(tree),
            )
            .flex_1()
            .min_h_0()
            .into_any_element()
        };

        let left_pane = div()
            .id("component-library-tree-pane")
            .test_support()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(search_header)
            .child(tree_body);

        let can_add = self.project_open && !self.checked_component_paths().is_empty();

        div()
            .id("component-library-window")
            .size_full()
            .flex()
            .flex_col()
            .child(
                div().flex_1().min_h_0().w_full().overflow_hidden().child(
                    h_resizable("component-library-split")
                        .with_state(&self.split_state)
                        .with_handle_appearance(sash_handle_appearance())
                        .child(
                            resizable_panel()
                                .size(px(290.))
                                .size_range(px(180.)..Pixels::MAX)
                                .child(left_pane),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(280.)..Pixels::MAX)
                                .child(details),
                        ),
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
                        primary_button("add-components", "Add Components", cx)
                            .disabled_flat(!can_add)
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
                .default_size(size(px(900.), px(600.)))
                .min_size(size(px(640.), px(440.))),
            window,
            cx,
            move |window, cx| {
                ComponentLibraryWindow::new(
                    shell,
                    main_window,
                    catalog,
                    installed,
                    board,
                    project_open,
                    window,
                    cx,
                )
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
        ComponentTreeNode, category_keys_for_components, checked_component_paths_for,
        component_matches_query, component_tree_items, filter_components,
        installed_catalog_components_in, language_id_for_file,
    };
    use crate::ui::TreeViewState;

    fn make_component(
        file: &str,
        name: &str,
        categories: &[&str],
        dependencies: &[&str],
    ) -> LibraryComponent {
        make_component_with_desc(file, name, "", categories, dependencies)
    }

    fn make_component_with_desc(
        file: &str,
        name: &str,
        description: &str,
        categories: &[&str],
        dependencies: &[&str],
    ) -> LibraryComponent {
        LibraryComponent {
            component: Component {
                path: format!("alchitry-component:/{file}"),
                name: name.to_owned(),
                description: description.to_owned(),
                supported_boards: Vec::new(),
                internal: false,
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
            version: None,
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
            sv_defines: Vec::new(),
            sv_include_dirs: Vec::new(),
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

    #[test]
    fn search_filtering_matches_name_category_file_and_description_case_insensitively() {
        let catalog = vec![
            make_component_with_desc(
                "Interfaces/uart_tx.luc",
                "UART TX",
                "Serial transmitter with configurable baud rate.",
                &["Interfaces"],
                &[],
            ),
            make_component_with_desc(
                "Memory/simple_ram.v",
                "Simple RAM",
                "Single-port block memory module.",
                &["Memory"],
                &[],
            ),
            make_component_with_desc(
                "Video/DVI/dvi_encoder.luc",
                "DVI Encoder",
                "Encodes RGB pixel streams for HDMI/DVI.",
                &["Video", "DVI"],
                &[],
            ),
        ];

        // Empty or whitespace-only query returns everything.
        assert_eq!(filter_components(&catalog, "   ").len(), 3);

        // Name match (case-insensitive).
        let by_name = filter_components(&catalog, "uart");
        assert_eq!(by_name.len(), 1);
        assert_eq!(by_name[0].file, "Interfaces/uart_tx.luc");

        // Category path match (including nested category path).
        let by_category = filter_components(&catalog, "video/dvi");
        assert_eq!(by_category.len(), 1);
        assert_eq!(by_category[0].file, "Video/DVI/dvi_encoder.luc");

        // File path match.
        let by_file = filter_components(&catalog, "simple_ram.v");
        assert_eq!(by_file.len(), 1);
        assert_eq!(by_file[0].file, "Memory/simple_ram.v");

        // Description match.
        let by_desc = filter_components(&catalog, "BAUD");
        assert_eq!(by_desc.len(), 1);
        assert_eq!(by_desc[0].file, "Interfaces/uart_tx.luc");

        // Multi-token match across fields.
        assert!(component_matches_query(&catalog[0], "interfaces baud"));
        assert!(!component_matches_query(&catalog[0], "memory baud"));

        // Unmatched query returns empty.
        assert!(filter_components(&catalog, "nonexistent_xyz").is_empty());
    }

    #[test]
    fn filtering_and_expanding_categories_preserves_checked_selections() {
        let catalog = vec![
            make_component("Interfaces/uart_tx.luc", "UART TX", &["Interfaces"], &[]),
            make_component("Memory/simple_ram.v", "Simple RAM", &["Memory"], &[]),
            make_component(
                "Video/DVI/dvi_encoder.luc",
                "DVI Encoder",
                &["Video", "DVI"],
                &[],
            ),
        ];
        let installed = HashSet::new();
        let mut tree = TreeViewState::default();
        tree.seed_collapsed(category_keys_for_components(catalog.iter()));
        assert!(tree.is_collapsed("category:Interfaces"));
        assert!(tree.is_collapsed("category:Video/DVI"));

        // Check a component before searching.
        tree.set_checked_leaf("Interfaces/uart_tx.luc", true);

        // Filter down to DVI and auto-expand matching categories.
        let saved = tree.snapshot_collapsed();
        let filtered = filter_components(&catalog, "dvi");
        tree.expand_keys(category_keys_for_components(filtered.into_iter()));
        assert!(!tree.is_collapsed("category:Video"));
        assert!(!tree.is_collapsed("category:Video/DVI"));
        assert!(tree.is_collapsed("category:Interfaces"));

        // Check another component while filtered.
        tree.set_checked_leaf("Video/DVI/dvi_encoder.luc", true);

        // Both checked selections remain present even though UART TX is currently filtered out.
        let checked = checked_component_paths_for(&tree, &installed, &catalog);
        assert_eq!(
            checked,
            vec!["Interfaces/uart_tx.luc", "Video/DVI/dvi_encoder.luc"]
        );

        // Restoring collapse state when search clears still keeps checked selections.
        tree.restore_collapsed(saved);
        assert!(tree.is_collapsed("category:Video/DVI"));
        let checked_after_clear = checked_component_paths_for(&tree, &installed, &catalog);
        assert_eq!(
            checked_after_clear,
            vec!["Interfaces/uart_tx.luc", "Video/DVI/dvi_encoder.luc"]
        );
    }

    #[test]
    fn language_id_for_file_maps_supported_extensions() {
        assert_eq!(language_id_for_file("Interfaces/uart_tx.luc"), "lucid");
        assert_eq!(language_id_for_file("Memory/simple_ram.v"), "verilog");
        assert_eq!(language_id_for_file("Custom/alu.sv"), "systemverilog");
        assert_eq!(language_id_for_file("Custom/defs.svh"), "systemverilog");
        assert_eq!(language_id_for_file("Custom/defs.vh"), "systemverilog");
        assert_eq!(language_id_for_file("Constraints/alchitry.acf"), "acf");
        assert_eq!(language_id_for_file("README.md"), "text");
    }

    #[test]
    fn builtin_component_catalog_hides_internal_debugger_components() {
        let catalog = super::builtin_component_catalog();
        assert!(
            catalog.iter().all(|item| !item.file.starts_with("Debug/")),
            "internal Debug/* components must be hidden from the Component Library picker"
        );
        assert!(
            catalog.iter().all(|item| !item.component.internal),
            "no internal component should appear in the Component Library catalog"
        );
        assert!(
            catalog.iter().any(|item| item.file == "Memory/fifo.luc"),
            "non-internal components must still appear in the Component Library catalog"
        );
    }
}
