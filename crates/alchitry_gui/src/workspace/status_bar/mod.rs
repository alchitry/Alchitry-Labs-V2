mod backend_picker;
mod board_picker;
mod load_popover;

use alchitry_diagnostics::Severity;
use alchitry_project::{ConstraintFormat, Language};
use gpui_kit::{
    base::TestSupportExt,
    component::{ActiveTheme, Icon, IconName, tooltip::Tooltip},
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

pub(crate) fn language_display_name(language: Language) -> &'static str {
    match language {
        Language::Lucid => "Lucid",
        Language::SystemVerilog => "SystemVerilog",
        Language::SystemVerilogHeader => "SV Header",
        Language::Python => "Python",
        Language::Acf | Language::NativeConstraint(ConstraintFormat::Acf) => "ACF",
        Language::NativeConstraint(ConstraintFormat::Xdc) => "XDC",
        Language::NativeConstraint(ConstraintFormat::Pcf) => "PCF",
        Language::NativeConstraint(ConstraintFormat::Sdc) => "SDC",
        Language::Xci => "XCI",
        Language::Alp => "ALP",
    }
}

impl WorkspaceShell {
    fn active_editor_status(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<((usize, usize, usize), Option<Language>)> {
        let area = self.dock_area.read(cx);
        let panel = self
            .editor_panels
            .iter()
            .filter(|entry| {
                area.panel(gpui_kit::component::dock::PanelId::from(
                    entry.panel.entity_id(),
                ))
                .is_some()
            })
            .find(|entry| {
                entry
                    .panel
                    .read(cx)
                    .editor
                    .focus_handle(cx)
                    .contains_focused(window, cx)
            })
            .or_else(|| {
                let active = (*self.shared.active_file.borrow())?;
                self.editor_panels.iter().find(|entry| {
                    area.panel(gpui_kit::component::dock::PanelId::from(
                        entry.panel.entity_id(),
                    ))
                    .is_some()
                        && entry.panel.read(cx).file == active
                })
            })
            .map(|entry| entry.panel.clone())?;
        let cursor = panel.read(cx).cursor_status(cx);
        let file = panel.read(cx).file;
        let language = self
            .shared
            .documents
            .borrow()
            .get(file)
            .map(|doc| doc.language);
        Some((cursor, language))
    }

    fn render_diagnostics_pill(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        if self.shared.session.borrow().is_none() {
            return None;
        }
        let (errors, warnings) = {
            let diagnostics = self.shared.diagnostics.borrow();
            let mut errors = 0usize;
            let mut warnings = 0usize;
            for diagnostic in diagnostics.iter() {
                match diagnostic.severity {
                    Severity::Error => errors += 1,
                    Severity::Warning => warnings += 1,
                    Severity::Info => {}
                }
            }
            (errors, warnings)
        };
        let theme = cx.theme();
        let hover_bg = theme.muted;
        let error_color = if errors > 0 {
            theme.danger
        } else {
            theme.muted_foreground
        };
        let warning_color = if warnings > 0 {
            theme.warning
        } else {
            theme.muted_foreground
        };
        let border_color = if errors > 0 {
            theme.danger.alpha(0.55)
        } else if warnings > 0 {
            theme.warning.alpha(0.55)
        } else {
            theme.border
        };
        let aria = format!(
            "Diagnostics: {errors} {}, {warnings} {}",
            if errors == 1 { "error" } else { "errors" },
            if warnings == 1 { "warning" } else { "warnings" },
        );
        let tooltip_text = format!(
            "{errors} {}, {warnings} {} · Click to open Project Summary",
            if errors == 1 { "error" } else { "errors" },
            if warnings == 1 { "warning" } else { "warnings" },
        );

        Some(
            div()
                .id("status-bar-diagnostics-pill")
                .test_support()
                .aria_label(aria)
                .flex_none()
                .flex()
                .items_center()
                .gap_2()
                .h(rems(1.75))
                .px_2()
                .rounded_sm()
                .border_1()
                .border_color(border_color)
                .bg(theme.background)
                .cursor_pointer()
                .hover(move |pill| pill.bg(hover_bg))
                .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(load) = this.load_status.as_mut() {
                        load.popover_open = false;
                    }
                    this.board_picker_open = false;
                    this.backend_picker_open = false;
                    this.focus_summary_panel(window, cx);
                    cx.notify();
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_color(error_color)
                        .child(
                            Icon::new(IconName::CircleX)
                                .size(rems(0.85))
                                .text_color(error_color),
                        )
                        .child(div().whitespace_nowrap().child(errors.to_string())),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_color(warning_color)
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .size(rems(0.85))
                                .text_color(warning_color),
                        )
                        .child(div().whitespace_nowrap().child(warnings.to_string())),
                ),
        )
    }

    pub(in crate::workspace) fn render_status_bar(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let mono_font = theme.mono_font_family.clone();
        let status_bar_border = theme.status_bar_border;
        let status_bar_bg = theme.status_bar;
        let muted_fg = theme.muted_foreground;
        let pill_border = theme.border;
        let pill_bg = theme.background;
        let pill_fg = theme.foreground;

        let show_fps = self.settings_store.settings().show_fps;
        let fps_indicator = show_fps.then(|| {
            let fps = self.displayed_fps.label();
            let fps_tooltip = self.displayed_fps.tooltip();
            let fps_color = if self.displayed_fps.dropped {
                DROPPED_FRAME_COLOR
            } else {
                muted_fg
            };
            div()
                .id("frame-rate-indicator")
                .test_support()
                .flex_none()
                .flex()
                .justify_end()
                .w(rems(3.75))
                .whitespace_nowrap()
                .font_family(mono_font.clone())
                .text_color(fps_color)
                .aria_label(fps.clone())
                .tooltip(move |window, cx| Tooltip::new(fps_tooltip.clone()).build(window, cx))
                .child(fps)
        });

        let active_editor = self.active_editor_status(window, cx);
        let cursor_pill = active_editor.map(|((line, col, selected_chars), _)| {
            let label = format!("Ln {line}, Col {col}");
            let aria = format!("Cursor position: {label}");
            let tooltip_text = if selected_chars > 0 {
                format!("Line {line}, Column {col} ({selected_chars} selected)")
            } else {
                format!("Line {line}, Column {col}")
            };
            div()
                .id("status-bar-cursor-position")
                .test_support()
                .aria_label(aria)
                .flex_none()
                .flex()
                .items_center()
                .h(rems(1.75))
                .px_2()
                .rounded_sm()
                .whitespace_nowrap()
                .font_family(mono_font.clone())
                .text_color(muted_fg)
                .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
                .child(label)
        });
        let language_pill = active_editor.and_then(|(_, language)| {
            let label = language_display_name(language?);
            let aria = format!("Language: {label}");
            let tooltip_text = format!("Active file language: {label}");
            Some(
                div()
                    .id("status-bar-language-pill")
                    .test_support()
                    .aria_label(aria)
                    .flex_none()
                    .flex()
                    .items_center()
                    .h(rems(1.75))
                    .px_2()
                    .rounded_sm()
                    .border_1()
                    .border_color(pill_border)
                    .bg(pill_bg)
                    .text_color(pill_fg)
                    .whitespace_nowrap()
                    .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
                    .child(label),
            )
        });

        let diagnostics_pill = self.render_diagnostics_pill(cx);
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
            .children(diagnostics_pill)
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
                    .children(cursor_pill)
                    .children(language_pill)
                    .children(backend_pill)
                    .children(board_pill)
                    .children(fps_indicator),
            )
            .children(load_popover)
            .children(backend_popover)
            .children(board_popover)
    }
}
