use alchitry_toolchain::InstallKind;
use gpui_kit::{
    base::{Disableable, StyledExt},
    component::{
        ActiveTheme, Sizable,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
    },
    *,
};

use crate::{
    services::toolchain::{Component, ToolchainAction, ToolchainInstall},
    ui::{card, form_error, section_description},
};

use super::SettingsWindow;

struct ComponentCard {
    id: &'static str,
    title: &'static str,
    status: String,
    component: Component,
    supported: bool,
    installed: bool,
    update_available: bool,
}

impl SettingsWindow {
    fn render_component_card(
        &self,
        info: ComponentCard,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let disabled = self.toolchain_busy;
        let mut buttons = div().flex().flex_wrap().gap_2().child(
            Button::new(format!("settings-toolchain-{}-install", info.id))
                .outline()
                .small()
                .label("Install")
                .disabled(disabled || !info.supported || info.installed)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.start_toolchain_action(ToolchainAction::Install(info.component), cx)
                })),
        );
        buttons = buttons.child(
            Button::new(format!("settings-toolchain-{}-check-updates", info.id))
                .outline()
                .small()
                .label("Check for updates")
                .disabled(disabled || !info.supported)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.start_toolchain_action(ToolchainAction::CheckUpdates(info.component), cx)
                })),
        );
        buttons = buttons.child(
            Button::new(format!("settings-toolchain-{}-update", info.id))
                .outline()
                .small()
                .label("Update")
                .disabled(disabled || !info.supported || !info.update_available)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.start_toolchain_action(ToolchainAction::Update(info.component), cx)
                })),
        );
        if info.component == Component::Base {
            buttons = buttons.child(
                Button::new("settings-toolchain-install-latest")
                    .outline()
                    .small()
                    .label("Install latest")
                    .disabled(disabled)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.start_toolchain_action(ToolchainAction::InstallLatest, cx)
                    })),
            );
        }
        card(cx)
            .child(div().text_sm().font_medium().child(info.title))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(info.status),
            )
            .child(buttons)
    }

    pub(super) fn render_open_source_toolchain(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_description = self.toolchain_snapshot.active.as_ref().map_or_else(
            || "No active open source toolchain was found.".to_owned(),
            |active| {
                format!(
                    "{} · {}{} · {} · {}",
                    active.id,
                    active.date,
                    active
                        .openxc7
                        .as_ref()
                        .map_or_else(String::new, |date| format!(" · openXC7 {date}")),
                    install_kind_label(active.kind),
                    active.root.display()
                )
            },
        );
        let mut rows = div().flex().flex_col().gap_2();
        if self.toolchain_snapshot.installs.is_empty() {
            rows = rows.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("No installed toolchains were found."),
            );
        }
        for install in &self.toolchain_snapshot.installs {
            let mut row = div()
                .id(format!("settings-toolchain-install-{}", install.id))
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .child(format!(
                            "{} · {}{}{}",
                            install.id,
                            install.date,
                            install
                                .openxc7
                                .as_ref()
                                .map_or_else(String::new, |date| format!(" · openXC7 {date}")),
                            if install.active { " · Active" } else { "" }
                        ))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!(
                                    "{} · {} · {}",
                                    install_kind_label(install.kind),
                                    profile_labels(install),
                                    install.root.display()
                                )),
                        ),
                );
            if install.kind == InstallKind::User && !install.active {
                let id = install.id.clone();
                row = row.child(
                    Button::new(format!("settings-toolchain-use-{}", install.id))
                        .outline()
                        .small()
                        .label("Use")
                        .disabled(self.toolchain_busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.start_toolchain_action(ToolchainAction::Use(id.clone()), cx)
                        })),
                );
                let id = install.id.clone();
                row = row.child(
                    Button::new(format!("settings-toolchain-remove-{}", install.id))
                        .ghost()
                        .small()
                        .label("Remove")
                        .disabled(self.toolchain_busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.start_toolchain_action(ToolchainAction::Remove(id.clone()), cx)
                        })),
                );
            }
            rows = rows.child(row);
        }

        let mut content = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(section_description(
                "Install and manage the open source FPGA toolchain used by the Cu (iCE40) and Au/Pt (Artix-7) build backends.",
                cx,
            ))
            .child(
                Checkbox::new("settings-cu-open-source-build")
                    .label("Use the open source toolchain for Cu builds")
                    .checked(self.cu_open_source_build)
                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                        this.cu_open_source_build = *checked;
                        cx.notify();
                    })),
            )
            .child(
                Checkbox::new("settings-au-pt-open-source-build")
                    .label("Use the open source toolchain for Au and Pt builds")
                    .checked(self.au_pt_open_source_build)
                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                        this.au_pt_open_source_build = *checked;
                        cx.notify();
                    })),
            )
            .child(section_description(
                "Toolchain operations take effect immediately. Cu and Au/Pt backend choices are saved with Save.",
                cx,
            ))
            .child(self.render_component_card(
                ComponentCard {
                    id: "base",
                    title: "Base OSS tools",
                    status: self.toolchain_snapshot.active.as_ref().map_or_else(
                        || "No active base OSS toolchain is installed.".to_owned(),
                        |active| {
                            let update = self
                                .toolchain_snapshot
                                .base_update
                                .as_ref()
                                .map_or_else(String::new, |date| {
                                    format!(" · update available: {date}")
                                });
                            format!(
                                "{} ({}){update}",
                                active.date,
                                install_kind_label(active.kind)
                            )
                        },
                    ),
                    component: Component::Base,
                    supported: true,
                    installed: self.toolchain_snapshot.active.is_some(),
                    update_available: self.toolchain_snapshot.base_update.is_some(),
                },
                cx,
            ))
            .child(self.render_component_card(
                ComponentCard {
                    id: "artix7",
                    title: "Artix-7 (openXC7)",
                    status: if !self.toolchain_snapshot.artix7.supported {
                        "Not supported on this platform.".to_owned()
                    } else if let Some(installed) = &self.toolchain_snapshot.artix7.installed {
                        let update = self
                            .toolchain_snapshot
                            .artix7
                            .pinned
                            .as_ref()
                            .filter(|pinned| *pinned != installed)
                            .map_or_else(String::new, |pinned| {
                                format!(" · update available: {pinned}")
                            });
                        format!("Installed openXC7 {installed}{update}")
                    } else {
                        format!(
                            "Not installed · pinned openXC7 {}",
                            self.toolchain_snapshot
                                .artix7
                                .pinned
                                .as_deref()
                                .unwrap_or("unknown")
                        )
                    },
                    component: Component::Artix7,
                    supported: self.toolchain_snapshot.artix7.supported,
                    installed: self.toolchain_snapshot.artix7.installed.is_some(),
                    update_available: self.toolchain_snapshot.artix7.update_available,
                },
                cx,
            ))
            .child(self.render_component_card(
                ComponentCard {
                    id: "ty",
                    title: "Ty (Python diagnostics)",
                    status: self.toolchain_snapshot.ty.path.as_ref().map_or_else(
                        || {
                            format!(
                                "Not installed · pinned version {}",
                                self.toolchain_snapshot.ty.pinned.as_deref().unwrap_or("unknown")
                            )
                        },
                        |path| {
                            let version = self
                                .toolchain_snapshot
                                .ty
                                .version
                                .as_deref()
                                .map_or_else(String::new, |version| {
                                    format!(" · version {version}")
                                });
                            let update = if self.toolchain_snapshot.ty.update_available {
                                format!(
                                    " · update available: {}",
                                    self.toolchain_snapshot
                                        .ty
                                        .pinned
                                        .as_deref()
                                        .unwrap_or("")
                                )
                            } else {
                                String::new()
                            };
                            format!(
                                "{} · {}{}{}",
                                self.toolchain_snapshot
                                    .ty
                                    .source
                                    .as_deref()
                                    .unwrap_or("Unknown source"),
                                path.display(),
                                version,
                                update
                            )
                        },
                    ),
                    component: Component::Ty,
                    supported: true,
                    installed: self.toolchain_snapshot.ty.path.is_some(),
                    update_available: self.toolchain_snapshot.ty.update_available,
                },
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("settings-toolchain-install-all")
                            .outline()
                            .label("Install all")
                            .disabled(
                                self.toolchain_busy
                                    || (self.toolchain_snapshot.active.is_some()
                                        && (!self.toolchain_snapshot.artix7.supported
                                            || self.toolchain_snapshot.artix7.installed.is_some())
                                        && self.toolchain_snapshot.ty.path.is_some()),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.start_toolchain_action(ToolchainAction::InstallAll, cx)
                            })),
                    )
                    .child(
                        Button::new("settings-toolchain-check-all")
                            .outline()
                            .label("Check all for updates")
                            .disabled(self.toolchain_busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.start_toolchain_action(ToolchainAction::CheckAll, cx)
                            })),
                    )
                    .child(
                        Button::new("settings-toolchain-update-all")
                            .outline()
                            .label("Update all")
                            .disabled(
                                self.toolchain_busy
                                    || (self.toolchain_snapshot.base_update.is_none()
                                        && !self.toolchain_snapshot.artix7.update_available
                                        && !self.toolchain_snapshot.ty.update_available),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.start_toolchain_action(ToolchainAction::UpdateAll, cx)
                            })),
                    ),
            )
            .child(div().text_sm().child(format!("Active toolchain: {active_description}")))
            .child(div().text_sm().font_medium().child("Installed toolchains"))
            .child(rows)
            ;

        if let Some(progress) = &self.toolchain_progress {
            let stage = progress.stage.as_deref().unwrap_or("Working");
            let progress_text = match (progress.bytes_done, progress.bytes_total) {
                (Some(done), Some(total)) => {
                    format!("{stage} · {} / {}", format_bytes(done), format_bytes(total))
                }
                (Some(done), None) => format!("{stage} · {}", format_bytes(done)),
                _ => stage.to_owned(),
            };
            let mut progress_row = div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().text_sm().child(progress_text));
            if self.toolchain_busy {
                progress_row = progress_row.child(
                    Button::new("settings-toolchain-cancel")
                        .outline()
                        .small()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_toolchain_action(cx))),
                );
            }
            content = content.child(progress_row);
            if let Some(log) = &progress.log {
                content = content.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(log.clone()),
                );
            }
        } else if self.toolchain_busy {
            content = content.child(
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
            );
        }
        if let Some(message) = &self.toolchain_message {
            content = content.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(message.clone()),
            );
        }
        if let Some(error) = &self.toolchain_error {
            content = content.child(form_error(error.clone(), cx));
        }
        content
    }
}

fn install_kind_label(kind: InstallKind) -> &'static str {
    match kind {
        InstallKind::User => "User installation",
        InstallKind::Bundled => "Bundled with application",
        InstallKind::Dev => "Development installation",
        InstallKind::Override => "Environment override",
    }
}

fn profile_labels(install: &ToolchainInstall) -> String {
    install
        .profiles
        .iter()
        .map(|profile| format!("{profile:?}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_bytes(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    format!("{:.1} MiB", bytes as f64 / MIB)
}
