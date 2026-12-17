//! Editor hover tooltips sized to their content.
//!
//! The toolkit's built-in hover popover always takes a fixed width. The panel
//! keeps the toolkit's hover timing and requests, but presents the answer in
//! its own popover that is only as wide as its content.
use std::{ops::Range, rc::Rc};

use gpui_kit::{
    StatefulInteractiveElement,
    base::{
        TestSupportExt,
        input::{HoverProvider, Rope, RopeExt as _},
    },
    component::{
        ActiveTheme,
        text::{TextView, TextViewStyle},
    },
    *,
};
use lsp_types::{Hover, HoverContents, MarkedString};

use super::{EditorTabPanel, SmoothScrollExt};

/// Maximum tooltip size, in rems, matching the toolkit's hover popover.
const MAX_WIDTH_REMS: f32 = 32.;
const MAX_HEIGHT_REMS: f32 = 20.;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SymbolHover {
    pub(crate) symbol_range: Range<usize>,
    pub(crate) hover: Hover,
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
        cx.spawn(async move |cx| {
            let result = request.await?.map(|hover| {
                let symbol_range = hover.range.map_or(word_range, |range| {
                    text.position_to_offset(&range.start)..text.position_to_offset(&range.end)
                });
                SymbolHover {
                    symbol_range,
                    hover,
                }
            });
            cx.update(|cx| {
                let _ = panel.update(cx, |panel, cx| {
                    panel.present_symbol_hover(result, &text, cx);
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
        let theme = cx.theme();
        let max_width = window.rem_size() * MAX_WIDTH_REMS;
        let max_height = window.rem_size() * MAX_HEIGHT_REMS;
        let markdown = TextView::markdown(("symbol-hover-markdown", entity_id), hover.markdown())
            .style(
                TextViewStyle::default()
                    .paragraph_gap(rems(0.5))
                    .code_block(
                        StyleRefinement::default()
                            .bg(theme.transparent)
                            .p_0()
                            .border_0()
                            .rounded_none()
                            .text_size(rems(0.75)),
                    ),
            )
            .code_block_actions(|_, _, _| Empty)
            .selectable(true);
        let dismiss_listener = {
            let panel = panel.clone();
            move |_: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                let _ = panel.update(cx, |panel, cx| panel.dismiss_symbol_hover(cx));
            }
        };
        let content = div()
            .id("symbol-hover-popover")
            .test_support()
            .relative()
            .flex_none()
            .flex()
            .flex_col()
            .occlude()
            .max_w(max_width)
            .max_h(max_height)
            .overflow_hidden()
            .font_family(theme.font_family.clone())
            .text_sm()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius)
            .shadow_md()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(dismiss_listener)
            .child(
                div()
                    .id("symbol-hover-scroll-region")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(div().p_2().child(markdown))
                    .smooth_scroll(&self.hover_scroll),
            )
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let keep_open = trigger.union(&bounds);
                        let panel_on_move = panel.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, _, _, cx| {
                            if !keep_open.contains(&event.position) {
                                let _ = panel_on_move
                                    .update(cx, |panel, cx| panel.dismiss_symbol_hover(cx));
                            }
                        });
                        let panel_on_exit = panel.clone();
                        window.on_mouse_event(move |event: &MouseExitEvent, _, window, cx| {
                            let viewport = Bounds::new(Point::default(), window.viewport_size());
                            if !viewport.contains(&event.position)
                                || !keep_open.contains(&event.position)
                            {
                                let _ = panel_on_exit
                                    .update(cx, |panel, cx| panel.dismiss_symbol_hover(cx));
                            }
                        });
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            );
        Some(
            deferred(
                anchored()
                    .attach(trigger, Anchor::TopLeft)
                    .anchor(Anchor::BottomLeft)
                    .child(content),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}
