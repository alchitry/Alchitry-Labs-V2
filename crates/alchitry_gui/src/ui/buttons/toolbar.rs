use gpui_kit::{
    App, ElementId, Hsla, ParentElement, SharedString, Styled,
    component::{
        ActiveTheme, Colorize, Icon,
        button::{Button, ButtonCustomVariant, ButtonRounded, ButtonVariants},
    },
    relative, rgb,
};

/// A titlebar window-control icon button (e.g. minimize, maximize) that fills
/// the bar's height with a 1:1 aspect ratio and a subtle hover/active fill.
pub(crate) fn toolbar_icon_button(
    cx: &App,
    id: impl Into<ElementId>,
    icon_path: &'static str,
    tooltip: impl Into<SharedString>,
) -> Button {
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
) -> Button {
    let theme = cx.theme();
    let foreground = theme.foreground;
    let (hover, active) = toolbar_button_colors(theme.title_bar, foreground);
    toolbar_icon_button_with_colors(cx, id, icon, 0.7, tooltip, hover, active, foreground)
}

/// The standard titlebar close button with a red hover/active state matching
/// both the main window and dialog windows.
pub(crate) fn titlebar_close_button(cx: &App, id: impl Into<ElementId>) -> Button {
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
) -> Button {
    let tooltip = tooltip.into();
    Button::new(id)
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
        .child(icon.into().size(relative(icon_scale)))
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

#[cfg(test)]
mod tests {
    use super::{titlebar_close_button_colors, toolbar_button_colors};
    use gpui_kit::{Hsla, component::Colorize, rgb};

    #[test]
    fn toolbar_colors_are_subtle_in_the_dark_theme() {
        let title_bar: Hsla = rgb(0x232323).into();
        let foreground: Hsla = rgb(0xffffff).into();
        let (hover, active) = toolbar_button_colors(title_bar, foreground);

        assert_eq!(hover, title_bar.mix(foreground, 0.05));
        assert_eq!(active, title_bar.mix(foreground, 0.1));
        assert!(hover.l > title_bar.l);
        assert!(active.l > hover.l);
    }

    #[test]
    fn toolbar_colors_are_subtle_in_the_light_theme() {
        let title_bar: Hsla = rgb(0xf0f0f0).into();
        let foreground: Hsla = rgb(0x000000).into();
        let (hover, active) = toolbar_button_colors(title_bar, foreground);

        assert_eq!(hover, title_bar.mix(foreground, 0.05));
        assert_eq!(active, title_bar.mix(foreground, 0.1));
        assert!(hover.l < title_bar.l);
        assert!(active.l < hover.l);
    }

    #[test]
    fn titlebar_close_button_keeps_its_red_active_color() {
        let danger: Hsla = rgb(0xce1111).into();
        let dark_foreground: Hsla = rgb(0xffffff).into();
        let light_foreground: Hsla = rgb(0x000000).into();

        let (hover, active) = titlebar_close_button_colors(danger, dark_foreground);
        assert_eq!(hover, danger);
        assert_eq!(active, danger.mix(dark_foreground, 0.2));

        let (_, active) = titlebar_close_button_colors(danger, light_foreground);
        assert_eq!(active, danger.mix(light_foreground, 0.2));
    }
}
