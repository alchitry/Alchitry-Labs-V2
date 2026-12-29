use gpui_kit::{
    App, ElementId, SharedString, Styled,
    component::{
        Icon,
        button::{Button, ButtonRounded, ButtonVariants},
    },
    prelude::FluentBuilder as _,
};

use super::style::LabsButtonExt;

/// A reusable borderless square icon toggle button:
/// - **Inactive:** raised neutral surface with an outer drop shadow.
/// - **Active:** Alchitry gold surface with an inner inset shadow so it looks
///   pressed in, preserving working hover feedback (unlike `ButtonCustomVariant`
///   with `.selected(true)`).
///
/// Defaults to `Size::Medium` (`size_8`). Callers can chain `.small()` /
/// `.with_size(...)` if another size tier is needed.
pub(crate) fn toggle_icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    tooltip: impl Into<SharedString>,
    active: bool,
    cx: &App,
) -> Button {
    let tooltip = tooltip.into();

    Button::new(id)
        .toggled(active)
        .rounded(ButtonRounded::Medium)
        .flex_shrink_0()
        .icon(icon.into())
        .accessibility_label(tooltip.clone())
        .tooltip(tooltip)
        .when(active, |button| button.primary().pressed_in(cx))
        .when(!active, |button| button.secondary().raised(cx))
}
