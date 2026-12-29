use gpui_kit::{
    App, ElementId, SharedString,
    component::button::{Button, ButtonVariants},
    prelude::FluentBuilder as _,
};

use super::style::LabsButtonExt;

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
) -> Button {
    Button::new(id)
        .label(label)
        .toggled(active)
        .when(active, |button| button.primary().pressed_in(cx))
        .when(!active, |button| button.secondary().raised(cx))
}
