//! Keyboard- and mouse-navigable Quick Fix / Code Actions popover anchored near
//! the editor cursor.
use std::rc::Rc;

use alchitry_project::CodeActionKind;
use gpui_kit::{
    Anchor, AnyElement, App, Bounds, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    MouseDownEvent, ParentElement, Pixels, SharedString, StatefulInteractiveElement, Styled,
    Window, anchored,
    base::{StyledExt, TestSupportExt},
    component::ActiveTheme,
    deferred, div,
    prelude::FluentBuilder as _,
    px,
};

use crate::ui::popup_shadow;

pub(crate) struct CodeActionRow {
    pub(crate) title: SharedString,
    pub(crate) kind: CodeActionKind,
    pub(crate) is_preferred: bool,
}

type SelectActionCallback = Rc<dyn Fn(usize, &mut Window, &mut App)>;
type HoverIndexCallback = Rc<dyn Fn(usize, &mut App)>;
type MoveSelectionCallback = Rc<dyn Fn(isize, &mut App)>;
type DismissPopoverCallback = Rc<dyn Fn(&mut Window, &mut App)>;

pub(crate) struct CodeActionsPopover {
    trigger: Bounds<Pixels>,
    focus_handle: FocusHandle,
    items: Vec<CodeActionRow>,
    selected_index: usize,
    on_select: SelectActionCallback,
    on_hover_index: HoverIndexCallback,
    on_move_selection: MoveSelectionCallback,
    on_dismiss: DismissPopoverCallback,
}

impl CodeActionsPopover {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        trigger: Bounds<Pixels>,
        focus_handle: FocusHandle,
        items: Vec<CodeActionRow>,
        selected_index: usize,
        on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
        on_hover_index: impl Fn(usize, &mut App) + 'static,
        on_move_selection: impl Fn(isize, &mut App) + 'static,
        on_dismiss: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            trigger,
            focus_handle,
            items,
            selected_index,
            on_select: Rc::new(on_select),
            on_hover_index: Rc::new(on_hover_index),
            on_move_selection: Rc::new(on_move_selection),
            on_dismiss: Rc::new(on_dismiss),
        }
    }

    pub(crate) fn render(self, window: &mut Window, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let trigger = self.trigger;
        let selected_index = self.selected_index.min(self.items.len().saturating_sub(1));
        let item_count = self.items.len();

        let on_key_down = {
            let on_select = self.on_select.clone();
            let on_move = self.on_move_selection.clone();
            let on_dismiss = self.on_dismiss.clone();
            move |event: &KeyDownEvent, window: &mut Window, cx: &mut App| match event
                .keystroke
                .key
                .as_str()
            {
                "up" => {
                    cx.stop_propagation();
                    on_move(-1, cx);
                }
                "down" => {
                    cx.stop_propagation();
                    on_move(1, cx);
                }
                "enter" | "return" => {
                    cx.stop_propagation();
                    if item_count > 0 {
                        on_select(selected_index, window, cx);
                    }
                }
                "escape" => {
                    cx.stop_propagation();
                    on_dismiss(window, cx);
                }
                _ => {}
            }
        };

        let on_click_out = {
            let on_dismiss = self.on_dismiss.clone();
            move |_: &MouseDownEvent, window: &mut Window, cx: &mut App| {
                on_dismiss(window, cx);
            }
        };

        let rows: Vec<AnyElement> = self
            .items
            .into_iter()
            .enumerate()
            .map(|(idx, item)| {
                let is_selected = idx == selected_index;
                let on_select = self.on_select.clone();
                let on_hover = self.on_hover_index.clone();
                let kind_label = match item.kind {
                    CodeActionKind::QuickFix => "Fix",
                    CodeActionKind::Refactor => "Refactor",
                };
                let kind_color = match item.kind {
                    CodeActionKind::QuickFix => theme.warning,
                    CodeActionKind::Refactor => theme.info,
                };
                div()
                    .id(("code-action-item", idx))
                    .test_support()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2p5()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .when(is_selected, |this| {
                        this.bg(theme.accent).text_color(theme.accent_foreground)
                    })
                    .when(!is_selected, |this| {
                        this.hover(|style| style.bg(theme.muted.alpha(0.5)))
                    })
                    .on_hover(move |hovered, _, cx| {
                        if *hovered {
                            on_hover(idx, cx);
                        }
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_select(idx, window, cx);
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_none()
                                    .px_1()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(kind_color.alpha(0.16))
                                    .text_color(kind_color)
                                    .text_xs()
                                    .font_semibold()
                                    .child(kind_label),
                            )
                            .child(div().text_sm().truncate().child(item.title)),
                    )
                    .when(item.is_preferred, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(theme.primary.alpha(0.16))
                                .text_color(theme.primary)
                                .text_xs()
                                .font_semibold()
                                .child("Preferred"),
                        )
                    })
                    .into_any_element()
            })
            .collect();

        let max_width = window.rem_size() * 28.;
        let content = div()
            .id("code-actions-popover")
            .test_support()
            .track_focus(&self.focus_handle)
            .flex()
            .flex_col()
            .occlude()
            .min_w(px(240.))
            .max_w(max_width)
            .font_family(theme.font_family.clone())
            .text_sm()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius)
            .shadow(popup_shadow(theme.is_dark()))
            .on_key_down(on_key_down)
            .on_mouse_down_out(on_click_out)
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .px_2p5()
                    .py_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.muted_foreground)
                    .child("Quick Fix & Code Actions"),
            )
            .child(div().flex().flex_col().gap_0p5().p_1().children(rows))
            .child(
                div()
                    .px_2p5()
                    .py_1()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("↑↓ Navigate · ↵ Apply · Esc Dismiss"),
            );

        let viewport = window.viewport_size();
        let open_above = trigger.bottom() + px(220.) > viewport.height && trigger.top() > px(160.);
        let (attach_anchor, menu_anchor) = if open_above {
            (Anchor::TopLeft, Anchor::BottomLeft)
        } else {
            (Anchor::BottomLeft, Anchor::TopLeft)
        };

        deferred(
            anchored()
                .attach(trigger, attach_anchor)
                .anchor(menu_anchor)
                .child(content),
        )
        .with_priority(2)
        .into_any_element()
    }
}
