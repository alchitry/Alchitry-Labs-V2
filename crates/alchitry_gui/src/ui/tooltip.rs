use gpui_kit::{
    AnyView, App, SharedString, Styled, Window,
    component::{ActiveTheme, tooltip::Tooltip},
};

use super::buttons::popup_shadow;

/// Builds a `Tooltip` styled with Alchitry Labs' theme-aware [`popup_shadow`]
/// (scaled by `WIDGET_SHADOW_INTENSITY`) instead of `gpui-component`'s default
/// `.shadow_md()`.
pub(crate) fn labs_tooltip(
    text: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    let is_dark = cx.theme().is_dark();
    Tooltip::new(text.into())
        .shadow(popup_shadow(is_dark))
        .build(window, cx)
}
