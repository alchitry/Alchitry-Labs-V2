use gpui_kit::{
    App, BoxShadow, ElementId, Hsla, SharedString, Styled, black,
    component::{
        ActiveTheme, Icon,
        button::{Button, ButtonCustomVariant, ButtonVariants},
    },
    prelude::FluentBuilder as _,
    px, rgb,
};

use super::labs_button::LabsButton;

/// Global multiplier applied to all tactile widget drop and inset shadow
/// opacities (`1.0` matches the original calibrated shadow intensity).
pub(crate) const WIDGET_SHADOW_INTENSITY: f32 = 0.6;

#[inline]
pub(crate) fn scaled_shadow_alpha(base_alpha: f32) -> f32 {
    (base_alpha * WIDGET_SHADOW_INTENSITY).clamp(0.0, 1.0)
}

/// Two-layer outer drop shadow for raised, borderless buttons.
pub(crate) fn raised_button_shadow(is_dark: bool) -> Vec<BoxShadow> {
    let (primary_alpha, tight_alpha) = if is_dark { (0.52, 0.34) } else { (0.18, 0.11) };
    vec![
        BoxShadow::new(
            px(0.),
            px(2.),
            black().alpha(scaled_shadow_alpha(primary_alpha)),
        )
        .blur_radius(px(4.)),
        BoxShadow::new(
            px(0.),
            px(1.),
            black().alpha(scaled_shadow_alpha(tight_alpha)),
        )
        .blur_radius(px(1.5)),
    ]
}

/// Two-layer inner inset shadow for pressed push buttons and enabled toggles,
/// making the button appear physically latched / pressed in.
pub(crate) fn pressed_button_shadow(is_dark: bool) -> Vec<BoxShadow> {
    let (primary_alpha, tight_alpha) = if is_dark { (0.62, 0.36) } else { (0.24, 0.14) };
    vec![
        BoxShadow::new(
            px(0.),
            px(2.),
            black().alpha(scaled_shadow_alpha(primary_alpha)),
        )
        .blur_radius(px(5.))
        .inset(),
        BoxShadow::new(
            px(0.),
            px(1.),
            black().alpha(scaled_shadow_alpha(tight_alpha)),
        )
        .blur_radius(px(2.))
        .inset(),
    ]
}

/// Recessed inner shadow for slider/track containers (such as `MultiSlider`) so
/// the flat sliding indicator appears to glide inside the slot.
pub(crate) fn recessed_container_shadow(is_dark: bool) -> Vec<BoxShadow> {
    let (primary_alpha, tight_alpha) = if is_dark { (0.56, 0.34) } else { (0.20, 0.12) };
    vec![
        BoxShadow::new(
            px(0.),
            px(2.),
            black().alpha(scaled_shadow_alpha(primary_alpha)),
        )
        .blur_radius(px(4.))
        .inset(),
        BoxShadow::new(
            px(0.),
            px(1.),
            black().alpha(scaled_shadow_alpha(tight_alpha)),
        )
        .blur_radius(px(1.5))
        .inset(),
    ]
}

/// Three-layer outer drop shadow for floating popups and anchored popovers
/// (board loader, board/backend pickers, hover/rename/code-actions popovers,
/// and drag overlays), calibrated for crisp visibility in both Dark and Light themes.
pub(crate) fn popup_shadow(is_dark: bool) -> Vec<BoxShadow> {
    let (ambient_alpha, mid_alpha, contact_alpha) = if is_dark {
        (0.55, 0.45, 0.35)
    } else {
        (0.18, 0.14, 0.10)
    };
    vec![
        BoxShadow::new(
            px(0.),
            px(8.),
            black().alpha(scaled_shadow_alpha(ambient_alpha)),
        )
        .blur_radius(px(14.))
        .spread_radius(px(-2.)),
        BoxShadow::new(
            px(0.),
            px(4.),
            black().alpha(scaled_shadow_alpha(mid_alpha)),
        )
        .blur_radius(px(6.))
        .spread_radius(px(-1.)),
        BoxShadow::new(
            px(0.),
            px(1.5),
            black().alpha(scaled_shadow_alpha(contact_alpha)),
        )
        .blur_radius(px(2.5)),
    ]
}

/// Deep three-layer outer drop shadow for high-elevation floating overlays
/// (Command Palette and References overlay).
pub(crate) fn overlay_shadow(is_dark: bool) -> Vec<BoxShadow> {
    let (ambient_alpha, mid_alpha, contact_alpha) = if is_dark {
        (0.65, 0.48, 0.36)
    } else {
        (0.22, 0.16, 0.10)
    };
    vec![
        BoxShadow::new(
            px(0.),
            px(14.),
            black().alpha(scaled_shadow_alpha(ambient_alpha)),
        )
        .blur_radius(px(24.))
        .spread_radius(px(-4.)),
        BoxShadow::new(
            px(0.),
            px(6.),
            black().alpha(scaled_shadow_alpha(mid_alpha)),
        )
        .blur_radius(px(10.))
        .spread_radius(px(-2.)),
        BoxShadow::new(
            px(0.),
            px(2.),
            black().alpha(scaled_shadow_alpha(contact_alpha)),
        )
        .blur_radius(px(3.)),
    ]
}

/// Extension helpers for applying Alchitry Labs' borderless tactile shadow
/// treatments and flat disabled state to `gpui_kit` [`Button`]s.
pub(crate) trait LabsButtonExt: Sized {
    /// Applies the standard raised outer drop shadow at rest and flips to an
    /// inner inset shadow while pressed.
    fn raised(self, cx: &App) -> Self;

    /// Applies the latched/pressed-in inner inset shadow at rest.
    fn pressed_in(self, cx: &App) -> Self;

    /// Marks the button disabled and clears its drop shadow so disabled raised
    /// buttons sit flat instead of casting shadows beneath dimmed surfaces.
    fn disabled_flat(self, disabled: bool) -> Self;
}

impl LabsButtonExt for Button {
    fn raised(self, cx: &App) -> Self {
        let is_dark = cx.theme().is_dark();
        let pressed = pressed_button_shadow(is_dark);
        self.shadow(raised_button_shadow(is_dark))
            .active(move |style| style.shadow(pressed))
    }

    fn pressed_in(self, cx: &App) -> Self {
        let is_dark = cx.theme().is_dark();
        let pressed = pressed_button_shadow(is_dark);
        self.shadow(pressed.clone())
            .active(move |style| style.shadow(pressed))
    }

    fn disabled_flat(mut self, disabled: bool) -> Self {
        if disabled {
            // Clear any explicit opaque resting background (e.g. from
            // `subtle_danger_button`) so `gpui-component`'s disabled variant
            // background is not overwritten when `instance_style` replays.
            self.style().background = None;
        }
        gpui_kit::base::Disableable::disabled(self, disabled)
            .when(disabled, |btn| btn.shadow_none())
    }
}

/// Solid Alchitry gold primary call-to-action button (borderless, raised outer
/// shadow, pressed inner shadow on click).
pub(crate) fn primary_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> LabsButton {
    LabsButton::new(id).primary().label(label).raised(cx)
}

/// Borderless elevated secondary action button (neutral surface, raised outer
/// shadow, pressed inner shadow on click).
pub(crate) fn secondary_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> LabsButton {
    LabsButton::new(id).secondary().label(label).raised(cx)
}

/// Solid red destructive / active-abort button (borderless, raised outer
/// shadow, pressed inner shadow on click).
pub(crate) fn danger_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> LabsButton {
    LabsButton::new(id).danger().label(label).raised(cx)
}

/// Soft red-tinted borderless button for inline or secondary destructive
/// actions (e.g., Erase Flash, Unassign, failure time jump).
pub(crate) fn subtle_danger_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> LabsButton {
    let is_dark = cx.theme().is_dark();
    let (bg, hover, active, fg): (Hsla, Hsla, Hsla, Hsla) = if is_dark {
        (
            rgb(0x4a2222).into(),
            rgb(0x562828).into(),
            rgb(0x3a1b1b).into(),
            rgb(0xff7373).into(),
        )
    } else {
        (
            rgb(0xfce0e0).into(),
            rgb(0xf5d3d3).into(),
            rgb(0xeec2c2).into(),
            rgb(0x9e1414).into(),
        )
    };
    // `ButtonVariant::Custom` paints `.color()` at 20% opacity at rest, which
    // lets the outer drop shadow bleed through. Setting `.bg(bg)` gives an
    // opaque resting fill while hover/active states override it cleanly and
    // `disabled_flat(true)` clears it for the dimmed disabled fill.
    LabsButton::new(id)
        .custom(
            ButtonCustomVariant::new(cx)
                .color(bg)
                .foreground(fg)
                .hover(hover)
                .hover_foreground(fg)
                .active(active),
        )
        .bg(bg)
        .label(label)
        .raised(cx)
}

/// Flat transparent ghost action button for low-emphasis actions (3-button
/// dialog Cancel, Dismiss, inline row links).
pub(crate) fn ghost_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> LabsButton {
    LabsButton::new(id).ghost().label(label)
}

/// Raised borderless dropdown trigger button with a trailing dropdown caret.
pub(crate) fn dropdown_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> LabsButton {
    secondary_button(id, label, cx).dropdown_caret(true)
}

/// Quiet icon-only push button (ghost, medium by default, no `aria-pressed`
/// toggle semantics) for close, clear, navigation, and utility icon actions.
pub(crate) fn icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    tooltip: impl Into<SharedString>,
) -> LabsButton {
    let tooltip = tooltip.into();
    LabsButton::new(id)
        .ghost()
        .icon(icon.into())
        .accessibility_label(tooltip.clone())
        .tooltip(tooltip)
}

/// Raised borderless icon-only push button (secondary surface, medium by
/// default, outer drop shadow, pressed inner shadow on click) for toolbar
/// transport & nav controls.
pub(crate) fn secondary_icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    tooltip: impl Into<SharedString>,
    cx: &App,
) -> LabsButton {
    let tooltip = tooltip.into();
    LabsButton::new(id)
        .secondary()
        .icon(icon.into())
        .accessibility_label(tooltip.clone())
        .tooltip(tooltip)
        .raised(cx)
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Styled, TestAppContext};

    use crate::ui::toggle_button;

    use super::{
        LabsButtonExt, overlay_shadow, popup_shadow, pressed_button_shadow, raised_button_shadow,
        recessed_container_shadow, secondary_button, subtle_danger_button,
    };

    #[test]
    fn raised_shadows_are_outer_and_pressed_shadows_are_inset() {
        for is_dark in [true, false] {
            let raised = raised_button_shadow(is_dark);
            assert!(!raised.is_empty());
            assert!(raised.iter().all(|s| !s.inset));

            let pressed = pressed_button_shadow(is_dark);
            assert!(!pressed.is_empty());
            assert!(pressed.iter().all(|s| s.inset));

            let recessed = recessed_container_shadow(is_dark);
            assert!(!recessed.is_empty());
            assert!(recessed.iter().all(|s| s.inset));

            let popup = popup_shadow(is_dark);
            assert!(!popup.is_empty());
            assert!(popup.iter().all(|s| !s.inset));

            let overlay = overlay_shadow(is_dark);
            assert!(!overlay.is_empty());
            assert!(overlay.iter().all(|s| !s.inset));
        }

        assert!(popup_shadow(true)[0].color.a > popup_shadow(false)[0].color.a);
        assert!(overlay_shadow(true)[0].color.a > overlay_shadow(false)[0].color.a);
    }

    #[gpui_kit::test]
    fn button_shadow_helpers_apply_outer_inset_and_flat_disabled_states(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);

            let mut raised = secondary_button("test-raised", "Click", cx);
            let raised_shadows = raised
                .style()
                .box_shadow
                .as_ref()
                .expect("raised button should set outer box_shadow");
            assert!(!raised_shadows.is_empty());
            assert!(raised_shadows.iter().all(|s| !s.inset));

            let mut active_toggle = toggle_button("test-toggle-on", "On", true, cx);
            let toggle_shadows = active_toggle
                .style()
                .box_shadow
                .as_ref()
                .expect("active toggle should set inset box_shadow");
            assert!(!toggle_shadows.is_empty());
            assert!(toggle_shadows.iter().all(|s| s.inset));

            let mut disabled_raised =
                secondary_button("test-disabled", "Click", cx).disabled_flat(true);
            let disabled_shadows = disabled_raised
                .style()
                .box_shadow
                .as_ref()
                .expect("disabled_flat(true) should explicitly clear box_shadow");
            assert!(
                disabled_shadows.is_empty(),
                "disabled_flat(true) must clear drop shadows so disabled buttons sit flat"
            );

            let mut disabled_toggle =
                toggle_button("test-disabled-toggle", "On", true, cx).disabled_flat(true);
            let disabled_toggle_shadows = disabled_toggle
                .style()
                .box_shadow
                .as_ref()
                .expect("disabled_flat(true) should explicitly clear inset box_shadow");
            assert!(disabled_toggle_shadows.is_empty());

            let mut subtle_danger = subtle_danger_button("test-subtle-danger", "Erase", cx);
            assert!(
                subtle_danger.style().background.is_some(),
                "subtle_danger_button should set an opaque resting background"
            );
            let mut subtle_danger_disabled =
                subtle_danger_button("test-subtle-danger-dis", "Erase", cx).disabled_flat(true);
            assert!(
                subtle_danger_disabled.style().background.is_none(),
                "disabled_flat(true) must clear explicit resting background"
            );
        });
    }
}
