//! Anchored inline Rename Symbol popover for the code editor.
use std::rc::Rc;

use gpui_kit::{
    Anchor, AnyElement, App, Bounds, Entity, InteractiveElement, IntoElement, KeyDownEvent,
    MouseDownEvent, ParentElement, Pixels, SharedString, Styled, Window, anchored,
    base::{StyledExt, TestSupportExt, input::Escape},
    component::{
        ActiveTheme, Sizable,
        button::{Button, ButtonVariants},
        input::{Input, InputState},
    },
    deferred, div,
    prelude::FluentBuilder as _,
    px,
};

type RenameCallback = Rc<dyn Fn(&mut Window, &mut App)>;

pub(crate) struct RenameSymbolPopover {
    trigger: Bounds<Pixels>,
    input: Entity<InputState>,
    kind_label: SharedString,
    summary: SharedString,
    error: Option<SharedString>,
    on_submit: RenameCallback,
    on_dismiss: RenameCallback,
}

impl RenameSymbolPopover {
    pub(crate) fn new(
        trigger: Bounds<Pixels>,
        input: Entity<InputState>,
        kind_label: impl Into<SharedString>,
        summary: impl Into<SharedString>,
        error: Option<SharedString>,
        on_submit: impl Fn(&mut Window, &mut App) + 'static,
        on_dismiss: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            trigger,
            input,
            kind_label: kind_label.into(),
            summary: summary.into(),
            error,
            on_submit: Rc::new(on_submit),
            on_dismiss: Rc::new(on_dismiss),
        }
    }

    pub(crate) fn render(self, window: &mut Window, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let trigger = self.trigger;
        let on_submit_btn = self.on_submit.clone();
        let on_dismiss_btn = self.on_dismiss.clone();
        let on_dismiss_out = self.on_dismiss.clone();
        let on_dismiss_action = self.on_dismiss.clone();
        let on_dismiss_key = self.on_dismiss;

        let mut field = Input::new(&self.input)
            .id("rename-symbol-input")
            .focus_bordered(false)
            .w_full()
            .shadow_none();
        if self.error.is_some() {
            field = field.border_color(theme.danger);
        }

        let content = div()
            .id("rename-symbol-popover")
            .test_support()
            .flex()
            .flex_col()
            .occlude()
            .min_w(px(360.))
            .font_family(theme.font_family.clone())
            .text_sm()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius)
            .shadow_md()
            .on_action(move |_: &Escape, window: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                on_dismiss_action(window, cx);
            })
            .on_key_down(
                move |event: &KeyDownEvent, window: &mut Window, cx: &mut App| {
                    if event.keystroke.key.as_str() == "escape" {
                        cx.stop_propagation();
                        on_dismiss_key(window, cx);
                    }
                },
            )
            .on_mouse_down_out(
                move |_: &MouseDownEvent, window: &mut Window, cx: &mut App| {
                    on_dismiss_out(window, cx);
                },
            )
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2p5()
                    .py_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(theme.muted_foreground)
                            .child(format!("Rename {}", self.kind_label)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(self.summary),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .p_2()
                    .child(field)
                    .when_some(self.error, |this, error| {
                        this.child(
                            div()
                                .id("rename-symbol-error")
                                .test_support()
                                .text_xs()
                                .text_color(theme.danger)
                                .child(error),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("↵ Rename · Esc Cancel"),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        Button::new("rename-symbol-cancel")
                                            .ghost()
                                            .small()
                                            .label("Cancel")
                                            .on_click(move |_, window, cx| {
                                                cx.stop_propagation();
                                                on_dismiss_btn(window, cx);
                                            }),
                                    )
                                    .child(
                                        Button::new("rename-symbol-submit")
                                            .primary()
                                            .small()
                                            .label("Rename")
                                            .on_click(move |_, window, cx| {
                                                cx.stop_propagation();
                                                on_submit_btn(window, cx);
                                            }),
                                    ),
                            ),
                    ),
            );

        let viewport = window.viewport_size();
        let open_above = trigger.bottom() + px(160.) > viewport.height && trigger.top() > px(140.);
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
