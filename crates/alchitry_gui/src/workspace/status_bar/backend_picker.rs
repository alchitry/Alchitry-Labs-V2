use alchitry_boards::FpgaFamily;
use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{ActiveTheme, tooltip::Tooltip},
    prelude::FluentBuilder as _,
    *,
};

use crate::{services::toolchain::ToolchainManager, ui::popup_shadow, workspace::WorkspaceShell};

use super::{
    board_picker::board_option_hover_colors, fallback_anchor_bounds, status_bar_pill_shadows,
};

fn family_label(family: FpgaFamily) -> &'static str {
    match family {
        FpgaFamily::Artix7 => "Artix-7",
        FpgaFamily::Ice40 => "iCE40",
    }
}

fn vendor_label(family: FpgaFamily) -> &'static str {
    match family {
        FpgaFamily::Artix7 => "Vivado",
        FpgaFamily::Ice40 => "iCEcube2",
    }
}

fn open_source_detail(family: FpgaFamily) -> &'static str {
    match family {
        FpgaFamily::Artix7 => "OSS CAD + openXC7",
        FpgaFamily::Ice40 => "OSS CAD Suite",
    }
}

impl WorkspaceShell {
    fn open_source_enabled_for(&self, family: FpgaFamily) -> bool {
        let settings = self.settings_store.settings();
        match family {
            FpgaFamily::Artix7 => settings.au_pt_open_source_build,
            FpgaFamily::Ice40 => settings.cu_open_source_build,
        }
    }

    fn refresh_backend_availability(&mut self) {
        #[cfg(test)]
        let manager = self
            .toolchain_stores_override
            .clone()
            .map(ToolchainManager::with_stores)
            .unwrap_or_else(ToolchainManager::new);
        #[cfg(not(test))]
        let manager = ToolchainManager::new();

        let snapshot = manager.snapshot();
        self.backend_open_source_disabled = (
            snapshot.cu_backend_disabled_reason(),
            snapshot.au_pt_backend_disabled_reason(),
        );
    }

    fn open_source_disabled_reason(&self, family: FpgaFamily) -> Option<&'static str> {
        match family {
            FpgaFamily::Ice40 => self.backend_open_source_disabled.0,
            FpgaFamily::Artix7 => self.backend_open_source_disabled.1,
        }
    }

    fn request_backend_change(
        &mut self,
        family: FpgaFamily,
        use_open_source: bool,
        cx: &mut Context<Self>,
    ) {
        if self.active_job.is_some() {
            *self.shared.status.borrow_mut() =
                "Wait for the current job to finish before changing build backends.".to_owned();
            cx.notify();
            return;
        }
        if self.open_source_enabled_for(family) == use_open_source {
            return;
        }
        if use_open_source {
            self.refresh_backend_availability();
            if let Some(reason) = self.open_source_disabled_reason(family) {
                *self.shared.status.borrow_mut() = reason.to_owned();
                cx.notify();
                return;
            }
        }
        let backend_name = if use_open_source {
            "Open Source"
        } else {
            vendor_label(family)
        };
        if let Err(error) = self
            .settings_store
            .set_open_source_build(family, use_open_source)
        {
            *self.shared.status.borrow_mut() =
                format!("Could not save build backend setting: {error}");
        } else {
            *self.shared.status.borrow_mut() = format!(
                "{} build backend switched to {backend_name}.",
                family_label(family)
            );
        }
        self.notify_panels(cx);
        cx.notify();
    }

    pub(super) fn render_backend_pill(
        &self,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let board = self
            .shared
            .session
            .borrow()
            .as_ref()
            .and_then(|session| session.info.board)?;
        let family = board.family();
        let use_open_source = self.open_source_enabled_for(family);
        let label = if use_open_source {
            "Open Source"
        } else {
            vendor_label(family)
        };
        let aria = format!("Build backend: {label}");
        let theme = cx.theme();
        let is_dark = theme.is_dark();
        let hover_bg = if self.backend_picker_open {
            theme.button_secondary_active
        } else {
            theme.button_secondary_hover
        };
        let (pill_shadows, pressed) = status_bar_pill_shadows(
            is_dark,
            self.backend_picker_open,
            self.backend_picker_open.then_some(theme.primary),
        );
        let bounds_cell = self.backend_pill_bounds.clone();

        Some(
            div()
                .id("status-bar-backend-pill")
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
                .bg(if self.backend_picker_open {
                    theme.button_secondary_active
                } else {
                    theme.button_secondary
                })
                .shadow(pill_shadows)
                .text_color(theme.foreground)
                .cursor_pointer()
                .hover(move |pill| pill.bg(hover_bg))
                .active(move |pill| pill.shadow(pressed))
                .tooltip(|window, cx| {
                    Tooltip::new("Build backend · Click to switch").build(window, cx)
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(load) = this.load_status.as_mut() {
                        load.popover_open = false;
                    }
                    this.board_picker_open = false;
                    let opening = !this.backend_picker_open;
                    if opening {
                        this.refresh_backend_availability();
                    }
                    this.backend_picker_open = opening;
                    cx.notify();
                }))
                .child(
                    div()
                        .size(px(6.))
                        .rounded_sm()
                        .bg(if use_open_source {
                            theme.success
                        } else {
                            theme.primary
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

    pub(super) fn render_backend_picker_popover(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let board = self
            .shared
            .session
            .borrow()
            .as_ref()
            .and_then(|session| session.info.board)?;
        let family = board.family();
        let use_open_source = self.open_source_enabled_for(family);
        let theme = cx.theme();
        let (hover_bg, disabled_hover_bg) = board_option_hover_colors(theme.popover, theme.accent);
        let trigger = {
            let measured = self.backend_pill_bounds.get();
            if measured.size.width > px(0.) {
                measured
            } else {
                fallback_anchor_bounds(window, px(200.))
            }
        };

        let job_running_reason = self
            .active_job
            .is_some()
            .then_some("Wait for the current job to finish before changing build backends.");

        let vendor_name = vendor_label(family);
        let options = [
            (
                "backend-picker-option-vendor",
                vendor_name,
                "Vendor",
                false,
                !use_open_source,
                job_running_reason.filter(|_| use_open_source),
            ),
            (
                "backend-picker-option-open-source",
                "Open Source",
                open_source_detail(family),
                true,
                use_open_source,
                if use_open_source {
                    None
                } else {
                    job_running_reason.or_else(|| self.open_source_disabled_reason(family))
                },
            ),
        ];

        let rows = options
            .into_iter()
            .map(
                |(row_id, title, detail, target_open_source, selected, disabled_reason)| {
                    let is_disabled = disabled_reason.is_some() && !selected;
                    let aria_label = match disabled_reason {
                        Some(reason) if !selected => format!("{title} — unavailable: {reason}"),
                        _ if selected => format!("{title} (selected)"),
                        _ => title.to_owned(),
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
                                        .child(title),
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
                                .child(detail),
                        );

                    if let Some(reason) = disabled_reason.filter(|_| !selected) {
                        base.cursor_default()
                            .hover(move |row| row.bg(disabled_hover_bg))
                            .tooltip(move |window, cx| Tooltip::new(reason).build(window, cx))
                            .into_any_element()
                    } else {
                        base.cursor_pointer()
                            .hover(move |row| row.bg(hover_bg))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.backend_picker_open = false;
                                this.request_backend_change(family, target_open_source, cx);
                                cx.notify();
                            }))
                            .into_any_element()
                    }
                },
            )
            .collect::<Vec<_>>();

        let card = div()
            .id("backend-picker-popover")
            .test_support()
            .aria_label("Build backend picker")
            .w(px(276.))
            .occlude()
            .flex()
            .flex_col()
            .gap_0p5()
            .p_1p5()
            .font_family(theme.font_family.clone())
            .text_sm()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius)
            .shadow(popup_shadow(theme.is_dark()))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                if !trigger.contains(&event.position) {
                    this.backend_picker_open = false;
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
                    .child(div().font_semibold().child("Build Backend"))
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .child(family_label(family)),
                    ),
            )
            .children(rows);

        Some(
            deferred(
                anchored()
                    .attach(trigger, Anchor::TopRight)
                    .anchor(Anchor::BottomRight)
                    .child(div().pb_1().child(card)),
            )
            .with_priority(1),
        )
    }
}
