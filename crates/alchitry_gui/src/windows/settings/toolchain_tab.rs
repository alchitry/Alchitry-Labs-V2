use gpui_kit::{
    base::{Disableable, StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Sizable,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
    },
    prelude::FluentBuilder,
    *,
};

use crate::{
    services::toolchain::{
        DownloadSource, DownloadedVersion, PackageId, PackageSnapshot, ToolchainAction,
    },
    ui::{card, form_error},
};

use super::SettingsWindow;

#[derive(Clone, Copy)]
enum PillTone {
    Active,
    Update,
    Muted,
}

struct PackageMeta {
    id: PackageId,
    title: &'static str,
    description: &'static str,
}

const PACKAGES: [PackageMeta; 3] = [
    PackageMeta {
        id: PackageId::OssCad,
        title: "OSS CAD Suite",
        description: "Simulation, Cu (iCE40) builds, and Artix-7 synthesis.",
    },
    PackageMeta {
        id: PackageId::OpenXc7,
        title: "openXC7",
        description: "Artix-7 (Au and Pt) place-and-route and bitstream tools. Requires OSS CAD Suite.",
    },
    PackageMeta {
        id: PackageId::Ty,
        title: "Ty",
        description: "Python type checking and completions for testbenches.",
    },
];

impl SettingsWindow {
    fn render_status_pill(
        label: impl Into<SharedString>,
        tone: PillTone,
        cx: &App,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let (bg, border, text_color, show_dot) = match tone {
            PillTone::Active => (
                theme.success.alpha(0.16),
                theme.success.alpha(0.45),
                theme.foreground,
                true,
            ),
            PillTone::Update => (
                theme.primary.alpha(0.18),
                theme.primary.alpha(0.55),
                theme.foreground,
                false,
            ),
            PillTone::Muted => (theme.muted, theme.border, theme.muted_foreground, false),
        };
        let mut pill = div()
            .flex()
            .items_center()
            .gap_1p5()
            .px_2()
            .py_0p5()
            .rounded_full()
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_xs()
            .font_medium()
            .text_color(text_color);
        if show_dot {
            pill = pill.child(div().w_2().h_2().rounded_full().bg(theme.success));
        }
        pill.child(label.into())
    }

    fn render_download_row(
        &self,
        package: PackageId,
        download: &DownloadedVersion,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let key = package.key();
        let mut meta_parts = Vec::new();
        if download.source != DownloadSource::User {
            meta_parts.push(download.source.label().to_owned());
        }
        if download.size_bytes > 0 {
            meta_parts.push(format_bytes(download.size_bytes));
        }
        if let Some(detail) = &download.detail {
            meta_parts.push(detail.clone());
        }

        let mut left = div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_2()
            .child(div().w_2().h_2().rounded_full().bg(if download.active {
                cx.theme().success
            } else {
                cx.theme().border
            }))
            .child(
                div()
                    .text_sm()
                    .when(download.active, |this| this.font_medium())
                    .child(download.version.clone()),
            );

        if download.active {
            left = left.child(Self::render_status_pill("Active", PillTone::Active, cx));
        }
        if !meta_parts.is_empty() {
            left = left.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(meta_parts.join(" · ")),
            );
        }

        let mut row = div()
            .id(format!("settings-toolchain-{key}-download-{}", download.id))
            .test_support()
            .flex()
            .items_center()
            .gap_2()
            .py_1()
            .child(left);

        if download.can_activate {
            let id = download.id.clone();
            row = row.child(
                Button::new(format!("settings-toolchain-{key}-use-{}", download.id))
                    .outline()
                    .small()
                    .label("Use")
                    .disabled(self.toolchain_busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.start_toolchain_action(
                            ToolchainAction::Use {
                                package,
                                id: id.clone(),
                            },
                            cx,
                        )
                    })),
            );
        }
        if download.can_remove {
            let id = download.id.clone();
            row = row.child(
                Button::new(format!("settings-toolchain-{key}-remove-{}", download.id))
                    .ghost()
                    .small()
                    .label("Remove")
                    .disabled(self.toolchain_busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.start_toolchain_action(
                            ToolchainAction::Remove {
                                package,
                                id: id.clone(),
                            },
                            cx,
                        )
                    })),
            );
        }
        row
    }

    fn render_package_card(
        &self,
        meta: PackageMeta,
        snapshot: &PackageSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let key = meta.id.key();
        let status_pill = if !snapshot.supported {
            Some(("Unavailable".to_owned(), PillTone::Muted))
        } else if let Some(update) = &snapshot.update_available {
            Some((format!("Update available: {update}"), PillTone::Update))
        } else if !snapshot.is_installed() {
            Some(("Not downloaded".to_owned(), PillTone::Muted))
        } else {
            None
        };

        let mut title_row = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_2()
            .child(div().text_sm().font_semibold().child(meta.title));
        if let Some((pill_label, pill_tone)) = status_pill {
            title_row = title_row.child(
                div()
                    .id(format!("settings-toolchain-{key}-status"))
                    .test_support()
                    .child(Self::render_status_pill(pill_label, pill_tone, cx)),
            );
        }

        let header_left = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(title_row)
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(meta.description),
            );

        let mut header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(header_left);

        if snapshot.supported && !snapshot.is_externally_active() {
            if !snapshot.is_installed() {
                let label = snapshot
                    .pinned_version
                    .as_deref()
                    .map_or_else(|| "Download".to_owned(), |ver| format!("Download {ver}"));
                let package = meta.id;
                header = header.child(
                    Button::new(format!("settings-toolchain-{key}-install"))
                        .primary()
                        .small()
                        .label(label)
                        .disabled(self.toolchain_busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.start_toolchain_action(ToolchainAction::Install(package), cx)
                        })),
                );
            } else if let Some(update) = &snapshot.update_available {
                let package = meta.id;
                header = header.child(
                    Button::new(format!("settings-toolchain-{key}-update"))
                        .primary()
                        .small()
                        .label(format!("Update to {update}"))
                        .disabled(self.toolchain_busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.start_toolchain_action(ToolchainAction::Update(package), cx)
                        })),
                );
            }
        }

        let mut container = card(cx)
            .id(format!("settings-toolchain-{key}-card"))
            .test_support()
            .child(header);

        let has_rows = !snapshot.downloads.is_empty() || snapshot.is_externally_active();
        if has_rows {
            let mut list = div()
                .flex()
                .flex_col()
                .gap_1()
                .pt_2()
                .mt_1()
                .border_t_1()
                .border_color(cx.theme().border);

            if snapshot.is_externally_active()
                && let Some(source) = snapshot.active_source
            {
                let version = snapshot.active_version.as_deref().unwrap_or("detected");
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .child(div().w_2().h_2().rounded_full().bg(cx.theme().success))
                        .child(div().text_sm().font_medium().child(version.to_owned()))
                        .child(Self::render_status_pill(
                            source.label(),
                            PillTone::Active,
                            cx,
                        ))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("Managed outside Alchitry Labs"),
                        ),
                );
            }

            for download in &snapshot.downloads {
                list = list.child(self.render_download_row(meta.id, download, cx));
            }
            container = container.child(list);
        }

        container
    }

    pub(super) fn render_open_source_toolchain(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut toolbar_actions = div().flex().items_center().flex_wrap().gap_2().child(
            Button::new("settings-toolchain-check-all")
                .outline()
                .small()
                .label("Check for updates")
                .disabled(self.toolchain_busy)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.start_toolchain_action(ToolchainAction::CheckAll, cx)
                })),
        );

        if self.toolchain_snapshot.has_missing_supported() {
            toolbar_actions = toolbar_actions.child(
                Button::new("settings-toolchain-install-all")
                    .outline()
                    .small()
                    .label("Download missing")
                    .disabled(self.toolchain_busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.start_toolchain_action(ToolchainAction::InstallMissing, cx)
                    })),
            );
        }

        if self.toolchain_snapshot.has_any_update() {
            toolbar_actions = toolbar_actions.child(
                Button::new("settings-toolchain-update-all")
                    .primary()
                    .small()
                    .label("Update all")
                    .disabled(self.toolchain_busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.start_toolchain_action(ToolchainAction::UpdateAll, cx)
                    })),
            );
        }

        let cu_disabled_reason = self.toolchain_snapshot.cu_backend_disabled_reason();
        let au_pt_disabled_reason = self.toolchain_snapshot.au_pt_backend_disabled_reason();

        let mut cu_backend_row = div().flex().flex_col().gap_0p5().child(
            Checkbox::new("settings-cu-open-source-build")
                .label("Use open source toolchain for Cu (iCE40) builds")
                .checked(self.cu_open_source_build && cu_disabled_reason.is_none())
                .disabled(cu_disabled_reason.is_some())
                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                    if this
                        .toolchain_snapshot
                        .cu_backend_disabled_reason()
                        .is_none()
                    {
                        this.cu_open_source_build = *checked;
                        cx.notify();
                    }
                })),
        );
        if let Some(reason) = cu_disabled_reason {
            cu_backend_row = cu_backend_row.child(
                div()
                    .id("settings-cu-open-source-disabled-reason")
                    .test_support()
                    .aria_label(reason)
                    .pl_6()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(reason),
            );
        }

        let mut au_pt_backend_row = div().flex().flex_col().gap_0p5().child(
            Checkbox::new("settings-au-pt-open-source-build")
                .label("Use open source toolchain for Au and Pt (Artix-7) builds")
                .checked(self.au_pt_open_source_build && au_pt_disabled_reason.is_none())
                .disabled(au_pt_disabled_reason.is_some())
                .on_change(cx.listener(|this, checked: &bool, _, cx| {
                    if this
                        .toolchain_snapshot
                        .au_pt_backend_disabled_reason()
                        .is_none()
                    {
                        this.au_pt_open_source_build = *checked;
                        cx.notify();
                    }
                })),
        );
        if let Some(reason) = au_pt_disabled_reason {
            au_pt_backend_row = au_pt_backend_row.child(
                div()
                    .id("settings-au-pt-open-source-disabled-reason")
                    .test_support()
                    .aria_label(reason)
                    .pl_6()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(reason),
            );
        }

        let mut content = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                card(cx)
                    .child(div().text_sm().font_semibold().child("Build backends"))
                    .child(cu_backend_row)
                    .child(au_pt_backend_row),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .pt_1()
                    .child(div().text_sm().font_semibold().child("Packages"))
                    .child(toolbar_actions),
            );

        if let Some(progress) = &self.toolchain_progress {
            let stage = progress.stage.as_deref().unwrap_or("Working");
            let progress_text = match (progress.bytes_done, progress.bytes_total) {
                (Some(done), Some(total)) => {
                    format!("{stage} · {} / {}", format_bytes(done), format_bytes(total))
                }
                (Some(done), None) => format!("{stage} · {}", format_bytes(done)),
                _ => stage.to_owned(),
            };
            let mut banner = card(cx).child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().text_sm().child(progress_text))
                    .when(self.toolchain_busy, |row| {
                        row.child(
                            Button::new("settings-toolchain-cancel")
                                .outline()
                                .small()
                                .label("Cancel")
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.cancel_toolchain_action(cx)),
                                ),
                        )
                    }),
            );
            if let Some(log) = &progress.log {
                banner = banner.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(log.clone()),
                );
            }
            content = content.child(banner);
        } else if self.toolchain_busy {
            content = content.child(
                card(cx).child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .text_sm()
                                .child("Starting toolchain operation…"),
                        )
                        .child(
                            Button::new("settings-toolchain-cancel")
                                .outline()
                                .small()
                                .label("Cancel")
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.cancel_toolchain_action(cx)),
                                ),
                        ),
                ),
            );
        }

        if let Some(message) = &self.toolchain_message {
            content = content.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(message.clone()),
            );
        }
        if let Some(error) = &self.toolchain_error {
            content = content.child(form_error(error.clone(), cx));
        }

        for meta in PACKAGES {
            let snapshot = self.toolchain_snapshot.package(meta.id);
            content = content.child(self.render_package_card(meta, snapshot, cx));
        }

        content
    }
}

fn format_bytes(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    format!("{:.1} MiB", bytes as f64 / MIB)
}
