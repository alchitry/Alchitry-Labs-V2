use gpui_kit::{
    App, ElementId, Hsla, ParentElement, SharedString, Styled,
    base::Selectable,
    component::{
        ActiveTheme, Icon,
        button::{Button, ButtonCustomVariant, ButtonRounded, ButtonVariants},
    },
    transparent_black,
};

#[derive(Clone, Copy, Debug, PartialEq)]
struct ToggleIconColors {
    bg: Hsla,
    hover_bg: Hsla,
    active_bg: Hsla,
    fg: Hsla,
    hover_fg: Hsla,
}

fn toggle_icon_colors(
    active: bool,
    button_primary: Hsla,
    button_primary_hover: Hsla,
    button_primary_active: Hsla,
    button_primary_foreground: Hsla,
    foreground: Hsla,
    muted_foreground: Hsla,
) -> ToggleIconColors {
    if active {
        ToggleIconColors {
            bg: button_primary,
            hover_bg: button_primary_hover,
            active_bg: button_primary_active,
            fg: button_primary_foreground,
            hover_fg: button_primary_foreground,
        }
    } else {
        ToggleIconColors {
            bg: transparent_black(),
            hover_bg: foreground.alpha(0.1),
            active_bg: foreground.alpha(0.16),
            fg: muted_foreground,
            hover_fg: foreground,
        }
    }
}

/// A reusable square icon toggle button that uses the Alchitry accent color
/// (`theme.button_primary`) as its background when enabled and always carries a
/// tooltip and accessibility label.
pub(crate) fn toggle_icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    tooltip: impl Into<SharedString>,
    active: bool,
    cx: &App,
) -> Button {
    let theme = cx.theme();
    let colors = toggle_icon_colors(
        active,
        theme.button_primary,
        theme.button_primary_hover,
        theme.button_primary_active,
        theme.button_primary_foreground,
        theme.foreground,
        theme.muted_foreground,
    );
    let tooltip = tooltip.into();

    Button::new(id)
        .selected(active)
        .toggled(active)
        .custom(
            ButtonCustomVariant::new(cx)
                .color(colors.bg)
                .foreground(colors.fg)
                .hover(colors.hover_bg)
                .hover_foreground(colors.hover_fg)
                .active(colors.active_bg),
        )
        .rounded(ButtonRounded::Medium)
        .flex_shrink_0()
        .size_7()
        .p_0()
        .child(icon.into().size_4())
        .accessibility_label(tooltip.clone())
        .tooltip(tooltip)
}
