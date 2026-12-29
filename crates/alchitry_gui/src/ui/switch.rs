//! Borderless tactile toggle switch matching Alchitry Labs' recessed-slot and
//! raised-thumb design language.
//!
//! - **Track:** borderless recessed pill slot with `recessed_container_shadow`,
//!   spring-blending from the recessed well color (off) to Alchitry gold (on).
//! - **Thumb:** borderless raised circular knob with `raised_button_shadow`
//!   outer drop shadow gliding inside the recessed track.
//! - **Disabled:** flat dimmed track and thumb with no shadows.

use std::rc::Rc;

use gpui_base::{Switch as BaseSwitch, SwitchThumb, SwitchTrack, motion::spring};
use gpui_kit::{
    AnyElement, App, ElementId, Hsla, IntoElement, ParentElement, SharedString, Styled, Window,
    component::{ActiveTheme, Theme},
    prelude::FluentBuilder as _,
    px, rgb,
};

use super::{
    buttons::{raised_button_shadow, recessed_container_shadow},
    inputs::input_well_background,
};

pub(crate) type SwitchChangeHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// Computes opaque track and thumb colors for a tactile switch at spring
/// `progress` in `0.0..=1.0`.
pub(crate) fn switch_surface_colors(progress: f32, disabled: bool, theme: &Theme) -> (Hsla, Hsla) {
    let t = progress.clamp(0.0, 1.0);
    let is_dark = theme.is_dark();
    let off_track = input_well_background(is_dark, false, false, false);
    let on_track = theme.primary;
    let mut track = off_track.blend(on_track.alpha(t));
    let off_thumb: Hsla = if is_dark {
        rgb(0xe8e8e8).into()
    } else {
        rgb(0xffffff).into()
    };
    let on_thumb: Hsla = if is_dark {
        rgb(0xfafafa).into()
    } else {
        rgb(0xffffff).into()
    };
    let mut thumb = off_thumb.blend(on_thumb.alpha(t));
    if disabled {
        let dis_off_track: Hsla = if is_dark {
            rgb(0x323232).into()
        } else {
            rgb(0xd6dce5).into()
        };
        let dis_on_track = theme.background.blend(theme.primary.alpha(0.45));
        track = dis_off_track.blend(dis_on_track.alpha(t));
        thumb = if is_dark {
            rgb(0x7c7c7c).into()
        } else {
            rgb(0xf0f2f6).into()
        };
    }
    (track, thumb)
}

/// Renders a borderless tactile toggle switch with a recessed track and raised
/// spring-animated thumb.
pub(crate) fn labs_switch(
    id: impl Into<ElementId>,
    checked: bool,
    disabled: bool,
    accessibility_label: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
    on_change: Option<SwitchChangeHandler>,
) -> AnyElement {
    let id: ElementId = id.into();
    let progress = spring(
        (id.clone(), "thumb"),
        if checked { 1.0_f32 } else { 0.0_f32 },
        cx.theme()
            .motion_tokens()
            .spring_move
            .with_travel(!disabled),
        window,
        cx,
    )
    .clamp(0.0, 1.0);

    let theme = cx.theme();
    let is_dark = theme.is_dark();
    let (track_bg, thumb_bg) = switch_surface_colors(progress, disabled, theme);
    let bg_width = px(38.);
    let bg_height = px(20.);
    let thumb_size = px(16.);
    let inset = px(2.);
    let travel = bg_width - thumb_size - inset * 2.0;
    let thumb_x = travel * progress;

    BaseSwitch::new(id.clone())
        .checked(checked)
        .disabled(disabled)
        .accessibility_label(accessibility_label)
        .when(!disabled, |this| this.cursor_pointer())
        .when(disabled, |this| this.cursor_not_allowed())
        .when_some(on_change, |this, on_change| {
            this.on_change(move |next, _, window, cx| on_change(next, window, cx))
        })
        .child(
            SwitchTrack::new((id, "track"))
                .checked(checked)
                .disabled(disabled)
                .w(bg_width)
                .h(bg_height)
                .flex()
                .items_center()
                .flex_shrink_0()
                .rounded(bg_height)
                .p(inset)
                .bg(track_bg)
                .when(!disabled, |this| {
                    this.shadow(recessed_container_shadow(is_dark))
                })
                .child(
                    SwitchThumb::new(checked)
                        .rounded(bg_height)
                        .size(thumb_size)
                        .ml(thumb_x)
                        .bg(thumb_bg)
                        .when(!disabled, |this| this.shadow(raised_button_shadow(is_dark))),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui_kit::{TestAppContext, component::ActiveTheme};

    use super::*;

    #[gpui_kit::test]
    fn switch_colors_stay_opaque_across_themes_and_disabled(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            for dark in [true, false] {
                if dark {
                    crate::theme::LabsTheme::dark().apply(cx);
                } else {
                    crate::theme::LabsTheme::light().apply(cx);
                }
                let theme = cx.theme();
                let (_, enabled_off_thumb) = switch_surface_colors(0.0, false, theme);
                let (dis_off_track, dis_off_thumb) = switch_surface_colors(0.0, true, theme);
                let (dis_on_track, dis_on_thumb) = switch_surface_colors(1.0, true, theme);
                assert_ne!(dis_off_thumb, enabled_off_thumb);
                assert_ne!(dis_off_thumb, dis_off_track);
                assert_ne!(dis_on_thumb, dis_on_track);
                for disabled in [false, true] {
                    for p in [0.0_f32, 0.5, 1.0] {
                        let (track, thumb) = switch_surface_colors(p, disabled, theme);
                        assert!((track.a - 1.0).abs() < 1e-4);
                        assert!((thumb.a - 1.0).abs() < 1e-4);
                    }
                }
            }
        });
    }
}
