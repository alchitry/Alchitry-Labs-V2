use std::rc::Rc;

use gpui_kit::{
    App, ClickEvent, ElementId, InteractiveElement, IntoElement, ParentElement, RenderOnce, Role,
    SharedString, StatefulInteractiveElement, Styled, Toggled, Window,
    base::{StyledExt as _, TestSupportExt as _},
    component::{ActiveTheme, button::ButtonVariants},
    div,
    prelude::FluentBuilder as _,
    px,
};

use super::{labs_button::LabsButton, style::LabsButtonExt};
use crate::ui::labs_tooltip;

type ToggleClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// A reusable borderless labeled toggle button:
/// - **Inactive:** raised neutral surface with an outer drop shadow (dips into
///   an inner shadow while clicked).
/// - **Active:** Alchitry gold primary surface with an inner inset shadow so it
///   reads as physically pressed in and latched.
///
/// Neither state draws a border, so toggling never changes layout dimensions.
pub(crate) fn toggle_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    cx: &App,
) -> LabsButton {
    LabsButton::new(id)
        .label(label)
        .toggled(active)
        .when(active, |button| button.primary().pressed_in(cx))
        .when(!active, |button| button.secondary().raised(cx))
}

/// Lightweight, single-element compact toggle pill sized for dense repeating table
/// rows (e.g., hardware debugger per-signal/per-bit controls).
///
/// Avoids per-row drop-shadow and nested wrapper overhead at 144 FPS while exposing
/// proper button accessibility semantics (`Role::Button`, `aria_toggled`, `aria_label`),
/// theme-aware hover feedback, [`labs_tooltip`] tooltips, and `test_support()` hooks.
#[derive(IntoElement)]
pub(crate) struct CompactToggleButton {
    id: ElementId,
    label: SharedString,
    active: bool,
    tooltip: Option<SharedString>,
    accessibility_label: Option<SharedString>,
    on_click: Option<ToggleClickHandler>,
}

impl CompactToggleButton {
    pub(crate) fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        active: bool,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            active,
            tooltip: None,
            accessibility_label: None,
            on_click: None,
        }
    }

    pub(crate) fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    #[allow(dead_code)]
    pub(crate) fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

    pub(crate) fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

/// Constructs a lightweight [`CompactToggleButton`] pill for dense repeating rows.
pub(crate) fn compact_toggle_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
) -> CompactToggleButton {
    CompactToggleButton::new(id, label, active)
}

impl RenderOnce for CompactToggleButton {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let bg = if self.active {
            theme.primary
        } else {
            theme.secondary
        };
        let fg = if self.active {
            theme.primary_foreground
        } else {
            theme.secondary_foreground
        };
        let hover_bg = if self.active {
            theme.primary.opacity(0.9)
        } else {
            theme.secondary_hover
        };
        let aria_label = self
            .accessibility_label
            .or_else(|| self.tooltip.clone())
            .unwrap_or_else(|| self.label.clone());

        div()
            .id(self.id)
            .test_support()
            .role(Role::Button)
            .aria_toggled(if self.active {
                Toggled::True
            } else {
                Toggled::False
            })
            .aria_label(aria_label)
            .h(px(20.0))
            .min_w(px(22.0))
            .px_1p5()
            .flex()
            .items_center()
            .justify_center()
            .rounded_sm()
            .bg(bg)
            .text_color(fg)
            .text_xs()
            .font_semibold()
            .cursor_pointer()
            .hover(move |el| el.bg(hover_bg))
            .when_some(self.tooltip, |el, tip| {
                el.tooltip(move |window, cx| labs_tooltip(tip.clone(), window, cx))
            })
            .when_some(self.on_click, |el, handler| {
                el.on_click(move |event, window, cx| handler(event, window, cx))
            })
            .child(self.label)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    use gpui_kit::{
        AppContext as _, Context, Element as _, IntoElement, ParentElement, Render, RenderOnce,
        Role, TestAppContext, Toggled, Window, accesskit, canvas, div, test::TestWindowExt as _,
    };

    use super::compact_toggle_button;

    #[gpui_kit::test]
    fn compact_toggle_button_exposes_button_role_toggled_state_and_handles_clicks(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);

        type Captured = Arc<Mutex<Option<(accesskit::Node, accesskit::Node)>>>;
        struct Probe {
            captured: Captured,
            active: Arc<AtomicBool>,
        }

        impl Render for Probe {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let captured = self.captured.clone();
                let active_now = self.active.load(Ordering::SeqCst);
                let active_for_click = self.active.clone();
                let view = cx.entity().clone();
                div()
                    .child(canvas(
                        move |_, window, cx| {
                            let mut inspect = |btn: super::CompactToggleButton| {
                                let el = btn.render(window, cx).into_element();
                                let role = el.a11y_role().unwrap_or(Role::GenericContainer);
                                let mut node = accesskit::Node::new(role);
                                el.write_a11y_info(&mut node);
                                node
                            };
                            let on = inspect(
                                compact_toggle_button("probe-on", "±", true)
                                    .tooltip("Interpret as signed")
                                    .on_click(|_, _, _| {}),
                            );
                            let off = inspect(
                                compact_toggle_button("probe-off", "∿", false)
                                    .accessibility_label("Analog trace mode")
                                    .tooltip("Display as analog waveform")
                                    .on_click(|_, _, _| {}),
                            );
                            *captured.lock().unwrap() = Some((on, off));
                        },
                        |_, _, _, _| {},
                    ))
                    .child(
                        compact_toggle_button("interactive-pill", "±", active_now)
                            .tooltip("Toggle signed")
                            .on_click(move |_, _, cx| {
                                active_for_click.fetch_xor(true, Ordering::SeqCst);
                                view.update(cx, |_, cx| cx.notify());
                            }),
                    )
            }
        }

        let captured: Captured = Arc::new(Mutex::new(None));
        let active = Arc::new(AtomicBool::new(false));
        let window_handle = cx.add_window({
            let captured = captured.clone();
            let active = active.clone();
            move |_, _| Probe { captured, active }
        });

        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("interactive-pill").label(),
                Some("Toggle signed")
            );
            window.click("interactive-pill", cx);
            window.render_frame(cx);
        })
        .unwrap();

        assert!(
            active.load(Ordering::SeqCst),
            "clicking compact_toggle_button must invoke on_click"
        );

        let (on, off) = captured
            .lock()
            .unwrap()
            .take()
            .expect("captured a11y nodes");
        assert_eq!(on.role(), Role::Button);
        assert_eq!(on.label(), Some("Interpret as signed"));
        assert_eq!(on.toggled(), Some(Toggled::True));
        assert_eq!(off.role(), Role::Button);
        assert_eq!(off.label(), Some("Analog trace mode"));
        assert_eq!(off.toggled(), Some(Toggled::False));
    }
}
