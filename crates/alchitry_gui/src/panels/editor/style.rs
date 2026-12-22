use std::rc::Rc;

use gpui_kit::{
    base::input::InputEditorStyle,
    component::{ActiveTheme, Icon, IconName, input::GutterStyle},
    *,
};

pub(crate) fn code_gutter_style(cx: &App) -> GutterStyle {
    let theme = cx.theme();
    let highlight = &theme.highlight_theme.style;
    let gap = (theme.mono_font_size * 0.55).max(px(6.));
    let mut style = GutterStyle::default().with_gap(gap);
    if let Some(color) = highlight.editor_line_number {
        style = style.with_line_number_color(color);
    }
    if let Some(color) = highlight.editor_active_line_number {
        style = style.with_active_line_number_color(color);
    }
    style
}

pub(crate) fn code_editor_style(cx: &App) -> InputEditorStyle {
    let theme = cx.theme();
    let highlight = &theme.highlight_theme.style;
    let mut style = InputEditorStyle {
        foreground: theme.foreground,
        muted_foreground: theme.muted_foreground,
        background: highlight.editor_background.unwrap_or(theme.background),
        border: theme.border,
        selection: theme.selection,
        caret: theme.caret,
        diagnostics: gpui_kit::base::input::DiagnosticColors {
            error: highlight.status.error(cx),
            warning: highlight.status.warning(cx),
            info: highlight.status.info(cx),
            hint: highlight.status.hint(cx),
        },
        highlight_styles: theme.highlight_theme.clone(),
        editor_invisible: highlight.editor_invisible,
        editor_active_line: highlight.editor_active_line,
        editor_gutter_background: highlight.editor_gutter_background,
        ..Default::default()
    };
    let muted_foreground = theme.muted_foreground;
    let fold_size = (theme.mono_font_size * 0.8).max(px(10.));
    style.fold_icon_renderer = Some(Rc::new(move |ix, is_folded| {
        let icon = if is_folded {
            IconName::ChevronRight
        } else {
            IconName::ChevronDown
        };
        div()
            .id(("editor-fold-icon", ix))
            .test_support()
            .absolute()
            .left(px(2.))
            .top(px(-1.))
            .size(fold_size)
            .flex()
            .items_center()
            .justify_center()
            .child(Icon::new(icon).size(fold_size).text_color(muted_foreground))
            .into_any_element()
    }));
    style
}
