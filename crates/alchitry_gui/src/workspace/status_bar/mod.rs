mod backend_picker;
mod board_picker;
mod load_popover;

#[cfg(test)]
pub(crate) use board_picker::board_option_hover_colors;

use gpui_kit::{
    base::TestSupportExt,
    component::{ActiveTheme, tooltip::Tooltip},
    *,
};

use crate::workspace::WorkspaceShell;

/// A dull red that flags the frame time indicator when a frame was dropped.
const DROPPED_FRAME_COLOR: Hsla = hsla(0.0, 0.45, 0.45, 1.0);

pub(super) fn fallback_anchor_bounds(window: &Window, right_offset: Pixels) -> Bounds<Pixels> {
    let viewport = window.viewport_size();
    Bounds::new(
        point(
            (viewport.width - right_offset).max(px(16.)),
            (viewport.height - px(44.)).max(px(16.)),
        ),
        size(px(1.), px(1.)),
    )
}

impl WorkspaceShell {
    pub(in crate::workspace) fn render_status_bar(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let fps = self.displayed_fps.label();
        let fps_tooltip = self.displayed_fps.tooltip();
        let fps_color = if self.displayed_fps.dropped {
            DROPPED_FRAME_COLOR
        } else {
            cx.theme().muted_foreground
        };
        let mono_font = cx.theme().mono_font_family.clone();
        let status_bar_border = cx.theme().status_bar_border;
        let status_bar_bg = cx.theme().status_bar;

        let load_pill = self
            .load_status
            .as_ref()
            .map(|load| self.render_load_pill(load, cx));
        let backend_pill = self.render_backend_pill(cx);
        let board_pill = self.render_board_pill(cx);

        let load_popover = self
            .load_status
            .as_ref()
            .filter(|load| load.popover_open)
            .map(|load| self.render_load_popover(load, window, cx));
        let backend_popover = self
            .backend_picker_open
            .then(|| self.render_backend_picker_popover(window, cx))
            .flatten();
        let board_popover = self
            .board_picker_open
            .then(|| self.render_board_picker_popover(window, cx));

        let status_text = self.shared.status.borrow().replace(['\n', '\r'], " ");

        div()
            .id("workspace-status-bar")
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .h(rems(2.5))
            .px_3()
            .border_t_1()
            .border_color(status_bar_border)
            .bg(status_bar_bg)
            .text_sm()
            .test_support()
            // The status message (e.g. a build summary) can be long or even
            // multi-line; collapse it onto one line and clip it to the bar so
            // it can never wrap or paint out of the fixed-height status bar.
            .child(
                div()
                    .id("status-bar-message")
                    .test_support()
                    .aria_label(status_text.clone())
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(status_text),
            )
            .children(load_pill)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .children(backend_pill)
                    .children(board_pill)
                    .child(
                        div()
                            .id("frame-rate-indicator")
                            .test_support()
                            .flex_none()
                            .flex()
                            .justify_end()
                            .w(rems(3.75))
                            .whitespace_nowrap()
                            .font_family(mono_font)
                            .text_color(fps_color)
                            .aria_label(fps.clone())
                            .tooltip(move |window, cx| {
                                Tooltip::new(fps_tooltip.clone()).build(window, cx)
                            })
                            .child(fps),
                    ),
            )
            .children(load_popover)
            .children(backend_popover)
            .children(board_popover)
    }
}
