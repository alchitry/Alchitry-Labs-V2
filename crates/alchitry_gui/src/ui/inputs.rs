//! Unified borderless recessed text box & number input helpers matching
//! Alchitry Labs' tactile shadow system (Option 1: Recessed Well + 2px Gold
//! Bottom Accent Bar on focus, 2px Danger Red Bottom Accent Bar on error,
//! and flat muted surface when disabled).

use gpui_base::motion::spring;
use gpui_kit::{
    AnyElement, App, BoxShadow, ElementId, Entity, Focusable as _, Hsla, IntoElement, RenderOnce,
    SharedString, StyleRefinement, Styled, Window,
    base::Disableable,
    black,
    component::{
        ActiveTheme, Colorize, Sizable, Size, Theme,
        input::{Input, InputState, NumberInput},
    },
    prelude::FluentBuilder as _,
    px, rgb,
};

use crate::ui::{recessed_container_shadow, scaled_shadow_alpha};

/// Background surface for a recessed text input well across Dark and Light themes.
pub(crate) fn input_well_background(
    is_dark: bool,
    focused: bool,
    invalid: bool,
    disabled: bool,
) -> Hsla {
    if disabled {
        if is_dark {
            rgb(0x2b2b2b).into()
        } else {
            rgb(0xf0f2f5).into()
        }
    } else if invalid {
        if is_dark {
            rgb(0x2c1d1d).into()
        } else {
            rgb(0xfceaea).into()
        }
    } else if focused {
        if is_dark {
            rgb(0x232323).into()
        } else {
            rgb(0xf4f6f9).into()
        }
    } else if is_dark {
        rgb(0x1f1f1f).into()
    } else {
        rgb(0xe9ecf1).into()
    }
}

/// Blends the recessed well background smoothly across `focus_progress` in `0.0..=1.0`
/// while preserving fully opaque surfaces so inset shadows never bleed through.
pub(crate) fn input_well_background_for_focus(
    is_dark: bool,
    focus_progress: f32,
    invalid: bool,
    disabled: bool,
) -> Hsla {
    let resting = input_well_background(is_dark, false, invalid, disabled);
    if invalid || disabled {
        return resting;
    }
    let t = focus_progress.clamp(0.0, 1.0);
    if t <= 0.0 {
        return resting;
    }
    let focused = input_well_background(is_dark, true, false, false);
    if t >= 1.0 {
        return focused;
    }
    resting.mix(focused, t)
}

/// Inner shadow stack for a recessed text input well:
/// - **Disabled:** empty (flat surface, no shadow).
/// - **Invalid:** recessed well shadow + razor-sharp 2px danger bottom bar.
/// - **Focused (`focus_progress` in `0.0..=1.0`):** smoothly deepens the
///   recessed well shadow and fades the 2px gold bottom bar in/out.
/// - **Resting (`focus_progress == 0.0`):** standard recessed well shadow
///   (`recessed_container_shadow`).
pub(crate) fn input_well_shadows(
    is_dark: bool,
    focus_progress: f32,
    invalid: bool,
    disabled: bool,
    theme: &Theme,
) -> Vec<BoxShadow> {
    if disabled {
        return Vec::new();
    }

    let t = focus_progress.clamp(0.0, 1.0);
    let mut shadows = if !invalid && t > 0.0 {
        let lerp = |a: f32, b: f32| a + (b - a) * t;
        let (primary_alpha, tight_alpha) = if is_dark {
            (lerp(0.56, 0.68), lerp(0.34, 0.42))
        } else {
            (lerp(0.20, 0.24), lerp(0.12, 0.15))
        };
        vec![
            BoxShadow::new(
                px(0.),
                px(2.),
                black().alpha(scaled_shadow_alpha(primary_alpha)),
            )
            .blur_radius(px(lerp(4.0, 5.0)))
            .inset(),
            BoxShadow::new(
                px(0.),
                px(1.),
                black().alpha(scaled_shadow_alpha(tight_alpha)),
            )
            .blur_radius(px(lerp(1.5, 2.0)))
            .inset(),
        ]
    } else {
        recessed_container_shadow(is_dark)
    };

    if invalid {
        shadows.push(
            BoxShadow::new(px(0.), px(-2.), theme.danger)
                .blur_radius(px(0.))
                .inset(),
        );
    } else if t > 0.0 {
        shadows.push(
            BoxShadow::new(px(0.), px(-2.), theme.primary.alpha(theme.primary.a * t))
                .blur_radius(px(0.))
                .inset(),
        );
    }

    shadows
}

fn animated_input_well(
    state: &Entity<InputState>,
    invalid: bool,
    disabled: bool,
    window: &mut Window,
    cx: &mut App,
) -> (Hsla, Vec<BoxShadow>) {
    let focused = !disabled && state.read(cx).focus_handle(cx).is_focused(window);
    let spring_policy = cx
        .theme()
        .motion_tokens()
        .spring_control
        .with_travel(!disabled && !invalid);
    let focus_progress = spring(
        ElementId::from(("input-focus", state.entity_id())),
        if focused && !invalid {
            1.0_f32
        } else {
            0.0_f32
        },
        spring_policy,
        window,
        cx,
    )
    .clamp(0.0, 1.0);
    let theme = cx.theme();
    let is_dark = theme.is_dark();
    let bg = input_well_background_for_focus(is_dark, focus_progress, invalid, disabled);
    let shadows = input_well_shadows(is_dark, focus_progress, invalid, disabled, theme);
    (bg, shadows)
}

/// Borderless recessed text input wrapper around `gpui_kit::component::input::Input`.
///
/// Renders as a sunken well at rest, smoothly deepens and fades in a 2px
/// Alchitry gold bottom accent bar when focused, switches to a red-tinted well
/// with a 2px danger bottom accent bar when `invalid(true)`, and sits flat when
/// disabled.
#[derive(IntoElement)]
pub(crate) struct TextInput {
    state: Entity<InputState>,
    input: Input,
    disabled: bool,
    invalid: bool,
}

impl TextInput {
    pub(crate) fn new(state: &Entity<InputState>) -> Self {
        Self {
            state: state.clone(),
            input: Input::new(state).bordered(false).focus_bordered(false),
            disabled: false,
            invalid: false,
        }
    }

    pub(crate) fn id(mut self, id: impl Into<ElementId>) -> Self {
        self.input = self.input.id(id);
        self
    }

    pub(crate) fn cleanable(mut self, cleanable: bool) -> Self {
        self.input = self.input.cleanable(cleanable);
        self
    }

    pub(crate) fn prefix(mut self, prefix: impl IntoElement) -> Self {
        self.input = self.input.prefix(prefix);
        self
    }

    pub(crate) fn suffix(mut self, suffix: impl IntoElement) -> Self {
        self.input = self.input.suffix(suffix);
        self
    }

    pub(crate) fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }
}

impl Styled for TextInput {
    fn style(&mut self) -> &mut StyleRefinement {
        self.input.style()
    }
}

impl Sizable for TextInput {
    fn with_size(mut self, size: impl Into<Size>) -> Self {
        self.input = self.input.with_size(size);
        self
    }
}

impl Disableable for TextInput {
    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self.input = self.input.disabled(disabled);
        self
    }
}

impl RenderOnce for TextInput {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (bg, shadows) =
            animated_input_well(&self.state, self.invalid, self.disabled, window, cx);
        self.input
            .bg(bg)
            .when(shadows.is_empty(), |input| input.shadow_none())
            .when(!shadows.is_empty(), |input| input.shadow(shadows))
    }
}

/// Convenience constructor for a borderless recessed [`TextInput`].
pub(crate) fn text_input(state: &Entity<InputState>) -> TextInput {
    TextInput::new(state)
}

/// Borderless recessed spinbutton wrapper around `gpui_kit::component::input::NumberInput`.
#[derive(IntoElement)]
pub(crate) struct StyledNumberInput {
    state: Entity<InputState>,
    input: NumberInput,
    disabled: bool,
    invalid: bool,
}

impl StyledNumberInput {
    pub(crate) fn new(state: &Entity<InputState>) -> Self {
        Self {
            state: state.clone(),
            input: NumberInput::new(state).appearance(false),
            disabled: false,
            invalid: false,
        }
    }

    pub(crate) fn suffix(mut self, suffix: impl IntoElement) -> Self {
        self.input = self.input.suffix(suffix);
        self
    }

    pub(crate) fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.input = self.input.accessibility_label(label);
        self
    }

    #[allow(dead_code)]
    pub(crate) fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }

    #[allow(dead_code)]
    pub(crate) fn prefix(mut self, prefix: impl IntoElement) -> Self {
        self.input = self.input.prefix(prefix);
        self
    }
}

impl Styled for StyledNumberInput {
    fn style(&mut self) -> &mut StyleRefinement {
        self.input.style()
    }
}

impl Sizable for StyledNumberInput {
    fn with_size(mut self, size: impl Into<Size>) -> Self {
        self.input = self.input.with_size(size);
        self
    }
}

impl Disableable for StyledNumberInput {
    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self.input = self.input.disabled(disabled);
        self
    }
}

impl RenderOnce for StyledNumberInput {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (bg, shadows) =
            animated_input_well(&self.state, self.invalid, self.disabled, window, cx);
        self.input
            .bg(bg)
            .when(shadows.is_empty(), |input| input.shadow_none())
            .when(!shadows.is_empty(), |input| input.shadow(shadows))
    }
}

/// Convenience constructor for a borderless recessed [`StyledNumberInput`].
pub(crate) fn number_input(state: &Entity<InputState>) -> StyledNumberInput {
    StyledNumberInput::new(state)
}

#[allow(dead_code)]
fn _assert_into_element(input: TextInput, number: StyledNumberInput) -> (AnyElement, AnyElement) {
    (input.into_any_element(), number.into_any_element())
}

#[cfg(test)]
mod tests {
    use gpui_kit::{TestAppContext, component::ActiveTheme, px};

    use crate::theme::LabsTheme;

    use super::{input_well_background, input_well_background_for_focus, input_well_shadows};

    #[gpui_kit::test]
    fn input_well_shadows_match_resting_focused_invalid_and_disabled_states(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            for labs_theme in [LabsTheme::dark(), LabsTheme::light()] {
                labs_theme.apply(cx);
                let theme = cx.theme();
                let is_dark = theme.is_dark();

                let resting = input_well_shadows(is_dark, 0.0, false, false, theme);
                assert_eq!(resting.len(), 2);
                assert!(resting.iter().all(|s| s.inset));
                assert_eq!(
                    input_well_shadows(is_dark, -0.25, false, false, theme).len(),
                    2,
                    "negative progress clamps to resting"
                );

                let mid_fade = input_well_shadows(is_dark, 0.5, false, false, theme);
                assert_eq!(mid_fade.len(), 3);
                assert!(mid_fade.iter().all(|s| s.inset));
                let mid_bar = mid_fade.last().unwrap();
                assert_eq!(mid_bar.offset.y, px(-2.));
                assert_eq!(mid_bar.blur_radius, px(0.));
                assert!((mid_bar.color.a - theme.primary.a * 0.5).abs() < 1e-4);
                assert!(
                    mid_fade[0].color.a > resting[0].color.a,
                    "recessed well shadow deepens smoothly during focus fade"
                );

                let focused = input_well_shadows(is_dark, 1.0, false, false, theme);
                assert_eq!(focused.len(), 3);
                assert!(focused.iter().all(|s| s.inset));
                let focus_bar = focused.last().unwrap();
                assert_eq!(focus_bar.offset.y, px(-2.));
                assert_eq!(focus_bar.blur_radius, px(0.));
                assert_eq!(focus_bar.color, theme.primary);
                assert!(mid_fade[0].color.a < focused[0].color.a);
                assert_eq!(
                    input_well_shadows(is_dark, 1.5, false, false, theme)
                        .last()
                        .unwrap()
                        .color,
                    theme.primary,
                    "progress above 1.0 clamps to full focus bar"
                );

                let invalid = input_well_shadows(is_dark, 0.0, true, false, theme);
                assert_eq!(invalid.len(), 3);
                let error_bar = invalid.last().unwrap();
                assert_eq!(error_bar.offset.y, px(-2.));
                assert_eq!(error_bar.blur_radius, px(0.));
                assert_eq!(error_bar.color, theme.danger);

                let focused_invalid = input_well_shadows(is_dark, 1.0, true, false, theme);
                assert_eq!(focused_invalid.len(), 3);
                assert_eq!(
                    focused_invalid.last().unwrap().color,
                    theme.danger,
                    "danger error bar must take precedence over gold focus bar"
                );

                let disabled = input_well_shadows(is_dark, 1.0, true, true, theme);
                assert!(disabled.is_empty());

                let bg_rest = input_well_background_for_focus(is_dark, 0.0, false, false);
                let bg_mid = input_well_background_for_focus(is_dark, 0.5, false, false);
                let bg_focus = input_well_background_for_focus(is_dark, 1.0, false, false);
                assert_eq!(bg_rest, input_well_background(is_dark, false, false, false));
                assert_eq!(bg_focus, input_well_background(is_dark, true, false, false));
                assert_ne!(bg_rest, bg_focus);
                assert_ne!(bg_rest, bg_mid);
                assert_ne!(bg_mid, bg_focus);
                assert!((bg_mid.a - 1.0).abs() < 1e-4);
                assert_ne!(
                    input_well_background(is_dark, false, false, false),
                    input_well_background(is_dark, false, true, false),
                    "invalid well background must differ from resting well"
                );
            }
        });
    }
}
