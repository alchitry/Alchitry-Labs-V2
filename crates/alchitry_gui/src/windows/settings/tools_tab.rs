use gpui_kit::{
    base::StyledExt,
    component::{ActiveTheme, checkbox::Checkbox, radio::Radio},
    prelude::FluentBuilder,
    *,
};

use crate::{
    services::settings::{
        ScrollbarStyle, StaleBuildBehavior, ThemeMode, clean_input_path, icecube_license_status,
        icecube_status, user_library_status, vivado_status,
    },
    ui::{form_error, section_description},
};

use super::{SettingsSection, SettingsWindow};

impl SettingsWindow {
    pub(super) fn render_settings_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
                    .when(self.base_settings.au_pt_open_source_build, |form| {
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
                    .when(self.base_settings.cu_open_source_build, |form| {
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
            SettingsSection::StaleBuild => {
                form = form
                    .child(section_description(
                        "Choose what to do when loading a project to a board if its built .bin file is older than the project files.",
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .child(
                                        Radio::new("settings-stale-build-ask")
                                            .label("Ask")
                                            .checked(
                                                self.stale_build_behavior
                                                    == StaleBuildBehavior::Ask,
                                            )
                                            .on_change(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    if *checked {
                                                        this.stale_build_behavior =
                                                            StaleBuildBehavior::Ask;
                                                        cx.notify();
                                                    }
                                                },
                                            )),
                                    )
                                    .child(
                                        div()
                                            .pl_6()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(
                                                "Ask whether to rebuild the project or load the stale file.",
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .child(
                                        Radio::new("settings-stale-build-rebuild")
                                            .label("Rebuild")
                                            .checked(
                                                self.stale_build_behavior
                                                    == StaleBuildBehavior::Rebuild,
                                            )
                                            .on_change(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    if *checked {
                                                        this.stale_build_behavior =
                                                            StaleBuildBehavior::Rebuild;
                                                        cx.notify();
                                                    }
                                                },
                                            )),
                                    )
                                    .child(
                                        div()
                                            .pl_6()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(
                                                "Automatically rebuild the project before loading.",
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .child(
                                        Radio::new("settings-stale-build-skip")
                                            .label("Skip")
                                            .checked(
                                                self.stale_build_behavior
                                                    == StaleBuildBehavior::Skip,
                                            )
                                            .on_change(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    if *checked {
                                                        this.stale_build_behavior =
                                                            StaleBuildBehavior::Skip;
                                                        cx.notify();
                                                    }
                                                },
                                            )),
                                    )
                                    .child(
                                        div()
                                            .pl_6()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child("Load the stale .bin file without rebuilding."),
                                    ),
                            ),
                    );
            }
            SettingsSection::UserLibrary => {
                let path = clean_input_path(&self.user_library_path_input.read(cx).value());
                let (ok, status) = user_library_status(path.as_deref());
                form = form
                    .child(section_description(
                        "Specify a folder containing your own components using the same category structure as the built-in library (either directly or inside a components/ subfolder).",
                        cx,
                    ))
                    .child(self.render_path_setting_row(
                        "User library folder",
                        "settings-user-library-input",
                        &self.user_library_path_input,
                        "settings-user-library-browse",
                        "settings-user-library-clear",
                        ok,
                        status,
                        cx.listener(|this, _, window, cx| {
                            this.browse_folder(
                                "Select User Library Folder",
                                this.user_library_path_input.clone(),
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
            SettingsSection::Theme => {
                form = form
                    .child(section_description(
                        "Choose the application color theme.",
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_4()
                            .child(
                                Radio::new("settings-theme-dark")
                                    .label("Dark")
                                    .checked(self.theme == ThemeMode::Dark)
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        if *checked {
                                            this.theme = ThemeMode::Dark;
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Radio::new("settings-theme-light")
                                    .label("Light")
                                    .checked(self.theme == ThemeMode::Light)
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        if *checked {
                                            this.theme = ThemeMode::Light;
                                            cx.notify();
                                        }
                                    })),
                            ),
                    );
            }
            SettingsSection::Shortcuts => {
                form = form.child(self.render_shortcuts_section(cx));
            }
        }

        if let Some(error) = &self.error {
            form = form.child(form_error(error.clone(), cx));
        }
        form
    }
}
