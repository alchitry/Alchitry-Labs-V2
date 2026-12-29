//! Expandable 32-bit interactive bitfield toggle strip for Register Interface rows.

use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Theme,
        button::{ButtonCustomVariant, ButtonRounded, ButtonVariants},
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::ui::{LabsButton, LabsButtonExt};

/// Minimum text size in the bitfield UI (`0.75rem`, matching `text_xs` / the prior 0/1 button text).
pub(crate) const BITFIELD_LABEL_TEXT_REMS: f32 = 0.75;
/// Byte range (`31..24`) and hex value (`0xFF`) header text size (`0.875rem`, matching `text_sm`).
pub(crate) const BITFIELD_HEADER_TEXT_REMS: f32 = 0.875;
/// Interactive `0`/`1` bit toggle button text size (`0.875rem`, matching `text_sm`).
pub(crate) const BITFIELD_BUTTON_TEXT_REMS: f32 = 0.875;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BitCellColors {
    pub(crate) bg: Hsla,
    pub(crate) hover_bg: Hsla,
    pub(crate) active_bg: Hsla,
    pub(crate) fg: Hsla,
    pub(crate) hover_fg: Hsla,
    pub(crate) border: Hsla,
}

/// Computes `1` vs `0` bit button colors that remain distinct and high-contrast
/// across both Dark and Light `LabsTheme` palettes.
pub(crate) fn bit_cell_colors(is_set: bool, disabled: bool, theme: &Theme) -> BitCellColors {
    let mut colors = if is_set {
        BitCellColors {
            bg: theme.button_primary,
            hover_bg: theme.button_primary_hover,
            active_bg: theme.button_primary_active,
            fg: theme.button_primary_foreground,
            hover_fg: theme.button_primary_foreground,
            border: theme.button_primary,
        }
    } else {
        BitCellColors {
            bg: theme.muted,
            hover_bg: theme.accent,
            active_bg: theme.muted.blend(theme.foreground.alpha(0.14)),
            fg: theme.muted_foreground,
            hover_fg: theme.foreground,
            border: theme.border,
        }
    };

    if disabled {
        colors.bg = colors.bg.alpha(0.5);
        colors.fg = colors.fg.alpha(0.6);
        colors.border = colors.border.alpha(0.5);
    }
    colors
}

/// Renders an interactive 32-bit strip (`31` down to `0`) grouped in bytes (`31..24`,
/// `23..16`, `15..8`, `7..0`) and 4-bit nibbles with bit index labels.
pub(crate) fn render_bitfield_strip(
    address: u32,
    raw_value: i32,
    disabled: bool,
    is_overlay: bool,
    cx: &App,
    on_toggle_bit: impl Fn(u32, &mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let theme = cx.theme().clone();
    let value_u32 = raw_value as u32;
    let strip_id = if is_overlay {
        ("overlay-register-bitfield-strip", address as usize)
    } else {
        ("register-bitfield-strip", address as usize)
    };

    let byte_groups = (0u32..4).rev().map(|byte_index| {
        let high_bit = byte_index * 8 + 7;
        let low_bit = byte_index * 8;
        let byte_val = ((value_u32 >> low_bit) & 0xFF) as u8;

        let nibbles = [high_bit, low_bit + 3].into_iter().map(|nibble_high| {
            let bits = (0u32..4).map(|offset| {
                let bit = nibble_high - offset;
                let is_set = ((value_u32 >> bit) & 1) != 0;
                let colors = bit_cell_colors(is_set, disabled, &theme);
                let bit_id = ElementId::Name(
                    if is_overlay {
                        format!("overlay-register-bit-{address}-{bit}")
                    } else {
                        format!("register-bit-{address}-{bit}")
                    }
                    .into(),
                );
                let label = format!("Bit {bit}: {}", if is_set { 1 } else { 0 });
                let on_toggle = on_toggle_bit.clone();

                let bit_btn = LabsButton::new(bit_id)
                    .toggled(is_set)
                    .custom(
                        ButtonCustomVariant::new(cx)
                            .color(colors.bg)
                            .foreground(colors.fg)
                            .hover(colors.hover_bg)
                            .hover_foreground(colors.hover_fg)
                            .active(colors.active_bg),
                    )
                    .bg(colors.bg)
                    .rounded(ButtonRounded::Small)
                    .when(is_set, |btn| btn.pressed_in(cx))
                    .when(!is_set, |btn| btn.raised(cx))
                    .disabled_flat(disabled)
                    .flex_shrink_0()
                    .w(rems(1.5))
                    .h(rems(1.6))
                    .p_0()
                    .child(
                        div()
                            .font_family(theme.mono_font_family.clone())
                            .text_size(rems(BITFIELD_BUTTON_TEXT_REMS))
                            .when(is_set, |this| this.font_semibold())
                            .child(if is_set { "1" } else { "0" }),
                    )
                    .accessibility_label(label.clone())
                    .tooltip(format!("{label} (click to flip)"))
                    .when(!disabled, |btn| {
                        btn.on_click(move |_, window, cx| {
                            on_toggle(bit, window, cx);
                        })
                    });

                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(rems(0.15))
                    .child(
                        div()
                            .font_family(theme.mono_font_family.clone())
                            .text_size(rems(BITFIELD_LABEL_TEXT_REMS))
                            .line_height(rems(1.0))
                            .text_color(if is_set {
                                theme.foreground.alpha(0.85)
                            } else {
                                theme.muted_foreground.alpha(0.85)
                            })
                            .child(bit.to_string()),
                    )
                    .child(bit_btn)
            });

            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(rems(0.15))
                .children(bits)
        });

        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(rems(0.3))
            .px(rems(0.45))
            .py(rems(0.35))
            .rounded_sm()
            .bg(theme.background.alpha(0.65))
            .border_1()
            .border_color(theme.border.alpha(0.85))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .font_family(theme.mono_font_family.clone())
                    .text_size(rems(BITFIELD_HEADER_TEXT_REMS))
                    .line_height(rems(1.15))
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .child(format!("{high_bit}..{low_bit}")),
                    )
                    .child(
                        div()
                            .text_color(if byte_val != 0 {
                                theme.foreground
                            } else {
                                theme.muted_foreground
                            })
                            .child(format!("0x{byte_val:02X}")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(rems(0.45))
                    .children(nibbles),
            )
    });

    div()
        .id(strip_id)
        .test_support()
        .w_full()
        .pr_3()
        .pb_2p5()
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(rems(0.5))
                .px(rems(0.55))
                .py(rems(0.45))
                .rounded_sm()
                .bg(theme.muted.alpha(0.28))
                .border_1()
                .border_color(theme.border)
                .children(byte_groups),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui_kit::{TestAppContext, component::ActiveTheme};

    use crate::theme::LabsTheme;

    use super::{
        BITFIELD_BUTTON_TEXT_REMS, BITFIELD_HEADER_TEXT_REMS, BITFIELD_LABEL_TEXT_REMS,
        bit_cell_colors,
    };

    #[test]
    fn bitfield_text_sizes_meet_minimum_readability_scale() {
        const {
            assert!(BITFIELD_LABEL_TEXT_REMS >= 0.75);
            assert!(BITFIELD_HEADER_TEXT_REMS >= BITFIELD_LABEL_TEXT_REMS);
            assert!(BITFIELD_BUTTON_TEXT_REMS >= BITFIELD_LABEL_TEXT_REMS);
        }
    }

    #[gpui_kit::test]
    fn bit_cell_colors_distinguish_one_and_zero_in_dark_and_light_themes(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            for labs_theme in [LabsTheme::dark(), LabsTheme::light()] {
                labs_theme.apply(cx);
                let theme = cx.theme();
                let one = bit_cell_colors(true, false, theme);
                let zero = bit_cell_colors(false, false, theme);
                let one_disabled = bit_cell_colors(true, true, theme);

                assert_ne!(
                    one.bg, zero.bg,
                    "1 and 0 bits must have distinct backgrounds"
                );
                assert_ne!(
                    one.border, zero.border,
                    "1 and 0 bits must have distinct borders"
                );
                assert_ne!(
                    one.fg, zero.fg,
                    "1 and 0 bits must have distinct foregrounds"
                );
                assert_eq!(one.bg, theme.button_primary);
                assert_eq!(one.fg, theme.button_primary_foreground);
                assert_eq!(zero.bg, theme.muted);
                assert_eq!(zero.fg, theme.muted_foreground);
                assert!(one_disabled.bg.a < one.bg.a);
            }
        });
    }
}
