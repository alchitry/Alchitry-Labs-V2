//! Content-sized hover popovers anchored to a trigger rectangle.
//!
//! Unlike the toolkit's fixed-width hover popover, this component sizes itself
//! to its markdown contents up to a configurable maximum, supports smooth
//! vertical scrolling, and stays open while the pointer remains over either the
//! trigger region or the popover itself.
use std::rc::Rc;

use gpui_kit::{
    Anchor, AnyElement, App, Bounds, ElementId, Empty, InteractiveElement, IntoElement,
    MouseDownEvent, MouseExitEvent, MouseMoveEvent, ParentElement, Pixels, Point, SharedString,
    StatefulInteractiveElement, StyleRefinement, Styled, Window, anchored,
    base::{StyledExt, TestSupportExt},
    canvas,
    component::{
        ActiveTheme,
        text::{TextView, TextViewStyle},
    },
    deferred, div,
    prelude::FluentBuilder as _,
    rems,
};

use crate::ui::{
    popup_shadow,
    smooth_scroll::{SmoothScrollExt, SmoothScrollHandle},
};

const DEFAULT_MAX_WIDTH_REMS: f32 = 32.;
const DEFAULT_MAX_HEIGHT_REMS: f32 = 20.;

pub(crate) type ApplyQuickFixCallback = Rc<dyn Fn(&mut Window, &mut App)>;

pub(crate) struct HoverQuickFix {
    pub(crate) title: SharedString,
    pub(crate) is_preferred: bool,
    pub(crate) on_apply: ApplyQuickFixCallback,
}

pub(crate) struct MarkdownHoverPopover {
    popover_id: ElementId,
    scroll_id: ElementId,
    markdown_id: ElementId,
    trigger: Bounds<Pixels>,
    markdown: SharedString,
    max_width_rems: f32,
    max_height_rems: f32,
    quick_fixes: Vec<HoverQuickFix>,
    on_dismiss: Rc<dyn Fn(&mut App)>,
}

impl MarkdownHoverPopover {
    pub(crate) fn new(
        popover_id: impl Into<ElementId>,
        scroll_id: impl Into<ElementId>,
        markdown_id: impl Into<ElementId>,
        trigger: Bounds<Pixels>,
        markdown: impl Into<SharedString>,
        on_dismiss: impl Fn(&mut App) + 'static,
    ) -> Self {
        Self {
            popover_id: popover_id.into(),
            scroll_id: scroll_id.into(),
            markdown_id: markdown_id.into(),
            trigger,
            markdown: markdown.into(),
            max_width_rems: DEFAULT_MAX_WIDTH_REMS,
            max_height_rems: DEFAULT_MAX_HEIGHT_REMS,
            quick_fixes: Vec::new(),
            on_dismiss: Rc::new(on_dismiss),
        }
    }

    pub(crate) fn quick_fixes(mut self, quick_fixes: Vec<HoverQuickFix>) -> Self {
        self.quick_fixes = quick_fixes;
        self
    }

    pub(crate) fn render(
        self,
        scroll: &SmoothScrollHandle,
        window: &mut Window,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        let max_width = window.rem_size() * self.max_width_rems;
        let max_height = window.rem_size() * self.max_height_rems;
        let trigger = self.trigger;
        let on_dismiss = self.on_dismiss;

        let markdown = TextView::markdown(self.markdown_id, self.markdown)
            .style(
                TextViewStyle::default()
                    .paragraph_gap(rems(0.5))
                    .code_block(
                        StyleRefinement::default()
                            .bg(theme.transparent)
                            .p_0()
                            .border_0()
                            .rounded_none()
                            .text_size(rems(0.75)),
                    ),
            )
            .code_block_actions(|_, _, _| Empty)
            .selectable(true);

        let dismiss_on_click_out = {
            let on_dismiss = on_dismiss.clone();
            move |_: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                on_dismiss(cx);
            }
        };

        let quick_fix_bar = (!self.quick_fixes.is_empty()).then(|| {
            let buttons: Vec<AnyElement> = self
                .quick_fixes
                .into_iter()
                .enumerate()
                .map(|(idx, fix)| {
                    let on_apply = fix.on_apply;
                    div()
                        .id(("hover-quick-fix", idx))
                        .test_support()
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .py_0p5()
                        .rounded_sm()
                        .cursor_pointer()
                        .text_xs()
                        .font_semibold()
                        .when(fix.is_preferred, |this| {
                            this.bg(theme.primary.alpha(0.16))
                                .text_color(theme.primary)
                                .hover(|style| style.bg(theme.primary.alpha(0.26)))
                        })
                        .when(!fix.is_preferred, |this| {
                            this.bg(theme.muted.alpha(0.55))
                                .text_color(theme.popover_foreground)
                                .hover(|style| style.bg(theme.muted))
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_apply(window, cx);
                        })
                        .child(format!("Quick Fix: {}", fix.title))
                        .into_any_element()
                })
                .collect();
            div()
                .id("hover-quick-fix-bar")
                .test_support()
                .flex_none()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .px_2()
                .py_1p5()
                .border_t_1()
                .border_color(theme.border)
                .children(buttons)
        });

        let content = div()
            .id(self.popover_id)
            .test_support()
            .relative()
            .flex_none()
            .flex()
            .flex_col()
            .occlude()
            .max_w(max_width)
            .max_h(max_height)
            .overflow_hidden()
            .font_family(theme.font_family.clone())
            .text_sm()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius)
            .shadow(popup_shadow(theme.is_dark()))
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(dismiss_on_click_out)
            .child(
                div()
                    .id(self.scroll_id)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(div().p_2().child(markdown))
                    .smooth_scroll(scroll),
            )
            .children(quick_fix_bar)
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let keep_open = trigger.union(&bounds);
                        let dismiss_on_move = on_dismiss.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, _, _, cx| {
                            if !keep_open.contains(&event.position) {
                                dismiss_on_move(cx);
                            }
                        });
                        let dismiss_on_exit = on_dismiss.clone();
                        window.on_mouse_event(move |event: &MouseExitEvent, _, window, cx| {
                            let viewport = Bounds::new(Point::default(), window.viewport_size());
                            if !viewport.contains(&event.position)
                                || !keep_open.contains(&event.position)
                            {
                                dismiss_on_exit(cx);
                            }
                        });
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            );

        deferred(
            anchored()
                .attach(trigger, Anchor::TopLeft)
                .anchor(Anchor::BottomLeft)
                .child(content),
        )
        .with_priority(1)
        .into_any_element()
    }
}
