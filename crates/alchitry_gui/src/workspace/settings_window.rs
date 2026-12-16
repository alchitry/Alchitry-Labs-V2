use std::{collections::HashSet, path::Path};

use gpui_kit::{
    base::{StyledExt, TestSupportExt},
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

use super::{shell::WorkspaceShell, toolbar::titlebar_close_button};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SettingsSection {
    Vivado,
    IceCube,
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
    error: Option<String>,
    browse_pending: bool,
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
            error: None,
            browse_pending: false,
        }
    }

    fn select_section(&mut self, section: SettingsSection, cx: &mut Context<Self>) {
        self.selected_section = section;
        self.error = None;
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
