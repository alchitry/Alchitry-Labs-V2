use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

use alchitry_diagnostics::Severity;
use gpui_kit::{
    base::input::{LineDecoration, LineDecorationProvider},
    component::ActiveTheme,
    *,
};

pub(super) fn severity_rank(severity: Severity) -> u8 {
    match severity {
        Severity::Info => 1,
        Severity::Warning => 2,
        Severity::Error => 3,
    }
}

pub(super) struct DiagnosticLineProvider {
    pub(super) line_severities: Rc<RefCell<BTreeMap<usize, Severity>>>,
}

impl LineDecorationProvider for DiagnosticLineProvider {
    fn line_decorations(&self, rows: std::ops::Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let error_bg = cx.theme().danger.alpha(0.08);
        let warning_bg = cx.theme().warning.alpha(0.08);
        let info_bg = cx.theme().info.alpha(0.06);
        self.line_severities
            .borrow()
            .range(rows)
            .map(|(&row, &severity)| {
                let color = severity_band_color(severity, error_bg, warning_bg, info_bg);
                LineDecoration::new(row).with_background(color)
            })
            .collect()
    }
}

pub(super) fn severity_band_color(
    severity: Severity,
    error: gpui_kit::Hsla,
    warning: gpui_kit::Hsla,
    info: gpui_kit::Hsla,
) -> gpui_kit::Hsla {
    match severity {
        Severity::Error => error,
        Severity::Warning => warning,
        Severity::Info => info,
    }
}
