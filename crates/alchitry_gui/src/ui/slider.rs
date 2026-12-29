//! Borderless tactile range slider matching Alchitry Labs' recessed-channel and
//! raised-knob design language.
//!
//! - **Track:** borderless recessed pill channel (`h_2()`) with
//!   `recessed_container_shadow` and a solid Alchitry gold active fill bar.
//! - **Thumb:** borderless raised circular knob (`size_4()`) with
//!   `raised_button_shadow` outer drop shadow (switching to
//!   `pressed_button_shadow` while dragged) and an inner Alchitry gold center
//!   dot for tactile cohesion.
//! - **Disabled:** flat dimmed channel and thumb with no shadows.

use std::sync::Arc;

use gpui_base::{
    LogicalStyledExt as _, Slider as BaseSlider, SliderIndicator, SliderThumb, SliderTrack,
    slider::SliderState,
};
use gpui_kit::{
    App, Axis, BoxShadow, DefiniteLength, ElementId, Entity, Hsla, InteractiveElement as _,
    IntoElement, MouseButton, MouseDownEvent, MouseUpEvent, ParentElement as _, Rems, RenderOnce,
    SharedString, StatefulInteractiveElement as _, StyleRefinement, Styled, Window,
    base::StyledExt,
    component::{ActiveTheme, Theme},
    div,
    prelude::FluentBuilder as _,
    px, relative, rems, rgb,
};

use super::{
    buttons::{pressed_button_shadow, raised_button_shadow, recessed_container_shadow},
    inputs::input_well_background,
};

/// Cross-axis offset centering the 1rem thumb on the 0.5rem recessed track.
const THUMB_CROSS_OFFSET: Rems = rems(-0.25);
/// Main-axis offset centering the 1rem thumb on its value along the track.
const THUMB_MAIN_OFFSET: Rems = rems(-0.5);

#[derive(Default)]
struct ThumbDragState {
    hovered: bool,
    pressed: bool,
}

pub(crate) struct SliderAppearance {
    pub(crate) track_bg: Hsla,
    pub(crate) track_shadows: Vec<BoxShadow>,
    pub(crate) fill_color: Hsla,
    pub(crate) thumb_bg: Hsla,
    pub(crate) thumb_shadows: Vec<BoxShadow>,
    pub(crate) dot_color: Hsla,
}

/// Computes opaque colors and shadow stacks for a tactile [`LabsSlider`].
pub(crate) fn slider_appearance(
    is_dark: bool,
    hovered: bool,
    pressed: bool,
    focused: bool,
    disabled: bool,
    theme: &Theme,
) -> SliderAppearance {
    let track_bg = input_well_background(is_dark, false, false, disabled);
    let track_shadows = if disabled {
        Vec::new()
    } else {
        recessed_container_shadow(is_dark)
    };
    let fill_color = if disabled {
        theme.background.blend(theme.primary.alpha(0.45))
    } else {
        theme.primary
    };
    let dot_color = if disabled {
        theme.background.blend(theme.muted_foreground.alpha(0.65))
    } else {
        theme.primary
    };
    let thumb_bg: Hsla = if disabled {
        if is_dark {
            rgb(0x4a4a4a).into()
        } else {
            rgb(0xd8dde5).into()
        }
    } else if hovered || pressed {
        rgb(0xffffff).into()
    } else if is_dark {
        rgb(0xededed).into()
    } else {
        rgb(0xfafafa).into()
    };

    let mut thumb_shadows = if disabled {
        Vec::new()
    } else if pressed {
        pressed_button_shadow(is_dark)
    } else {
        raised_button_shadow(is_dark)
    };
    if focused && !disabled {
        thumb_shadows.push(
            BoxShadow::new(px(0.), px(0.), theme.primary.alpha(0.65))
                .blur_radius(px(0.))
                .spread_radius(px(2.)),
        );
    }

    SliderAppearance {
        track_bg,
        track_shadows,
        fill_color,
        thumb_bg,
        thumb_shadows,
        dot_color,
    }
}

/// Borderless tactile slider built on `gpui_base::Slider`.
#[derive(IntoElement)]
pub(crate) struct LabsSlider {
    state: Entity<SliderState>,
    axis: Axis,
    style: StyleRefinement,
    disabled: bool,
    accessibility_label: Option<SharedString>,
    tab_stop: bool,
    tab_index: isize,
}

impl LabsSlider {
    pub(crate) fn new(state: &Entity<SliderState>) -> Self {
        Self {
            axis: Axis::Horizontal,
            state: state.clone(),
            style: StyleRefinement::default(),
            disabled: false,
            accessibility_label: None,
            tab_stop: true,
            tab_index: 0,
        }
    }

    pub(crate) fn horizontal(mut self) -> Self {
        self.axis = Axis::Horizontal;
        self
    }

    #[allow(dead_code)]
    pub(crate) fn vertical(mut self) -> Self {
        self.axis = Axis::Vertical;
        self
    }

    #[allow(dead_code)]
    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub(crate) fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }
}

impl Styled for LabsSlider {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for LabsSlider {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let axis = self.axis;
        let state = self.state.read(cx);
        let is_range = state.value().is_range();
        let percentage = state.percentage();
        let bar_start = relative(percentage.start);
        let bar_end = relative(1.0 - percentage.end);

        let entity_id = self.state.entity_id();
        let focus_handle = window
            .use_keyed_state(("labs-slider-focus", entity_id), cx, |_, cx| {
                cx.focus_handle()
            })
            .read(cx)
            .clone();
        let is_focused = focus_handle.is_focused(window);

        let mut build_thumb = |position: DefiniteLength, start: bool, focused: bool| {
            let channel = if start { "start" } else { "end" };
            let drag_state = window.use_keyed_state(
                ElementId::NamedChild(
                    Arc::new(("labs-slider-thumb", entity_id).into()),
                    channel.into(),
                ),
                cx,
                |_, _| ThumbDragState::default(),
            );
            if self.disabled {
                let state = drag_state.read(cx);
                if state.hovered || state.pressed {
                    drag_state.update(cx, |s, _| {
                        s.hovered = false;
                        s.pressed = false;
                    });
                }
            }
            let hovered = !self.disabled && drag_state.read(cx).hovered;
            let pressed = !self.disabled && drag_state.read(cx).pressed;
            let appearance = slider_appearance(
                cx.theme().is_dark(),
                hovered,
                pressed,
                focused,
                self.disabled,
                cx.theme(),
            );

            SliderThumb::new(&self.state)
                .axis(axis)
                .start(start)
                .disabled(self.disabled)
                .absolute()
                .when(axis == Axis::Horizontal, |this| {
                    this.top(THUMB_CROSS_OFFSET)
                        .inset_s(position, cx)
                        .ms(THUMB_MAIN_OFFSET, cx)
                })
                .when(axis == Axis::Vertical, |this| {
                    this.bottom(position)
                        .left(THUMB_CROSS_OFFSET)
                        .mb(THUMB_MAIN_OFFSET)
                })
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .size_4()
                .rounded_full()
                .bg(appearance.thumb_bg)
                .when(!appearance.thumb_shadows.is_empty(), |this| {
                    this.shadow(appearance.thumb_shadows)
                })
                .when(self.disabled, |this| this.cursor_not_allowed())
                .when(!self.disabled, |this| {
                    this.cursor_pointer()
                        .on_hover({
                            let drag_state = drag_state.clone();
                            move |entered, _, cx| {
                                let entered = *entered;
                                drag_state.update(cx, |s, cx| {
                                    if s.hovered != entered {
                                        s.hovered = entered;
                                        cx.notify();
                                    }
                                });
                            }
                        })
                        .capture_any_mouse_down({
                            let drag_state = drag_state.clone();
                            move |event: &MouseDownEvent, _, cx| {
                                if event.button == MouseButton::Left {
                                    drag_state.update(cx, |s, cx| {
                                        if !s.pressed {
                                            s.pressed = true;
                                            cx.notify();
                                        }
                                    });
                                }
                            }
                        })
                        .capture_any_mouse_up({
                            let drag_state = drag_state.clone();
                            move |event: &MouseUpEvent, _, cx| {
                                if event.button == MouseButton::Left {
                                    drag_state.update(cx, |s, cx| {
                                        if s.pressed {
                                            s.pressed = false;
                                            cx.notify();
                                        }
                                    });
                                }
                            }
                        })
                        .on_mouse_up_out(MouseButton::Left, {
                            let drag_state = drag_state.clone();
                            move |_: &MouseUpEvent, _, cx| {
                                drag_state.update(cx, |s, cx| {
                                    if s.pressed {
                                        s.pressed = false;
                                        cx.notify();
                                    }
                                });
                            }
                        })
                })
                .child(div().size(px(5.)).rounded_full().bg(appearance.dot_color))
        };

        let start_thumb = is_range.then(|| build_thumb(bar_start, true, false));
        let end_thumb = build_thumb(relative(percentage.end), false, is_focused);

        let theme = cx.theme();
        let track_appearance =
            slider_appearance(theme.is_dark(), false, false, false, self.disabled, theme);
        let transparent = theme.transparent;
        let foreground = theme.foreground;

        BaseSlider::new(&self.state)
            .axis(axis)
            .disabled(self.disabled)
            .when(!self.disabled || is_focused, |this| {
                this.track_focus(
                    &focus_handle
                        .tab_index(self.tab_index)
                        .tab_stop(self.tab_stop && !self.disabled),
                )
            })
            .when_some(self.accessibility_label, |this, label| {
                this.accessibility_label(label)
            })
            .flex()
            .flex_1()
            .items_center()
            .justify_center()
            .when(axis == Axis::Vertical, |this| this.h(px(120.)))
            .when(axis == Axis::Horizontal, |this| this.w_full())
            .bg(transparent)
            .text_color(foreground)
            .refine_style(&self.style)
            .child(
                SliderTrack::new(&self.state)
                    .axis(axis)
                    .disabled(self.disabled)
                    .flex()
                    .when(axis == Axis::Horizontal, |this| {
                        this.items_center().h_6().w_full()
                    })
                    .when(axis == Axis::Vertical, |this| {
                        this.justify_center().w_6().h_full()
                    })
                    .when(!self.disabled, |this| this.cursor_pointer())
                    .when(self.disabled, |this| this.cursor_not_allowed())
                    .flex_shrink_0()
                    .child(
                        SliderIndicator::new(&self.state)
                            .relative()
                            .when(axis == Axis::Horizontal, |this| this.w_full().h_2())
                            .when(axis == Axis::Vertical, |this| this.h_full().w_2())
                            .rounded_full()
                            .bg(track_appearance.track_bg)
                            .when(!track_appearance.track_shadows.is_empty(), |this| {
                                this.shadow(track_appearance.track_shadows)
                            })
                            .child(
                                div()
                                    .absolute()
                                    .when(axis == Axis::Horizontal, |this| {
                                        this.h_full().inset_s(bar_start, cx).inset_e(bar_end, cx)
                                    })
                                    .when(axis == Axis::Vertical, |this| {
                                        this.w_full().bottom(bar_start).top(bar_end)
                                    })
                                    .rounded_full()
                                    .bg(track_appearance.fill_color),
                            )
                            .when_some(start_thumb, |this, thumb| this.child(thumb))
                            .child(end_thumb),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{TestAppContext, component::ActiveTheme};

    use super::*;

    #[gpui_kit::test]
    fn slider_appearance_uses_recessed_track_raised_pressed_thumb_and_flat_disabled(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            for dark in [true, false] {
                if dark {
                    crate::theme::LabsTheme::dark().apply(cx);
                } else {
                    crate::theme::LabsTheme::light().apply(cx);
                }
                let theme = cx.theme();

                let rest = slider_appearance(dark, false, false, false, false, theme);
                assert!((rest.track_bg.a - 1.0).abs() < 1e-4);
                assert!((rest.fill_color.a - 1.0).abs() < 1e-4);
                assert!((rest.thumb_bg.a - 1.0).abs() < 1e-4);
                assert!(!rest.track_shadows.is_empty());
                assert!(rest.track_shadows.iter().all(|s| s.inset));
                assert!(!rest.thumb_shadows.is_empty());
                assert!(rest.thumb_shadows.iter().all(|s| !s.inset));

                let pressed = slider_appearance(dark, true, true, false, false, theme);
                assert!(!pressed.thumb_shadows.is_empty());
                assert!(pressed.thumb_shadows.iter().all(|s| s.inset));

                let disabled = slider_appearance(dark, true, true, true, true, theme);
                assert!((disabled.track_bg.a - 1.0).abs() < 1e-4);
                assert!((disabled.thumb_bg.a - 1.0).abs() < 1e-4);
                assert!(disabled.track_shadows.is_empty());
                assert!(disabled.thumb_shadows.is_empty());
                assert_ne!(disabled.thumb_bg, rest.thumb_bg);
            }
        });
    }
}
