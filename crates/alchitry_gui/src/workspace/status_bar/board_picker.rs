use alchitry_boards::{BOARD_DISPLAY_ORDER, Board, FpgaFamily};
use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{ActiveTheme, Colorize, tooltip::Tooltip},
    prelude::FluentBuilder as _,
    *,
};

use crate::workspace::WorkspaceShell;

use super::fallback_anchor_bounds;

fn family_label(family: FpgaFamily) -> &'static str {
    match family {
        FpgaFamily::Artix7 => "Artix-7",
        FpgaFamily::Ice40 => "iCE40",
    }
}

pub(crate) fn board_option_hover_colors(popover: Hsla, accent: Hsla) -> (Hsla, Hsla) {
    (accent, popover.mix(accent, 0.35))
}

impl WorkspaceShell {
    pub(super) fn render_board_pill(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let current_board = {
            let session = self.shared.session.borrow();
            let session = session.as_ref()?;
            session.info.board
        };
        let theme = cx.theme();
        let hover_bg = theme.muted;
        let bounds_cell = self.board_pill_bounds.clone();
        let label = current_board
            .map(|board| board.name().to_owned())
            .unwrap_or_else(|| "Select board".to_owned());
        let aria = match current_board {
            Some(board) => format!("Target board: {}", board.name()),
            None => "Target board: None selected".to_owned(),
        };

        Some(
            div()
                .id("status-bar-board-pill")
                .test_support()
                .aria_label(aria)
                .relative()
                .flex_none()
                .flex()
                .items_center()
                .gap_1p5()
                .h(rems(1.75))
                .px_2p5()
                .rounded_sm()
                .border_1()
                .border_color(if self.board_picker_open {
                    theme.primary
                } else {
                    theme.border
                })
                .bg(if self.board_picker_open {
                    theme.muted
                } else {
                    theme.background
                })
                .text_color(if current_board.is_some() {
                    theme.foreground
                } else {
                    theme.warning
                })
                .cursor_pointer()
                .hover(move |pill| pill.bg(hover_bg))
                .tooltip(|window, cx| {
                    Tooltip::new("Target board · Click to switch").build(window, cx)
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(load) = this.load_status.as_mut() {
                        load.popover_open = false;
                    }
                    this.backend_picker_open = false;
                    this.board_picker_open = !this.board_picker_open;
                    cx.notify();
                }))
                .child(
                    div()
                        .size(px(6.))
                        .rounded_sm()
                        .bg(if current_board.is_some() {
                            theme.primary
                        } else {
                            theme.warning
                        })
                        .flex_none(),
                )
                .child(div().whitespace_nowrap().child(label))
                .child(div().text_color(theme.muted_foreground).child("▾"))
                .child(
                    canvas(
                        move |bounds, _, _| {
                            bounds_cell.set(bounds);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                ),
        )
    }

    pub(super) fn render_board_picker_popover(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (hover_bg, disabled_hover_bg) = board_option_hover_colors(theme.popover, theme.accent);
        let current_board = self
            .shared
            .session
            .borrow()
            .as_ref()
            .and_then(|session| session.info.board);
        let trigger = {
            let measured = self.board_pill_bounds.get();
            if measured.size.width > px(0.) {
                measured
            } else {
                fallback_anchor_bounds(window, px(72.))
            }
        };

        let rows = BOARD_DISPLAY_ORDER
            .into_iter()
            .map(|board| {
                let selected = current_board == Some(board);
                let disabled_reason = self.board_switch_disabled_reason(board);
                let is_disabled = disabled_reason.is_some() && !selected;
                let family = family_label(board.family());
                let row_id =
                    SharedString::from(format!("board-picker-option-{}", board_slug(board)));
                let aria_label = match &disabled_reason {
                    Some(reason) if !selected => {
                        format!("{} — unavailable: {reason}", board.name())
                    }
                    _ if selected => format!("{} (selected)", board.name()),
                    _ => board.name().to_owned(),
                };

                let base = div()
                    .id(row_id)
                    .test_support()
                    .aria_label(aria_label)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_2p5()
                    .py_1()
                    .rounded_sm()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .w(px(12.))
                                    .flex_none()
                                    .text_color(theme.primary)
                                    .child(if selected { "✓" } else { "" }),
                            )
                            .child(
                                div()
                                    .whitespace_nowrap()
                                    .when(selected, |el| el.font_semibold())
                                    .text_color(if is_disabled {
                                        theme.muted_foreground.alpha(0.55)
                                    } else {
                                        theme.popover_foreground
                                    })
                                    .child(board.name()),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(if is_disabled {
                                theme.muted_foreground.alpha(0.45)
                            } else {
                                theme.muted_foreground
                            })
                            .child(family),
                    );

                if let Some(reason) = disabled_reason.filter(|_| !selected) {
                    base.cursor_default()
                        .hover(move |row| row.bg(disabled_hover_bg))
                        .tooltip(move |window, cx| Tooltip::new(reason.clone()).build(window, cx))
                        .into_any_element()
                } else {
                    base.cursor_pointer()
                        .hover(move |row| row.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.board_picker_open = false;
                            this.request_board_change(board, window, cx);
                            cx.notify();
                        }))
                        .into_any_element()
                }
            })
            .collect::<Vec<_>>();

        let card = div()
            .id("board-picker-popover")
            .test_support()
            .aria_label("Target board picker")
            .w(px(276.))
            .occlude()
            .flex()
            .flex_col()
            .gap_0p5()
            .p_1p5()
            .font_family(theme.font_family.clone())
            .text_xs()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius)
            .shadow_md()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                if !trigger.contains(&event.position) {
                    this.board_picker_open = false;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_2p5()
                    .py_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .mb_0p5()
                    .child(div().font_semibold().child("Target Board"))
                    .child(div().text_color(theme.muted_foreground).child("FPGA")),
            )
            .children(rows);

        deferred(
            anchored()
                .attach(trigger, Anchor::TopRight)
                .anchor(Anchor::BottomRight)
                .child(div().pb_1().child(card)),
        )
        .with_priority(1)
    }
}

pub(crate) fn board_slug(board: Board) -> &'static str {
    match board {
        Board::Au => "au",
        Board::AuPlus => "au-plus",
        Board::AuV2T35 => "au-v2-35t",
        Board::AuV2T50 => "au-v2-50t",
        Board::Cu => "cu",
        Board::CuV2 => "cu-v2",
        Board::PtV2T100 => "pt-v2-100t",
        Board::PtV2T200 => "pt-v2-200t",
    }
}

#[cfg(test)]
mod tests {
    use super::board_option_hover_colors;
    use gpui_kit::{Hsla, component::Colorize, rgb};

    #[test]
    fn board_option_hover_colors_contrast_with_dark_popover() {
        let popover: Hsla = rgb(0x333333).into();
        let foreground: Hsla = rgb(0xffffff).into();
        let accent = popover.mix(foreground, 0.12);
        let (enabled, disabled) = board_option_hover_colors(popover, accent);

        assert_eq!(enabled, accent);
        assert_ne!(enabled, popover);
        assert_ne!(disabled, popover);
        assert!(enabled.l > disabled.l);
        assert!(disabled.l > popover.l);
    }

    #[test]
    fn board_option_hover_colors_contrast_with_light_popover() {
        let popover: Hsla = rgb(0xffffff).into();
        let foreground: Hsla = rgb(0x1e2024).into();
        let accent = popover.mix(foreground, 0.09);
        let (enabled, disabled) = board_option_hover_colors(popover, accent);

        assert_eq!(enabled, accent);
        assert_ne!(enabled, popover);
        assert_ne!(disabled, popover);
        assert!(enabled.l < disabled.l);
        assert!(disabled.l < popover.l);
    }
}
