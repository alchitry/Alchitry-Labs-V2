use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui_kit::{
    base::{
        InteractiveElementExt, ResizeHandleContext, ResizeHandleRenderer, ResizeHandleState,
        TestSupportExt,
    },
    component::{
        ActiveTheme,
        dock::{
            AnyDrag, BasePanelView, DockArea, DockAreaRenderer, DockContext, DockPlacement,
            DockSkin, DragPanel, DropIndicator, NodeId, PanelHandle, PanelState, TabGroupContext,
            TabGroupRenderer,
        },
        menu::{ContextMenuExt, PopupMenu},
    },
    prelude::FluentBuilder,
    *,
};

use super::smooth_scroll::{SmoothScrollExt, SmoothScrollHandle};

const TAB_SELECTOR: &str = "dock-tab";

/// Height of the editor/dock tab bar (shared with aligned sidebar headers).
pub(crate) const TAB_BAR_HEIGHT: Rems = Rems(2.25);

/// Optional callback invoked when pointer hover enters or leaves a dock tab.
pub(crate) type TabHoverHandler = Rc<dyn Fn(&Arc<dyn BasePanelView>, bool, &mut Window, &mut App)>;

/// Optional callback invoked to build a context menu when right-clicking a dock tab.
///
/// Returning an empty [`PopupMenu`] suppresses the context menu for that tab.
pub(crate) type TabContextMenuHandler = Rc<
    dyn Fn(
        NodeId,
        &Arc<dyn BasePanelView>,
        PopupMenu,
        &mut Window,
        &mut Context<PopupMenu>,
    ) -> PopupMenu,
>;

struct DragTabPreview {
    panel: Arc<dyn BasePanelView>,
}

impl Render for DragTabPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = match PanelHandle::of(&self.panel) {
            Some(handle) => handle.title(window, cx),
            None => SharedString::from(self.panel.panel_name(cx)).into_any_element(),
        };
        div()
            .id("drag-panel")
            .cursor_grab()
            .py_1()
            .px_3()
            .max_w_48()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_color(cx.theme().tab_foreground)
            .bg(cx.theme().tab_active)
            .opacity(0.75)
            .child(title)
    }
}

pub(crate) struct AlchitryDockRenderer {
    inner: Rc<DockSkin>,
    on_tab_hover: Option<TabHoverHandler>,
    on_tab_context_menu: Option<TabContextMenuHandler>,
}

impl AlchitryDockRenderer {
    pub(crate) fn dock_area(
        id: impl Into<SharedString>,
        version: Option<usize>,
        window: &mut Window,
        cx: &mut App,
    ) -> (Entity<DockArea>, Rc<DockSkin>) {
        Self::dock_area_with_tab_handlers(id, version, None, None, window, cx)
    }

    pub(crate) fn dock_area_with_tab_handlers(
        id: impl Into<SharedString>,
        version: Option<usize>,
        on_tab_hover: Option<TabHoverHandler>,
        on_tab_context_menu: Option<TabContextMenuHandler>,
        window: &mut Window,
        cx: &mut App,
    ) -> (Entity<DockArea>, Rc<DockSkin>) {
        let mut skin = None;
        let area = cx.new(|cx| {
            let base = DockSkin::new(cx);
            skin = Some(base.clone());
            DockArea::new(id, version, window, cx).with_renderer(Rc::new(Self {
                inner: base,
                on_tab_hover,
                on_tab_context_menu,
            }))
        });
        (
            area,
            skin.expect("DockSkin::new ran inside the constructor"),
        )
    }
}

impl DockAreaRenderer for AlchitryDockRenderer {
    fn frame(&self, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        self.inner.frame(window, cx)
    }

    fn split_frame(
        &self,
        node: NodeId,
        axis: Axis,
        window: &mut Window,
        cx: &mut App,
    ) -> Stateful<Div> {
        self.inner.split_frame(node, axis, window, cx)
    }

    fn center_frame(&self, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        self.inner.center_frame(window, cx)
    }

    fn render_split_handle(
        &self,
        handle: &ResizeHandleContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        Some(render_sash_handle(handle, window, cx))
    }

    fn closed_dock_extent(&self, placement: DockPlacement) -> Pixels {
        self.inner.closed_dock_extent(placement)
    }

    fn render_dock(
        &self,
        dock: &DockContext,
        content: AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        self.inner.render_dock(dock, content, window, cx)
    }

    fn build_placeholder(
        &self,
        state: &PanelState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Arc<dyn BasePanelView>> {
        self.inner.build_placeholder(state, window, cx)
    }

    fn tab_group_renderer(&self) -> Rc<dyn TabGroupRenderer> {
        Rc::new(AlchitryTabGroupRenderer {
            inner: self.inner.tab_group_renderer(),
            scroll: SmoothScrollHandle::default(),
            last_active_ix: Rc::new(Cell::new(None)),
            on_tab_hover: self.on_tab_hover.clone(),
            on_tab_context_menu: self.on_tab_context_menu.clone(),
        })
    }
}

struct AlchitryTabGroupRenderer {
    inner: Rc<dyn TabGroupRenderer>,
    scroll: SmoothScrollHandle,
    last_active_ix: Rc<Cell<Option<usize>>>,
    on_tab_hover: Option<TabHoverHandler>,
    on_tab_context_menu: Option<TabContextMenuHandler>,
}

impl TabGroupRenderer for AlchitryTabGroupRenderer {
    fn frame(&self, group: &TabGroupContext, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        self.inner.frame(group, window, cx)
    }

    fn content_frame(
        &self,
        group: &TabGroupContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Stateful<Div> {
        self.inner.content_frame(group, window, cx)
    }

    fn render_tab_bar(
        &self,
        group: &TabGroupContext,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let visible: Vec<usize> = group
            .panels()
            .iter()
            .enumerate()
            .filter(|(_, panel)| panel.visible(cx))
            .map(|(ix, _)| ix)
            .collect();
        if visible.is_empty() {
            return Empty.into_any_element();
        }

        let collapsed = group.is_collapsed();
        let droppable = group.is_droppable();
        let tabs_count = group.panels().len();
        let active_ix = group.active_ix();
        let displayed = group.active_panel().map(|panel| panel.panel_id(cx));
        let displayed_ix = displayed.and_then(|displayed| {
            group
                .panels()
                .iter()
                .position(|panel| panel.panel_id(cx) == displayed)
        });

        if self.last_active_ix.replace(Some(active_ix)) != Some(active_ix)
            && let Some(visible_ix) = visible.iter().position(|ix| *ix == active_ix)
        {
            self.scroll.scroll_handle().scroll_to_item(visible_ix);
        }

        let theme = cx.theme();
        let primary = theme.primary;
        let transparent = theme.transparent;
        let border = theme.border;
        let tab_bar = theme.tab_bar;
        let tab_foreground = theme.tab_foreground;
        let tab_active_foreground = theme.tab_active_foreground;
        // A faint black overlay darkens the tab slightly under the cursor in
        // both the light and dark themes.
        let tab_hover_bg = rgb(0x000000).alpha(0.07);
        let drag_preview_size = size(window.rem_size() * 6., window.rem_size() * 1.875);
        let tabs = div()
            .flex()
            .flex_row()
            .id("tabs")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_x_hidden()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .id("tabs-inner")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .items_center()
                    .overflow_x_scroll()
                    .lock_scroll_axis()
                    .children(visible.into_iter().map(|ix| {
                        let panel = &group.panels()[ix];
                        let handle = PanelHandle::of(panel);
                        let drag = group
                            .is_draggable()
                            .then(|| group.drag_panel(ix, cx))
                            .flatten();
                        let title = match handle.and_then(|handle| handle.tab_name(cx)) {
                            Some(tab_name) => tab_name.into_any_element(),
                            None => match handle {
                                Some(handle) => handle.title(window, cx),
                                None => SharedString::from(panel.panel_name(cx)).into_any_element(),
                            },
                        };
                        let selected = !collapsed && Some(ix) == displayed_ix;

                        let tab = div()
                            .id((TAB_SELECTOR, ix))
                            .test_support()
                            .debug_selector(move || format!("{TAB_SELECTOR}-{ix}"))
                            .flex()
                            .flex_row()
                            .h_full()
                            .flex_shrink_0()
                            .px(rems(0.75))
                            .text_sm()
                            .whitespace_nowrap()
                            .items_center()
                            .justify_center()
                            .text_color(if selected {
                                tab_active_foreground
                            } else {
                                tab_foreground
                            })
                            // Top padding balances the underline so the label stays
                            // centred in the full tab height.
                            .pt(px(2.))
                            .border_b_2()
                            .border_color(if selected { primary } else { transparent })
                            .hover(|this| this.bg(tab_hover_bg).text_color(tab_active_foreground))
                            // Notify optional tab hover listeners so tabs can fade
                            // controls in and out with the tab's own highlight.
                            .when_some(self.on_tab_hover.clone(), |this, on_tab_hover| {
                                let panel = panel.clone();
                                this.on_hover(move |is_hovered, window, cx| {
                                    on_tab_hover(&panel, *is_hovered, window, cx);
                                })
                            })
                            .child(title)
                            .on_click({
                                let group = group.clone();
                                let last_active_ix = self.last_active_ix.clone();
                                move |_, window, cx| {
                                    last_active_ix.set(Some(ix));
                                    group.select_tab(ix, window, cx);
                                }
                            })
                            .when(!collapsed, |this| {
                                this.when_some(drag, |this, drag| {
                                    this.on_drag(drag, {
                                        let panel = panel.clone();
                                        move |drag, offset, _, cx| {
                                            cx.stop_propagation();
                                            drag.set_drag_offset(offset);
                                            drag.set_preview_size(drag_preview_size);
                                            cx.new(|_| DragTabPreview {
                                                panel: panel.clone(),
                                            })
                                        }
                                    })
                                })
                                .when(droppable, |this| {
                                    this.drag_over::<DragPanel>(|this, _, _, cx| {
                                        this.rounded_l(px(0.))
                                            .border_l_2()
                                            .border_r_0()
                                            .border_color(cx.theme().drag_border)
                                            .bg(cx.theme().drop_target)
                                    })
                                    .on_drop({
                                        let group = group.clone();
                                        move |drag: &DragPanel, window, cx| {
                                            group.drop_panel(
                                                drag.clone(),
                                                Some(ix),
                                                true,
                                                window,
                                                cx,
                                            );
                                        }
                                    })
                                    .drag_over::<AnyDrag>(|this, _, _, cx| {
                                        this.rounded_l(px(0.))
                                            .border_l_2()
                                            .border_r_0()
                                            .border_color(cx.theme().drag_border)
                                            .bg(cx.theme().drop_target)
                                    })
                                    .on_drop({
                                        let group = group.clone();
                                        move |item: &AnyDrag, window, cx| {
                                            group.drop_item(item.clone(), None, window, cx);
                                        }
                                    })
                                })
                            });

                        if let Some(on_tab_context_menu) = self.on_tab_context_menu.clone() {
                            let node = group.node();
                            let panel = panel.clone();
                            tab.context_menu(move |menu, window, cx| {
                                on_tab_context_menu(node, &panel, menu, window, cx)
                            })
                            .into_any_element()
                        } else {
                            tab.into_any_element()
                        }
                    }))
                    .child(
                        div()
                            .id("tab-bar-empty-space")
                            .h_full()
                            .flex_grow_1()
                            .flex_shrink_0()
                            .min_w(rems(1.))
                            .test_support()
                            .when(droppable, |this| {
                                this.drag_over::<DragPanel>(|this, _, _, cx| {
                                    this.bg(cx.theme().drop_target)
                                })
                                .on_drop({
                                    let group = group.clone();
                                    let node = group.node();
                                    move |drag: &DragPanel, window, cx| {
                                        let ix = (drag.source() == node).then(|| tabs_count - 1);
                                        group.drop_panel(drag.clone(), ix, false, window, cx);
                                    }
                                })
                                .drag_over::<AnyDrag>(|this, _, _, cx| {
                                    this.bg(cx.theme().drop_target)
                                })
                                .on_drop({
                                    let group = group.clone();
                                    move |item: &AnyDrag, window, cx| {
                                        group.drop_item(item.clone(), None, window, cx);
                                    }
                                })
                            }),
                    )
                    .smooth_scroll(&self.scroll)
                    .map_vertical_wheel_to_horizontal(),
            );

        div()
            .flex()
            .flex_row()
            .id("tab-bar")
            .relative()
            .items_center()
            .w_full()
            .h(TAB_BAR_HEIGHT)
            .bg(tab_bar)
            .text_color(tab_foreground)
            .child(
                div()
                    .id("tab-bar-border")
                    .absolute()
                    .left_0()
                    .bottom_0()
                    .w_full()
                    .border_b_1()
                    .border_color(border),
            )
            .child(tabs)
            .into_any_element()
    }

    fn render_active_panel(
        &self,
        panel: AnyView,
        group: &TabGroupContext,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        self.inner.render_active_panel(panel, group, window, cx)
    }

    fn render_drop_indicator(
        &self,
        indicator: DropIndicator,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        self.inner.render_drop_indicator(indicator, window, cx)
    }

    fn render_empty(
        &self,
        group: &TabGroupContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        self.inner.render_empty(group, window, cx)
    }
}

pub(crate) fn sash_handle_appearance() -> ResizeHandleRenderer {
    Rc::new(|handle, window, cx| Some(render_sash_handle(handle, window, cx)))
}

fn render_sash_handle(
    handle: &ResizeHandleContext,
    _window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let axis = handle.axis();
    let (pill_len, pill_alpha) = match handle.state() {
        ResizeHandleState::Idle => (px(0.), 0.0),
        ResizeHandleState::Hovered => (px(20.), 0.35),
        ResizeHandleState::Pressed => (px(28.), 0.6),
        ResizeHandleState::Dragging => (px(44.), 0.9),
    };
    let sash_color = cx.theme().border;
    div()
        .flex_none()
        .flex()
        .bg(sash_color)
        .map(|sash| match axis {
            Axis::Horizontal => sash.w(px(3.)).ml(px(-1.)).h_full().items_center(),
            Axis::Vertical => sash
                .h(px(3.))
                .mt(px(-1.))
                .w_full()
                .items_center()
                .justify_center(),
        })
        .when(pill_len > px(0.), |sash| {
            let pill = div()
                .flex_none()
                .rounded(cx.theme().radius_full())
                .bg(cx.theme().muted_foreground)
                .opacity(pill_alpha)
                .map(|pill| match axis {
                    Axis::Horizontal => pill.w(px(3.)).h(pill_len),
                    Axis::Vertical => pill.h(px(3.)).w(pill_len),
                });
            sash.child(pill)
        })
        .into_any_element()
}
