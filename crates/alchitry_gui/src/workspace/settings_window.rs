use std::{collections::HashSet, path::Path};

use alchitry_toolchain::InstallKind;
use gpui_kit::{
    base::{Disableable, StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Icon, IconName, Sizable, TitleBar,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        input::{Input, InputState},
        radio::Radio,
        scroll::ScrollableElement,
    },
    prelude::FluentBuilder,
    *,
};
use rfd::AsyncFileDialog;

use crate::settings::{
    ScrollbarStyle, ToolSettings, clean_input_path, icecube_license_status, icecube_status,
    tclsh_status, vivado_status,
};
use crate::toolchain_manager::{
    Component, ToolchainAction, ToolchainEvent, ToolchainInstall, ToolchainManager,
    ToolchainProgress, ToolchainSnapshot,
};

use super::{shell::WorkspaceShell, toolbar::titlebar_close_button};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SettingsSection {
    Vivado,
    IceCube,
    OpenSource,
    Tcl,
    LineWrap,
    Scrollbars,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SettingsGroup {
    Toolchains,
    Editor,
}

pub(crate) struct SettingsWindow {
    shell: WeakEntity<WorkspaceShell>,
    main_window: AnyWindowHandle,
    base_settings: ToolSettings,
    selected_section: SettingsSection,
    collapsed_groups: HashSet<SettingsGroup>,
    vivado_path_input: Entity<InputState>,
    icecube_path_input: Entity<InputState>,
    icecube_license_input: Entity<InputState>,
    tclsh_path_input: Entity<InputState>,
    editor_line_wrap: bool,
    build_log_line_wrap: bool,
    editor_scrollbar: ScrollbarStyle,
    build_log_scrollbar: ScrollbarStyle,
    cu_open_source_build: bool,
    au_pt_open_source_build: bool,
    toolchain_manager: ToolchainManager,
    toolchain_snapshot: ToolchainSnapshot,
    toolchain_busy: bool,
    toolchain_progress: Option<ToolchainProgress>,
    toolchain_message: Option<String>,
    toolchain_error: Option<String>,
    error: Option<String>,
    browse_pending: bool,
}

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
    pub(crate) fn new(
        shell: WeakEntity<WorkspaceShell>,
        main_window: AnyWindowHandle,
        settings: ToolSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let vivado_path_input = path_input(
            settings.vivado_path.as_deref(),
            "Auto-detect or PATH (e.g. /opt/Xilinx/2025.2/Vivado)",
            window,
            cx,
        );
        let icecube_path_input = path_input(
            settings.icecube_path.as_deref(),
            "Auto-detect (e.g. /opt/lattice/iCEcube2.2020.12)",
            window,
            cx,
        );
        let icecube_license_input = path_input(
            settings.icecube_license.as_deref(),
            "Path to license.dat (or LM_LICENSE_FILE)",
            window,
            cx,
        );
        let tclsh_path_input = path_input(
            settings.tclsh_path.as_deref(),
            "tclsh (default from PATH)",
            window,
            cx,
        );
        let toolchain_manager = ToolchainManager::new();
        let toolchain_snapshot = toolchain_manager.snapshot();
        let toolchain_events = toolchain_manager.events();
        let shell_on_release = shell.clone();
        cx.on_release(move |_, cx| {
            let _ = shell_on_release.update(cx, |shell, cx| {
                shell.settings_window = None;
                shell.settings_window_pending = false;
                cx.notify();
            });
            let _ = main_window.update(cx, |_, window, _| window.activate_window());
        })
        .detach();
        let settings_entity = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            while let Ok(event) = toolchain_events.recv().await {
                let _ = settings_entity.update(cx, |settings, cx| {
                    settings.handle_toolchain_event(event, cx);
                });
            }
        })
        .detach();
        Self {
            shell,
            main_window,
            base_settings: settings.clone(),
            selected_section: SettingsSection::Vivado,
            collapsed_groups: HashSet::new(),
            vivado_path_input,
            icecube_path_input,
            icecube_license_input,
            tclsh_path_input,
            editor_line_wrap: settings.editor_line_wrap,
            build_log_line_wrap: settings.build_log_line_wrap,
            editor_scrollbar: settings.editor_scrollbar,
            build_log_scrollbar: settings.build_log_scrollbar,
            cu_open_source_build: settings.cu_open_source_build,
            au_pt_open_source_build: settings.au_pt_open_source_build,
            toolchain_manager,
            toolchain_snapshot,
            toolchain_busy: false,
            toolchain_progress: None,
            toolchain_message: None,
            toolchain_error: None,
            error: None,
            browse_pending: false,
        }
    }

    fn select_section(&mut self, section: SettingsSection, cx: &mut Context<Self>) {
        self.selected_section = section;
        self.error = None;
        cx.notify();
    }

    fn start_toolchain_action(&mut self, action: ToolchainAction, cx: &mut Context<Self>) {
        if self.toolchain_busy {
            return;
        }
        match self.toolchain_manager.start(action) {
            Ok(()) => {
                self.toolchain_busy = true;
                self.toolchain_progress = None;
                self.toolchain_message = None;
                self.toolchain_error = None;
            }
            Err(error) => self.toolchain_error = Some(error),
        }
        cx.notify();
    }

    fn cancel_toolchain_action(&mut self, cx: &mut Context<Self>) {
        if self.toolchain_busy {
            self.toolchain_manager.cancel();
            self.toolchain_message = Some("Cancellation requested…".to_owned());
            cx.notify();
        }
    }

    fn handle_toolchain_event(&mut self, event: ToolchainEvent, cx: &mut Context<Self>) {
        match event {
            ToolchainEvent::Progress(progress) => {
                let mut current = self.toolchain_progress.take().unwrap_or(ToolchainProgress {
                    stage: None,
                    bytes_done: None,
                    bytes_total: None,
                    log: None,
                });
                if progress.stage.is_some() {
                    current.stage = progress.stage;
                }
                if progress.bytes_done.is_some() {
                    current.bytes_done = progress.bytes_done;
                    current.bytes_total = progress.bytes_total;
                }
                if progress.log.is_some() {
                    current.log = progress.log;
                }
                self.toolchain_progress = Some(current);
            }
            ToolchainEvent::Completed { message, snapshot } => {
                self.toolchain_manager.finish_operation();
                self.toolchain_snapshot = snapshot;
                self.toolchain_busy = false;
                self.toolchain_progress = None;
                self.toolchain_message = Some(message);
                self.toolchain_error = None;
            }
            ToolchainEvent::Failed { message, snapshot } => {
                self.toolchain_manager.finish_operation();
                self.toolchain_snapshot = snapshot;
                self.toolchain_busy = false;
                self.toolchain_progress = None;
                self.toolchain_error = Some(message);
            }
        }
        cx.notify();
    }

    fn toggle_group(&mut self, group: SettingsGroup, cx: &mut Context<Self>) {
        if !self.collapsed_groups.remove(&group) {
            self.collapsed_groups.insert(group);
        }
        cx.notify();
    }

    fn clear_field(
        &mut self,
        input: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        input.update(cx, |state, cx| state.set_value("", window, cx));
        self.error = None;
        cx.notify();
    }

    fn browse_folder(
        &mut self,
        title: &'static str,
        target: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.browse(title, target, None, false, window, cx);
    }

    fn browse_file(
        &mut self,
        title: &'static str,
        filter: Option<(&'static str, &'static [&'static str])>,
        target: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.browse(title, target, filter, true, window, cx);
    }

    fn browse(
        &mut self,
        title: &'static str,
        target: Entity<InputState>,
        filter: Option<(&'static str, &'static [&'static str])>,
        pick_file: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.browse_pending {
            return;
        }
        self.browse_pending = true;
        cx.spawn_in(window, async move |this, cx| {
            let path = if pick_file {
                let mut dialog = AsyncFileDialog::new().set_title(title);
                if let Some((label, extensions)) = filter {
                    dialog = dialog.add_filter(label, extensions);
                }
                dialog
                    .pick_file()
                    .await
                    .map(|file| file.path().to_string_lossy().into_owned())
            } else {
                AsyncFileDialog::new()
                    .set_title(title)
                    .pick_folder()
                    .await
                    .map(|folder| folder.path().to_string_lossy().into_owned())
            };
            let _ = this.update_in(cx, |settings, window, cx| {
                settings.browse_pending = false;
                if let Some(path) = path {
                    target.update(cx, |state, cx| state.set_value(path, window, cx));
                    settings.error = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let updated = ToolSettings {
            vivado_path: clean_input_path(&self.vivado_path_input.read(cx).value()),
            icecube_path: clean_input_path(&self.icecube_path_input.read(cx).value()),
            icecube_license: clean_input_path(&self.icecube_license_input.read(cx).value()),
            cu_open_source_build: self.cu_open_source_build,
            au_pt_open_source_build: self.au_pt_open_source_build,
            tclsh_path: clean_input_path(&self.tclsh_path_input.read(cx).value()),
            editor_line_wrap: self.editor_line_wrap,
            build_log_line_wrap: self.build_log_line_wrap,
            editor_scrollbar: self.editor_scrollbar,
            build_log_scrollbar: self.build_log_scrollbar,
            ..self.base_settings.clone()
        };
        let shell = self.shell.clone();
        match self.main_window.update(cx, |_, main_window, cx| {
            shell.update(cx, |shell, cx| {
                shell.apply_settings(updated, main_window, cx)
            })
        }) {
            Ok(Ok(Ok(()))) => window.remove_window(),
            Ok(Ok(Err(error))) => {
                self.error = Some(error);
                cx.notify();
            }
            Ok(Err(error)) | Err(error) => {
                self.error = Some(format!("Could not save settings: {error}"));
                cx.notify();
            }
        }
    }

    fn render_section_row(
        &self,
        section: SettingsSection,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = self.selected_section == section;
        div()
            .id(match section {
                SettingsSection::Vivado => "settings-section-vivado",
                SettingsSection::IceCube => "settings-section-icecube",
                SettingsSection::OpenSource => "settings-section-open-source",
                SettingsSection::Tcl => "settings-section-tcl",
                SettingsSection::LineWrap => "settings-section-line-wrap",
                SettingsSection::Scrollbars => "settings-section-scrollbars",
            })
            .flex()
            .items_center()
            .gap_1p5()
            .w_full()
            .pl(px(22.))
            .pr_2()
            .py_1()
            .rounded_sm()
            .cursor_pointer()
            .when(selected, |this| this.bg(cx.theme().selection.alpha(0.35)))
            .hover(|style| style.bg(cx.theme().muted.alpha(0.5)))
            .text_xs()
            .text_color(if selected {
                cx.theme().foreground
            } else {
                cx.theme().muted_foreground
            })
            .child(Icon::new(IconName::Settings).xsmall())
            .child(div().truncate().child(label))
            .test_support()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select_section(section, cx);
            }))
    }

    fn render_tree_group(
        &self,
        group: SettingsGroup,
        title: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let collapsed = self.collapsed_groups.contains(&group);
        let toggle_group = group;
        let chevron = if collapsed {
            IconName::ChevronRight
        } else {
            IconName::ChevronDown
        };
        div()
            .id(match group {
                SettingsGroup::Toolchains => "settings-group-toolchains",
                SettingsGroup::Editor => "settings-group-editor",
            })
            .flex()
            .items_center()
            .gap_1p5()
            .w_full()
            .pl(px(6.))
            .pr_2()
            .py_1()
            .rounded_sm()
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().muted.alpha(0.5)))
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(Icon::new(chevron).xsmall())
            .child(
                Icon::new(if collapsed {
                    IconName::FolderClosed
                } else {
                    IconName::FolderOpen
                })
                .xsmall(),
            )
            .child(div().truncate().child(title))
            .test_support()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_group(toggle_group, cx);
            }))
    }

    fn render_toolchains_tree(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut tree = div()
            .id("settings-tree")
            .flex()
            .flex_col()
            .gap_0p5()
            .p_2()
            .text_sm()
            .child(self.render_tree_group(SettingsGroup::Toolchains, "Toolchains", cx));
        if !self.collapsed_groups.contains(&SettingsGroup::Toolchains) {
            tree = tree
                .child(self.render_section_row(SettingsSection::Vivado, "Vivado", cx))
                .child(self.render_section_row(SettingsSection::IceCube, "iCEcube2", cx))
                .child(self.render_section_row(
                    SettingsSection::OpenSource,
                    "Open Source Toolchain",
                    cx,
                ))
                .child(self.render_section_row(SettingsSection::Tcl, "Tcl", cx));
        }
        tree = tree.child(self.render_tree_group(SettingsGroup::Editor, "Editor", cx));
        if !self.collapsed_groups.contains(&SettingsGroup::Editor) {
            tree = tree
                .child(self.render_section_row(SettingsSection::LineWrap, "Line Wrapping", cx))
                .child(self.render_section_row(SettingsSection::Scrollbars, "Scroll Bars", cx));
        }
        tree
    }

    fn render_component_card(
        &self,
        card: ComponentCard,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let disabled = self.toolchain_busy;
        let mut buttons = div().flex().flex_wrap().gap_2().child(
            Button::new(format!("settings-toolchain-{}-install", card.id))
                .outline()
                .small()
                .label("Install")
                .disabled(disabled || !card.supported || card.installed)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.start_toolchain_action(ToolchainAction::Install(card.component), cx)
                })),
        );
        buttons = buttons.child(
            Button::new(format!("settings-toolchain-{}-check-updates", card.id))
                .outline()
                .small()
                .label("Check for updates")
                .disabled(disabled || !card.supported)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.start_toolchain_action(ToolchainAction::CheckUpdates(card.component), cx)
                })),
        );
        buttons = buttons.child(
            Button::new(format!("settings-toolchain-{}-update", card.id))
                .outline()
                .small()
                .label("Update")
                .disabled(disabled || !card.supported || !card.update_available)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.start_toolchain_action(ToolchainAction::Update(card.component), cx)
                })),
        );
        if card.component == Component::Base {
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
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius)
            .child(div().text_sm().font_medium().child(card.title))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(card.status),
            )
            .child(buttons)
    }

    fn render_open_source_toolchain(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
            content = content.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(error.clone()),
            );
        }
        content
    }

    fn render_settings_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut form = div()
            .id("settings-form")
            .test_support()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_4()
            .p_6()
            .child(div().text_xl().font_semibold().child(self.section_title()));
        match self.selected_section {
            SettingsSection::Vivado => {
                let path = clean_input_path(&self.vivado_path_input.read(cx).value());
                let (ok, status) = vivado_status(path.as_deref());
                form = form
                    .child(section_description(
                        "Configure the Vivado installation used for Artix-7 boards (Au and Pt). Leave blank to auto-detect or use PATH.",
                        cx,
                    ))
                    .when(self.au_pt_open_source_build, |form| {
                        form.child(section_description(
                            "The open source toolchain is currently selected for Au and Pt builds; the Vivado path is not used by that backend.",
                            cx,
                        ))
                    })
                    .child(self.render_path_setting_row(
                        "Vivado location",
                        "settings-vivado-input",
                        &self.vivado_path_input,
                        "settings-vivado-browse",
                        "settings-vivado-clear",
                        ok,
                        status,
                        cx.listener(|this, _, window, cx| {
                            this.browse_folder(
                                "Select Vivado Installation Folder",
                                this.vivado_path_input.clone(),
                                window,
                                cx,
                            )
                        }),
                        cx,
                    ));
            }
            SettingsSection::IceCube => {
                let path = clean_input_path(&self.icecube_path_input.read(cx).value());
                let (ok, status) = icecube_status(path.as_deref());
                let license = clean_input_path(&self.icecube_license_input.read(cx).value());
                let (license_ok, license_status) = icecube_license_status(license.as_deref());
                form = form
                    .child(section_description(
                        "Configure iCEcube2 for the iCE40 board (Cu), including its license file.",
                        cx,
                    ))
                    .when(self.cu_open_source_build, |form| {
                        form.child(section_description(
                            "The open source toolchain is currently selected for Cu builds; these iCEcube2 paths are not used by that backend.",
                            cx,
                        ))
                    })
                    .child(self.render_path_setting_row(
                        "iCEcube2 location",
                        "settings-icecube-input",
                        &self.icecube_path_input,
                        "settings-icecube-browse",
                        "settings-icecube-clear",
                        ok,
                        status,
                        cx.listener(|this, _, window, cx| {
                            this.browse_folder(
                                "Select iCEcube2 Installation Folder",
                                this.icecube_path_input.clone(),
                                window,
                                cx,
                            )
                        }),
                        cx,
                    ))
                    .child(self.render_path_setting_row(
                        "iCEcube2 license file",
                        "settings-icecube-license-input",
                        &self.icecube_license_input,
                        "settings-icecube-license-browse",
                        "settings-icecube-license-clear",
                        license_ok,
                        license_status,
                        cx.listener(|this, _, window, cx| {
                            this.browse_file(
                                "Select iCEcube2 License File",
                                Some(("License File", &["dat"])),
                                this.icecube_license_input.clone(),
                                window,
                                cx,
                            )
                        }),
                        cx,
                    ));
            }
            SettingsSection::OpenSource => {
                form = form.child(self.render_open_source_toolchain(cx));
            }
            SettingsSection::Tcl => {
                let path = clean_input_path(&self.tclsh_path_input.read(cx).value());
                let (ok, status) = tclsh_status(path.as_deref());
                form = form
                    .child(section_description(
                        "Choose the Tcl interpreter used by the iCEcube2 backend. Leave blank to use tclsh from PATH.",
                        cx,
                    ))
                    .child(self.render_path_setting_row(
                        "Tcl interpreter",
                        "settings-tclsh-input",
                        &self.tclsh_path_input,
                        "settings-tclsh-browse",
                        "settings-tclsh-clear",
                        ok,
                        status,
                        cx.listener(|this, _, window, cx| {
                            this.browse_file(
                                "Select Tcl Interpreter",
                                None,
                                this.tclsh_path_input.clone(),
                                window,
                                cx,
                            )
                        }),
                        cx,
                    ));
            }
            SettingsSection::LineWrap => {
                form = form
                    .child(section_description(
                        "Choose whether long lines wrap inside the editor and build output panel.",
                        cx,
                    ))
                    .child(
                        Checkbox::new("settings-editor-line-wrap")
                            .label("Wrap lines in editor")
                            .checked(self.editor_line_wrap)
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.editor_line_wrap = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        Checkbox::new("settings-build-log-line-wrap")
                            .label("Wrap lines in build output")
                            .checked(self.build_log_line_wrap)
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                this.build_log_line_wrap = *checked;
                                cx.notify();
                            })),
                    );
            }
            SettingsSection::Scrollbars => {
                form = form
                    .child(section_description(
                        "Choose the scroll bar style for the editor and build output.",
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(div().text_sm().font_medium().child("Editor"))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_4()
                                    .child(
                                        Radio::new("settings-editor-scrollbar-minimap")
                                            .label("Minimap")
                                            .checked(
                                                self.editor_scrollbar == ScrollbarStyle::Minimap,
                                            )
                                            .on_change(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    if *checked {
                                                        this.editor_scrollbar =
                                                            ScrollbarStyle::Minimap;
                                                        cx.notify();
                                                    }
                                                },
                                            )),
                                    )
                                    .child(
                                        Radio::new("settings-editor-scrollbar-minimal")
                                            .label("Minimal")
                                            .checked(
                                                self.editor_scrollbar == ScrollbarStyle::Minimal,
                                            )
                                            .on_change(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    if *checked {
                                                        this.editor_scrollbar =
                                                            ScrollbarStyle::Minimal;
                                                        cx.notify();
                                                    }
                                                },
                                            )),
                                    ),
                            )
                            .child(div().text_sm().font_medium().child("Build output"))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_4()
                                    .child(
                                        Radio::new("settings-build-log-scrollbar-minimap")
                                            .label("Minimap")
                                            .checked(
                                                self.build_log_scrollbar == ScrollbarStyle::Minimap,
                                            )
                                            .on_change(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    if *checked {
                                                        this.build_log_scrollbar =
                                                            ScrollbarStyle::Minimap;
                                                        cx.notify();
                                                    }
                                                },
                                            )),
                                    )
                                    .child(
                                        Radio::new("settings-build-log-scrollbar-minimal")
                                            .label("Minimal")
                                            .checked(
                                                self.build_log_scrollbar == ScrollbarStyle::Minimal,
                                            )
                                            .on_change(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    if *checked {
                                                        this.build_log_scrollbar =
                                                            ScrollbarStyle::Minimal;
                                                        cx.notify();
                                                    }
                                                },
                                            )),
                                    ),
                            ),
                    );
            }
        }

        if let Some(error) = &self.error {
            form = form.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(error.clone()),
            );
        }
        form
    }

    fn section_title(&self) -> &'static str {
        match self.selected_section {
            SettingsSection::Vivado => "Vivado",
            SettingsSection::IceCube => "iCEcube2",
            SettingsSection::OpenSource => "Open Source Toolchain",
            SettingsSection::Tcl => "Tcl",
            SettingsSection::LineWrap => "Line Wrapping",
            SettingsSection::Scrollbars => "Scroll Bars",
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_path_setting_row(
        &self,
        label: &'static str,
        input_id: &'static str,
        input_state: &Entity<InputState>,
        browse_id: &'static str,
        clear_id: &'static str,
        status_ok: bool,
        status_text: String,
        on_browse: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let input_for_clear = input_state.clone();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_sm().font_medium().child(label))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(input_state).id(input_id)))
                    .child(
                        Button::new(browse_id)
                            .outline()
                            .small()
                            .label("Browse…")
                            .on_click(on_browse),
                    )
                    .child(
                        Button::new(clear_id)
                            .ghost()
                            .small()
                            .label("Clear")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.clear_field(input_for_clear.clone(), window, cx)
                            })),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(if status_ok {
                        cx.theme().muted_foreground
                    } else {
                        cx.theme().warning
                    })
                    .child(status_text),
            )
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let radii = gpui_kit::component::window_corner_radii(window, cx);
        div()
            .absolute()
            .top(px(0.))
            .right(px(0.))
            .bottom(px(0.))
            .left(px(0.))
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .rounded_tl(radii.top_left)
            .rounded_tr(radii.top_right)
            .rounded_bl(radii.bottom_left)
            .rounded_br(radii.bottom_right)
            .child(
                TitleBar::new()
                    .h_10()
                    .border_b_0()
                    .pl_0()
                    .bg(cx.theme().title_bar)
                    .window_controls(false)
                    .child(div().flex().items_center().flex_1().h_full().child({
                        #[cfg(target_os = "macos")]
                        let title_padding = div().pl(px(80.));
                        #[cfg(not(target_os = "macos"))]
                        let title_padding = div().px_3();
                        title_padding
                            .flex()
                            .items_center()
                            .flex_1()
                            .h_full()
                            .text_sm()
                            .font_medium()
                            .child("Settings")
                    }))
                    .child(
                        div().flex().items_center().justify_end().h_full().child(
                            titlebar_close_button(cx, "close-window")
                                .on_click(|_, window, _| window.remove_window()),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("settings-navigation")
                            .w(px(208.))
                            .flex_shrink_0()
                            .border_r_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().tab_active)
                            .child(self.render_toolchains_tree(cx)),
                    )
                    .child(
                        div()
                            .id("settings-content")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scrollbar()
                                    .child(self.render_settings_form(cx)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .gap_2()
                                    .px_6()
                                    .py_3()
                                    .border_t_1()
                                    .border_color(cx.theme().border)
                                    .child(
                                        Button::new("cancel-settings")
                                            .outline()
                                            .label("Cancel")
                                            .on_click(cx.listener(|_, _, window, _| {
                                                window.remove_window();
                                            })),
                                    )
                                    .child(
                                        Button::new("save-settings")
                                            .primary()
                                            .label("Save")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.save(window, cx)
                                            })),
                                    ),
                            ),
                    ),
            )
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

fn path_input(
    path: Option<&Path>,
    placeholder: &'static str,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> Entity<InputState> {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
    if let Some(path) = path {
        input.update(cx, |state, cx| {
            state.set_value(path.to_string_lossy().into_owned(), window, cx);
        });
    }
    input
}

fn section_description(description: &'static str, cx: &Context<SettingsWindow>) -> AnyElement {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(description)
        .into_any_element()
}
