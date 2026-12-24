use gpui_kit::{
    ElementId, SharedString, Styled,
    component::button::{Button, ButtonVariants},
    prelude::FluentBuilder as _,
    transparent_black,
};

/// A reusable labeled toggle/selector button that switches between the filled
/// primary accent style when active and the outline style when inactive.
///
/// Both states keep a 1px border footprint (using a transparent border while
/// active) so toggling never changes the button's width or shifts adjacent
/// controls.
pub(crate) fn toggle_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
) -> Button {
    Button::new(id)
        .label(label)
        .toggled(active)
        .when(active, |button| {
            button
                .primary()
                .border_1()
                .border_color(transparent_black())
                .active(|style| style.border_color(transparent_black()))
        })
        .when(!active, |button| button.outline())
}
