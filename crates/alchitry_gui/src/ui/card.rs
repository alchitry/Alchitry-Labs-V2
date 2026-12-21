use gpui_kit::{
    App, Div, ElementId, InteractiveElement, Stateful, Styled, component::ActiveTheme, div,
};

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

/// A selectable bordered card (such as a template or preset choice) that
/// highlights its border and background when selected.
pub(crate) fn selectable_card(
    id: impl Into<ElementId>,
    selected: bool,
    cx: &App,
) -> Stateful<Div> {
    let mut item = div()
        .id(id)
        .flex()
        .flex_col()
        .gap_1()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(if selected {
            cx.theme().foreground
        } else {
            cx.theme().border
        })
        .p_2();
    if selected {
        item = item.bg(cx.theme().border.alpha(0.18));
    }
    item
}
