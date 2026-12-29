use gpui_kit::{
    App, ElementId, Hsla, IntoElement, ParentElement, SharedString, Styled,
    component::{
        ActiveTheme, Colorize, Icon,
        button::{ButtonCustomVariant, ButtonRounded, ButtonVariants},
    },
    div, relative, rgb,
};

use super::labs_button::LabsButton;

/// A titlebar window-control icon button (e.g. minimize, maximize) that fills
/// the bar's height with a 1:1 aspect ratio and a subtle hover/active fill.
pub(crate) fn toolbar_icon_button(
    cx: &App,
    id: impl Into<ElementId>,
    icon_path: &'static str,
    tooltip: impl Into<SharedString>,
) -> LabsButton {
    let theme = cx.theme();
    let foreground = theme.foreground;
    let (hover, active) = toolbar_button_colors(theme.title_bar, foreground);
    let control_alpha = if theme.is_dark() { 0.5 } else { 0.75 };
    toolbar_icon_button_with_colors(
        cx,
        id,
        Icon::default().path(icon_path),
        0.5,
        tooltip,
        hover,
        active,
        foreground,
    )
    .text_color(theme.muted_foreground.alpha(control_alpha))
}

/// A full-height square toolbar action button with a larger icon and tooltip.
pub(crate) fn toolbar_action_button(
    cx: &App,
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    tooltip: impl Into<SharedString>,
) -> LabsButton {
    let theme = cx.theme();
    let foreground = theme.foreground;
    let (hover, active) = toolbar_button_colors(theme.title_bar, foreground);
    toolbar_icon_button_with_colors(cx, id, icon, 0.7, tooltip, hover, active, foreground)
}

/// A full-height square toolbar action button highlighted in the Alchitry gold
/// accent (e.g. when the Hardware Debugger is enabled for project builds).
///
/// Uses the same neutral hover and active background fill as
/// [`toolbar_action_button`] so only the icon foreground is accented.
pub(crate) fn toolbar_action_button_accent(
    cx: &App,
    id: impl Into<ElementId>,
    content: impl IntoElement,
    tooltip: impl Into<SharedString>,
) -> LabsButton {
    let theme = cx.theme();
    let accent = theme.primary;
    let (hover, active) = toolbar_button_colors(theme.title_bar, theme.foreground);
    toolbar_button_with_content(
        cx,
        id,
        div()
            .size(relative(0.7))
            .flex()
            .items_center()
            .justify_center()
            .child(content),
        tooltip,
        hover,
        active,
        accent,
    )
}

/// The standard titlebar close button with a red hover/active state matching
/// both the main window and dialog windows.
pub(crate) fn titlebar_close_button(cx: &App, id: impl Into<ElementId>) -> LabsButton {
    let theme = cx.theme();
    let danger = theme.danger;
    let hover_foreground: Hsla = rgb(0xffffff).into();
    let (hover, active) = titlebar_close_button_colors(danger, hover_foreground);
    let control_alpha = if theme.is_dark() { 0.5 } else { 0.75 };
    toolbar_icon_button_with_colors(
        cx,
        id,
        Icon::default().path("alchitry/icons/close.svg"),
        0.5,
        "Close",
        hover,
        active,
        hover_foreground,
    )
    .text_color(theme.muted_foreground.alpha(control_alpha))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn toolbar_icon_button_with_colors(
    cx: &App,
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    icon_scale: f32,
    tooltip: impl Into<SharedString>,
    hover: Hsla,
    active: Hsla,
    foreground: Hsla,
) -> LabsButton {
    toolbar_button_with_content(
        cx,
        id,
        icon.into().size(relative(icon_scale)),
        tooltip,
        hover,
        active,
        foreground,
    )
}

#[allow(clippy::too_many_arguments)]
fn toolbar_button_with_content(
    cx: &App,
    id: impl Into<ElementId>,
    content: impl IntoElement,
    tooltip: impl Into<SharedString>,
    hover: Hsla,
    active: Hsla,
    foreground: Hsla,
) -> LabsButton {
    let tooltip = tooltip.into();
    LabsButton::new(id)
        .custom(
            ButtonCustomVariant::new(cx)
                .foreground(foreground)
                .hover_foreground(foreground)
                .hover(hover)
                .active(active),
        )
        .rounded(ButtonRounded::None)
        .flex_shrink_0()
        .h_full()
        .w_auto()
        .aspect_square()
        .p_0()
        .child(content)
        .accessibility_label(tooltip.clone())
        .tooltip(tooltip)
}

fn toolbar_button_colors(title_bar: Hsla, foreground: Hsla) -> (Hsla, Hsla) {
    (
        title_bar.mix(foreground, 0.05),
        title_bar.mix(foreground, 0.1),
    )
}

fn titlebar_close_button_colors(danger: Hsla, foreground: Hsla) -> (Hsla, Hsla) {
    (danger, danger.mix(foreground, 0.2))
}
