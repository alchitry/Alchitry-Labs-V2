//! Editor hover tooltips sized to their content.
//!
//! Keeps the toolkit's hover timing and requests, then presents the result
//! using the reusable [`MarkdownHoverPopover`](crate::ui::MarkdownHoverPopover).
use std::{ops::Range, rc::Rc};

use alchitry_project::{CodeActionKind, Language, WorkspaceCodeAction};
use gpui_kit::{
    base::input::{HoverProvider, Rope, RopeExt as _},
    *,
};
use lsp_types::{Hover, HoverContents, MarkedString};
use text_size::{TextRange, TextSize};

use crate::ui::{HoverQuickFix, MarkdownHoverPopover};

use super::EditorTabPanel;

const MAX_HOVER_QUICK_FIXES: usize = 3;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SymbolHover {
    pub(crate) symbol_range: Range<usize>,
    pub(crate) hover: Hover,
    pub(crate) quick_fixes: Vec<WorkspaceCodeAction>,
}

impl SymbolHover {
    pub(crate) fn markdown(&self) -> String {
        match &self.hover.contents {
            HoverContents::Scalar(scalar) => marked_string(scalar),
            HoverContents::Array(items) => items
                .iter()
                .map(marked_string)
                .collect::<Vec<_>>()
                .join("\n\n"),
            HoverContents::Markup(markup) => markup.value.clone(),
        }
    }
}

fn marked_string(value: &MarkedString) -> String {
    match value {
        MarkedString::String(text) => text.clone(),
        MarkedString::LanguageString(code) => {
            format!("```{}\n{}\n```", code.language, code.value)
        }
    }
}

/// Forwards hover answers to the editor panel instead of the toolkit popover.
pub(crate) struct PanelHoverProvider {
    pub(crate) inner: Rc<dyn HoverProvider>,
    pub(crate) panel: WeakEntity<EditorTabPanel>,
}

impl HoverProvider for PanelHoverProvider {
    fn hover(
        &self,
        text: &Rope,
        offset: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<Option<Hover>>> {
        let request = self.inner.hover(text, offset, window, cx);
        let word_range = text.word_range(offset).unwrap_or(offset..offset);
        let text = text.clone();
        let panel = self.panel.clone();
        let expected_generation = self
            .panel
            .upgrade()
            .map(|panel| panel.read(cx).shared.generation.get());
        cx.spawn(async move |cx| {
            let Some(hover) = request.await? else {
                cx.update(|cx| {
                    let _ = panel.update(cx, |panel, cx| {
                        if expected_generation == Some(panel.shared.generation.get()) {
                            panel.present_symbol_hover(None, &text, cx);
                        }
                    });
                });
                return Ok(None);
            };
            let symbol_range = hover.range.map_or(word_range, |range| {
                text.position_to_offset(&range.start)..text.position_to_offset(&range.end)
            });

            // When hovering a diagnostic on a writable Lucid or ACF file, fetch matching quick
            // fixes so the hover popover can expose one-click fix buttons.
            let quick_fix_receiver = cx.update(|cx| {
                panel.upgrade().and_then(|panel| {
                    let panel = panel.read(cx);
                    if expected_generation != Some(panel.shared.generation.get()) {
                        return None;
                    }
                    let doc = panel.shared.documents.borrow().get(panel.file).cloned()?;
                    if doc.read_only
                        || !matches!(
                            doc.language,
                            Language::Lucid
                                | Language::Acf
                                | Language::SystemVerilog
                                | Language::SystemVerilogHeader
                        )
                    {
                        return None;
                    }
                    let has_diag = panel.shared.diagnostics.borrow().iter().any(|diag| {
                        if diag.file != panel.file {
                            return false;
                        }
                        let start = usize::from(diag.range.start());
                        let end = usize::from(diag.range.end());
                        if end > start {
                            offset >= start && offset < end
                                || (symbol_range.start < end && start < symbol_range.end)
                        } else {
                            offset == start
                        }
                    });
                    if !has_diag {
                        return None;
                    }
                    let query_range = TextRange::new(
                        TextSize::from(symbol_range.start.min(u32::MAX as usize) as u32),
                        TextSize::from(symbol_range.end.min(u32::MAX as usize) as u32),
                    );
                    panel.shared.session.borrow().as_ref().map(|session| {
                        session.analysis.code_actions_in_range(
                            panel.file,
                            query_range,
                            doc.revision,
                        )
                    })
                })
            });

            let quick_fixes = if let Some(receiver) = quick_fix_receiver {
                match receiver.recv().await {
                    Ok(Ok(actions)) => actions
                        .into_iter()
                        .filter(|action| action.kind == CodeActionKind::QuickFix)
                        .take(MAX_HOVER_QUICK_FIXES)
                        .collect(),
                    _ => Vec::new(),
                }
            } else {
                Vec::new()
            };

            let result = Some(SymbolHover {
                symbol_range,
                hover,
                quick_fixes,
            });
            cx.update(|cx| {
                let _ = panel.update(cx, |panel, cx| {
                    if expected_generation == Some(panel.shared.generation.get()) {
                        panel.present_symbol_hover(result, &text, cx);
                    }
                });
            });
            // The toolkit popover stays closed; the panel shows the answer.
            Ok(None)
        })
    }
}

impl EditorTabPanel {
    #[cfg(test)]
    pub(crate) fn symbol_hover(&self) -> Option<&SymbolHover> {
        self.symbol_hover.as_ref()
    }

    pub(crate) fn present_symbol_hover(
        &mut self,
        hover: Option<SymbolHover>,
        requested_text: &Rope,
        cx: &mut Context<Self>,
    ) {
        if self.editor.read(cx).text() != requested_text {
            return;
        }
        if self.symbol_hover == hover {
            return;
        }
        self.symbol_hover = hover;
        self.hover_scroll.reset_to_origin();
        cx.notify();
    }

    pub(crate) fn dismiss_symbol_hover(&mut self, cx: &mut Context<Self>) {
        if self.symbol_hover.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn render_symbol_hover(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let hover = self.symbol_hover.as_ref()?;
        let trigger = self.editor.read(cx).range_to_bounds(&hover.symbol_range)?;
        let entity_id = cx.entity_id().as_u64();
        let panel = cx.entity().downgrade();
        let quick_fixes: Vec<HoverQuickFix> = hover
            .quick_fixes
            .iter()
            .cloned()
            .map(|action| {
                let panel = cx.entity().downgrade();
                let title: SharedString = action.title.clone().into();
                let is_preferred = action.is_preferred;
                HoverQuickFix {
                    title,
                    is_preferred,
                    on_apply: Rc::new(move |window, cx| {
                        let action = action.clone();
                        let _ = panel.update(cx, |panel, cx| {
                            panel.apply_code_action(action, window, cx);
                        });
                    }),
                }
            })
            .collect();
        Some(
            MarkdownHoverPopover::new(
                "symbol-hover-popover",
                "symbol-hover-scroll-region",
                ("symbol-hover-markdown", entity_id),
                trigger,
                hover.markdown(),
                move |cx| {
                    let _ = panel.update(cx, |panel, cx| panel.dismiss_symbol_hover(cx));
                },
            )
            .quick_fixes(quick_fixes)
            .render(&self.hover_scroll, window, cx),
        )
    }
}

#[cfg(test)]
mod tests {
    use lsp_types::{
        Hover, HoverContents, LanguageString, MarkedString, MarkupContent, MarkupKind,
    };

    use super::SymbolHover;

    fn hover_with(contents: HoverContents) -> SymbolHover {
        SymbolHover {
            symbol_range: 0..3,
            hover: Hover {
                contents,
                range: None,
            },
            quick_fixes: Vec::new(),
        }
    }

    #[test]
    fn symbol_hover_markdown_formats_all_lsp_hover_contents_variants() {
        let scalar_str = hover_with(HoverContents::Scalar(MarkedString::String(
            "plain doc".to_owned(),
        )));
        assert_eq!(scalar_str.markdown(), "plain doc");

        let scalar_lang = hover_with(HoverContents::Scalar(MarkedString::LanguageString(
            LanguageString {
                language: "lucid".to_owned(),
                value: "sig a[8]".to_owned(),
            },
        )));
        assert_eq!(scalar_lang.markdown(), "```lucid\nsig a[8]\n```");

        let array = hover_with(HoverContents::Array(vec![
            MarkedString::LanguageString(LanguageString {
                language: "lucid".to_owned(),
                value: "input clk".to_owned(),
            }),
            MarkedString::String("100 MHz system clock".to_owned()),
        ]));
        assert_eq!(
            array.markdown(),
            "```lucid\ninput clk\n```\n\n100 MHz system clock"
        );

        let markup = hover_with(HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: "**bold**".to_owned(),
        }));
        assert_eq!(markup.markdown(), "**bold**");
    }
}
