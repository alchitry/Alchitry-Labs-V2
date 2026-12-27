pub(crate) mod confirmation;
pub(crate) mod failed_timing;
pub(crate) mod form;
pub(crate) mod stale_build;
pub(crate) mod telemetry;

pub(crate) use confirmation::{
    ChoiceDialog, ChoicePrompt, ConfirmationDialog, ConfirmationPrompt, DialogChoice,
};
pub(crate) use failed_timing::{FailedTimingChoice, FailedTimingDialog, FailedTimingPrompt};
pub(crate) use form::{
    PathField, ValidatedInput, form_error, path_input_state, section_description,
};
pub(crate) use stale_build::{StaleBuildChoice, StaleBuildDialog, StaleBuildPrompt};
pub(crate) use telemetry::{TelemetryConsentChoice, TelemetryConsentDialog};

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{ActiveTheme, TitleBar},
    *,
};

use super::buttons::titlebar_close_button;

const TITLE_BAR_HEIGHT: Rems = rems(2.5);
const DEFAULT_MIN_CONTENT_SIZE: Size<Pixels> = Size {
    width: px(360.),
    height: px(200.),
};
const ESTIMATED_FIT_SIZE: Size<Pixels> = Size {
    width: px(480.),
    height: px(240.),
};

/// Standard bottom action bar for dialog windows with top divider and
/// right-aligned action spacing.
pub(crate) fn dialog_footer(cx: &App) -> Div {
    div()
        .flex()
        .items_center()
        .justify_end()
        .gap_2()
        .px_6()
        .py_3()
        .border_t_1()
        .border_color(cx.theme().border)
}

/// Full-window translucent scrim that occludes interaction with a parent window
/// while a modal dialog is open.
pub(crate) fn modal_backdrop(
    radii: Corners<Pixels>,
    cx: &App,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id("dialog-modal-blocker")
        .absolute()
        .top_0()
        .right_0()
        .bottom_0()
        .left_0()
        .occlude()
        .test_support()
        .rounded_tl(radii.top_left)
        .rounded_tr(radii.top_right)
        .rounded_bl(radii.bottom_left)
        .rounded_br(radii.bottom_right)
        .bg(cx.theme().foreground.alpha(0.05))
        .on_mouse_down(MouseButton::Left, on_click)
}

pub(crate) struct AlchitryDialogOptions {
    pub(crate) title: String,
    default_size: DialogSize,
    min_size: Size<Pixels>,
}

#[derive(Clone, Copy)]
enum DialogSize {
    Fixed(Size<Pixels>),
    FitContent,
}

#[derive(Clone, Copy)]
struct FitConstraints {
    min_content: Size<Pixels>,
    max_content: Size<Pixels>,
    max_window: Size<Pixels>,
}

impl AlchitryDialogOptions {
    pub(crate) fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            default_size: DialogSize::FitContent,
            min_size: DEFAULT_MIN_CONTENT_SIZE,
        }
    }

    pub(crate) fn default_size(mut self, default_size: Size<Pixels>) -> Self {
        self.default_size = DialogSize::Fixed(default_size);
        self
    }

    /// Minimum size of the dialog content area (below the titlebar).
    pub(crate) fn min_size(mut self, min_size: Size<Pixels>) -> Self {
        self.min_size = min_size;
        self
    }
}

pub(crate) struct AlchitryDialog {
    title: String,
    content: AnyView,
    pending_fit: Option<FitConstraints>,
}

impl AlchitryDialog {
    pub(crate) fn content<V: Render>(&self) -> Option<Entity<V>> {
        self.content.clone().downcast::<V>().ok()
    }
}

impl Render for AlchitryDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let radii = gpui_kit::component::window_corner_radii(window, cx);
        let (body, fit_measurement) = if let Some(constraints) = self.pending_fit.take() {
            let content = self.content.clone();
            let measured_content = Rc::new(Cell::new(None));
            let record_content = measured_content.clone();
            let body = div()
                .absolute()
                .top_0()
                .right_0()
                .bottom_0()
                .left_0()
                .child(div().absolute().top_0().right_0().bottom_0().left_0())
                .child(
                    div()
                        .absolute()
                        .top(TITLE_BAR_HEIGHT)
                        .left_0()
                        .w(constraints.max_content.width)
                        .h(constraints.max_content.height)
                        .on_children_prepainted(move |children, _, _| {
                            if let Some(content_bounds) = children.first() {
                                record_content.set(Some(content_bounds.size));
                            }
                        })
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .min_w(constraints.min_content.width)
                                .min_h(constraints.min_content.height)
                                .child(content),
                        ),
                );
            (body, Some((constraints, measured_content)))
        } else {
            (
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.content.clone()),
                None,
            )
        };
        let mut dialog = div()
            .absolute()
            .top(px(0.))
            .right(px(0.))
            .bottom(px(0.))
            .left(px(0.))
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .rounded_tl(radii.top_left)
            .rounded_tr(radii.top_right)
            .rounded_bl(radii.bottom_left)
            .rounded_br(radii.bottom_right)
            .child(
                TitleBar::new()
                    .h(TITLE_BAR_HEIGHT)
                    .border_b_0()
                    .pl_0()
                    .bg(cx.theme().title_bar)
                    .window_controls(false)
                    .child(div().flex().items_center().flex_1().h_full().child({
                        #[cfg(target_os = "macos")]
                        let title_padding = div().pl(px(80.));
                        #[cfg(not(target_os = "macos"))]
                        let title_padding = div().px_3();
                        title_padding
                            .flex()
                            .items_center()
                            .flex_1()
                            .h_full()
                            .text_sm()
                            .font_medium()
                            .child(self.title.clone())
                    }))
                    .child(
                        div().flex().items_center().justify_end().h_full().child(
                            titlebar_close_button(cx, "close-window")
                                .on_click(|_, window, _| window.remove_window()),
                        ),
                    ),
            );
        if let Some((constraints, measured_content)) = fit_measurement {
            let dialog_entity = cx.entity().downgrade();
            dialog = dialog.on_children_prepainted(move |children, window, cx| {
                let (Some(title_bar), Some(dialog_area), Some(content_size)) =
                    (children.first(), children.get(1), measured_content.get())
                else {
                    return;
                };
                // The window size also includes platform chrome such as client-side shadows and
                // borders, so add back the difference between the viewport and the dialog area.
                let viewport = window.viewport_size();
                let chrome = size(
                    (viewport.width - dialog_area.size.width).max(px(0.)),
                    (viewport.height - dialog_area.size.height).max(px(0.)),
                );
                let content_size = fit_dialog_size(
                    content_size,
                    constraints.min_content,
                    constraints.max_content,
                );
                // Platforms truncate fractional window sizes (Wayland window geometry is whole
                // logical pixels), so round up before resizing to avoid a fractional overflow.
                let window_size = fit_dialog_size(
                    snap_size_up(
                        size(
                            content_size.width + chrome.width,
                            content_size.height + title_bar.size.height + chrome.height,
                        ),
                        window.scale_factor(),
                    ),
                    size(px(0.), px(0.)),
                    constraints.max_window,
                );
                let dialog_entity = dialog_entity.clone();
                window.defer(cx, move |window, cx| {
                    window.resize(window_size);
                    let _ = dialog_entity.update(cx, |_, cx| cx.notify());
                });
            });
        }
        dialog.child(body)
    }
}

pub(crate) fn open_alchitry_dialog<V: Render + 'static>(
    options: AlchitryDialogOptions,
    parent: &Window,
    cx: &mut App,
    build_content: impl FnOnce(&mut Window, &mut Context<V>) -> V + 'static,
    on_close: impl FnOnce(AnyWindowHandle, &mut App) + 'static,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<AlchitryDialog>)>> {
    let parent_bounds = parent.bounds();
    let display_bounds = parent
        .display(cx)
        .or_else(|| cx.primary_display())
        .map(|display| display.bounds());
    let title_bar_height = TITLE_BAR_HEIGHT.to_pixels(parent.rem_size());
    let max_window = match options.default_size {
        DialogSize::Fixed(default_size) => display_bounds
            .map(|bounds| bounds.size)
            .unwrap_or(default_size),
        DialogSize::FitContent => parent_bounds.size,
    };
    let max_content = size(
        max_window.width,
        (max_window.height - title_bar_height).max(px(0.)),
    );
    let min_content = size(
        options.min_size.width.min(max_content.width),
        options.min_size.height.min(max_content.height),
    );
    let min_size = size(min_content.width, min_content.height + title_bar_height);
    let estimated_size = match options.default_size {
        DialogSize::Fixed(default_size) => default_size,
        DialogSize::FitContent => ESTIMATED_FIT_SIZE,
    };
    let default_size = fit_dialog_size(estimated_size, min_size, max_window);
    let pending_fit =
        matches!(options.default_size, DialogSize::FitContent).then_some(FitConstraints {
            min_content,
            max_content,
            max_window,
        });
    let mut dialog_bounds = Bounds::centered_at(parent_bounds.center(), default_size);
    if let Some(display) = display_bounds {
        dialog_bounds = clamp_bounds_to_display(dialog_bounds, display);
    }
    let mut window_options = TitleBar::window_options();
    window_options.kind = if cfg!(target_os = "linux") {
        WindowKind::Floating
    } else {
        WindowKind::Dialog
    };
    window_options.window_bounds = Some(WindowBounds::Windowed(dialog_bounds));
    window_options.window_min_size = Some(min_size);
    window_options.is_minimizable = false;

    gpui_kit::open_window(window_options, cx, move |window, cx| {
        let handle = window.window_handle();
        let title = options.title;
        let content = cx.new(|cx| build_content(window, cx));
        let dialog = cx.new(|cx| {
            cx.on_release(move |_, cx| on_close(handle, cx)).detach();
            AlchitryDialog {
                title,
                content: content.into(),
                pending_fit,
            }
        });
        debug_assert!(dialog.read(cx).content::<V>().is_some());
        dialog
    })
}

fn clamp_bounds_to_display(bounds: Bounds<Pixels>, display: Bounds<Pixels>) -> Bounds<Pixels> {
    let max_x = (display.right() - bounds.size.width).max(display.left());
    let max_y = (display.bottom() - bounds.size.height).max(display.top());
    Bounds::new(
        point(
            bounds.origin.x.clamp(display.left(), max_x),
            bounds.origin.y.clamp(display.top(), max_y),
        ),
        bounds.size,
    )
}

fn fit_dialog_size(size: Size<Pixels>, min: Size<Pixels>, max: Size<Pixels>) -> Size<Pixels> {
    Size::new(
        size.width.max(min.width).min(max.width),
        size.height.max(min.height).min(max.height),
    )
}

/// Rounds `size` up so it is a whole number of both logical and device pixels' worth of space.
fn snap_size_up(size: Size<Pixels>, scale_factor: f32) -> Size<Pixels> {
    let snap = |value: Pixels| {
        let value = f32::from(value);
        if scale_factor > 0. {
            px(((value * scale_factor).ceil() / scale_factor).ceil())
        } else {
            px(value.ceil())
        }
    };
    Size::new(snap(size.width), snap(size.height))
}

#[cfg(test)]
mod tests {
    use super::{fit_dialog_size, snap_size_up};
    use gpui_kit::{Pixels, Size, px, size};

    #[test]
    fn fit_dialog_size_clamps_to_minimum_and_maximum() {
        let min: Size<Pixels> = size(px(360.), px(200.));
        let max: Size<Pixels> = size(px(800.), px(600.));

        assert_eq!(fit_dialog_size(size(px(100.), px(100.)), min, max), min);
        assert_eq!(fit_dialog_size(size(px(900.), px(700.)), min, max), max);
    }

    #[test]
    fn snap_size_up_never_shrinks_below_the_measured_size() {
        assert_eq!(
            snap_size_up(size(px(688.), px(629.5)), 1.),
            size(px(688.), px(630.))
        );
        assert_eq!(
            snap_size_up(size(px(688.25), px(587.5)), 2.),
            size(px(689.), px(588.))
        );
        let snapped = snap_size_up(size(px(100.1), px(200.7)), 1.25);
        assert!(snapped.width >= px(100.1) && snapped.height >= px(200.7));
        assert_eq!(f32::from(snapped.width).fract(), 0.);
        assert_eq!(f32::from(snapped.height).fract(), 0.);
        assert!(((f32::from(snapped.width) * 1.25).round()) >= 100.1 * 1.25);
    }
}
