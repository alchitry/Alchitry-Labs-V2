use gpui_kit::{
    App, BoxShadow, Div, ElementId, InteractiveElement, Stateful, StatefulInteractiveElement,
    Styled,
    component::{ActiveTheme, Colorize},
    div, px,
};

use super::buttons::{pressed_button_shadow, raised_button_shadow};

/// A bordered, rounded card container for grouping related information and controls.
pub(crate) fn card(cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .border_1()
        .border_color(cx.theme().border)
        .rounded(cx.theme().radius)
}

/// A tactile borderless selectable card (such as a template or preset choice):
/// raised with an outer drop shadow when unselected, and latched/pressed-in
/// with a warm gold tint and 3px left gold accent bar when selected.
pub(crate) fn selectable_card(id: impl Into<ElementId>, selected: bool, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let is_dark = theme.is_dark();
    let hover_bg = if selected {
        theme
            .background
            .mix(theme.primary, if is_dark { 0.25 } else { 0.20 })
    } else {
        theme.button_secondary_hover
    };
    let pressed = pressed_button_shadow(is_dark);

    if selected {
        let mut selected_shadows = pressed_button_shadow(is_dark);
        selected_shadows.push(
            BoxShadow::new(px(3.), px(0.), theme.primary)
                .blur_radius(px(0.))
                .inset(),
        );
        div()
            .id(id)
            .flex()
            .flex_col()
            .gap_1()
            .rounded(theme.radius)
            .px_3()
            .py_2()
            .cursor_pointer()
            .bg(theme
                .background
                .mix(theme.primary, if is_dark { 0.20 } else { 0.14 }))
            .shadow(selected_shadows)
            .hover(move |style| style.bg(hover_bg))
    } else {
        div()
            .id(id)
            .flex()
            .flex_col()
            .gap_1()
            .rounded(theme.radius)
            .px_3()
            .py_2()
            .cursor_pointer()
            .bg(theme.button_secondary)
            .shadow(raised_button_shadow(is_dark))
            .hover(move |style| style.bg(hover_bg))
            .active(move |style| style.shadow(pressed))
    }
}
