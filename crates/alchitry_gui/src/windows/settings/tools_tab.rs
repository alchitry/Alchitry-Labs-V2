use std::rc::Rc;

use alchitry_build::BuildTimingStrategy;
use alchitry_project::default_board_bitstream_xdc;
use gpui_kit::{
    base::{StyledExt, TestSupportExt, input::RopeExt as _},
    component::{ActiveTheme, Sizable, input::Editor},
    prelude::FluentBuilder,
    *,
};

use crate::{
    panels::{code_editor_style, code_gutter_style},
    services::settings::{
        FailedTimingLoadBehavior, ScrollbarStyle, StaleBuildBehavior, ThemeMode, clean_input_path,
        icecube_license_status, icecube_status, user_library_status, vivado_status,
    },
    theme::{
        APP_FONT_SIZE, DEFAULT_EDITOR_FONT_SIZE, DEFAULT_UI_SCALE, MAX_EDITOR_FONT_SIZE,
        MAX_UI_SCALE, MIN_EDITOR_FONT_SIZE, MIN_UI_SCALE,
    },
    ui::{
        EditorChrome, LabsButtonExt, LabsCheckbox as Checkbox, LabsSlider as Slider, MultiSlider,
        MultiSliderOption, SmoothScrollEditor, form_error, multi_slider, number_input,
        secondary_button, section_description,
    },
};

use super::{SettingsSection, SettingsWindow};

impl SettingsWindow {
    pub(super) fn render_settings_form(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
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
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .pt_2()
                            .child(
                                Checkbox::new("settings-vivado-always-save-dcp")
                                    .label("Always save Vivado checkpoint (routed.dcp)")
                                    .checked(self.always_save_vivado_checkpoint)
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        this.always_save_vivado_checkpoint = *checked;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .pl_6()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(
                                        "Checkpoints are always saved automatically when timing fails so you can inspect the routed design in Vivado. Enable this to also keep build/routed.dcp after passing builds.",
                                    ),
                            ),
                    );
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
                let settings = cx.weak_entity();
                let stale_description = match self.stale_build_behavior {
                    StaleBuildBehavior::Ask => {
                        "Ask whether to rebuild the project or load the stale file."
                    }
                    StaleBuildBehavior::Rebuild => {
                        "Automatically rebuild the project before loading."
                    }
                    StaleBuildBehavior::Skip => "Load the stale .bin file without rebuilding.",
                };
                let stale_slider = multi_slider(
                    "settings-stale-build-slider",
                    vec![
                        MultiSliderOption::new(
                            StaleBuildBehavior::Ask,
                            "Ask",
                            "settings-stale-build-ask",
                        )
                        .tooltip("Ask whether to rebuild the project or load the stale file."),
                        MultiSliderOption::new(
                            StaleBuildBehavior::Rebuild,
                            "Rebuild",
                            "settings-stale-build-rebuild",
                        )
                        .tooltip("Automatically rebuild the project before loading."),
                        MultiSliderOption::new(
                            StaleBuildBehavior::Skip,
                            "Skip",
                            "settings-stale-build-skip",
                        )
                        .tooltip("Load the stale .bin file without rebuilding."),
                    ],
                    self.stale_build_behavior,
                    window,
                    cx,
                    move |behavior, _window, cx| {
                        let _ = settings.update(cx, |this, cx| {
                            if this.stale_build_behavior != behavior {
                                this.stale_build_behavior = behavior;
                                cx.notify();
                            }
                        });
                    },
                );
                form = form
                    .child(section_description(
                        "Choose what to do when loading a project to a board if its built .bin file is older than the project files.",
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_start()
                            .gap_2()
                            .child(stale_slider)
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(stale_description),
                            ),
                    );
            }
            SettingsSection::Timing => {
                let settings_for_load = cx.weak_entity();
                let load_description = match self.failed_timing_load_behavior {
                    FailedTimingLoadBehavior::Ask => {
                        "Warn that the bitstream may not run reliably on hardware and ask whether to load anyway or inspect timing."
                    }
                    FailedTimingLoadBehavior::Load => {
                        "Load the bitstream without showing a failed-timing warning dialog."
                    }
                    FailedTimingLoadBehavior::Block => {
                        "Prevent loading bitstreams that failed timing and open the Timing Analyzer instead."
                    }
                };
                let load_slider = multi_slider(
                    "settings-failed-timing-slider",
                    vec![
                        MultiSliderOption::new(
                            FailedTimingLoadBehavior::Ask,
                            "Ask (recommended)",
                            "settings-failed-timing-ask",
                        )
                        .tooltip("Warn and ask whether to load anyway or inspect timing."),
                        MultiSliderOption::new(
                            FailedTimingLoadBehavior::Load,
                            "Always Load",
                            "settings-failed-timing-load",
                        )
                        .tooltip(
                            "Load the bitstream without showing a failed-timing warning dialog.",
                        ),
                        MultiSliderOption::new(
                            FailedTimingLoadBehavior::Block,
                            "Block & Inspect Timing",
                            "settings-failed-timing-block",
                        )
                        .tooltip("Prevent loading and open the Timing Analyzer instead."),
                    ],
                    self.failed_timing_load_behavior,
                    window,
                    cx,
                    move |behavior, _window, cx| {
                        let _ = settings_for_load.update(cx, |this, cx| {
                            if this.failed_timing_load_behavior != behavior {
                                this.failed_timing_load_behavior = behavior;
                                cx.notify();
                            }
                        });
                    },
                );

                let settings_for_strategy = cx.weak_entity();
                let strategy_description = match self.build_timing_strategy {
                    BuildTimingStrategy::Default => {
                        "Standard build speed. Vivado runs post-place physical optimization on all builds and post-route optimization automatically on failure."
                    }
                    BuildTimingStrategy::HighEffort => {
                        "Uses aggressive synthesis retiming and placement/routing optimization directives to help close tight timing (longer builds)."
                    }
                };
                let strategy_slider = multi_slider(
                    "settings-timing-strategy-slider",
                    vec![
                        MultiSliderOption::new(
                            BuildTimingStrategy::Default,
                            "Default",
                            "settings-timing-strategy-default",
                        )
                        .tooltip("Standard build speed with automatic post-route optimization on failure."),
                        MultiSliderOption::new(
                            BuildTimingStrategy::HighEffort,
                            "High Effort",
                            "settings-timing-strategy-high-effort",
                        )
                        .tooltip("Aggressive synthesis retiming and place/route directives (longer builds)."),
                    ],
                    self.build_timing_strategy,
                    window,
                    cx,
                    move |strategy, _window, cx| {
                        let _ = settings_for_strategy.update(cx, |this, cx| {
                            if this.build_timing_strategy != strategy {
                                this.build_timing_strategy = strategy;
                                cx.notify();
                            }
                        });
                    },
                );

                form = form
                    .child(section_description(
                        "Configure how Alchitry Labs handles failed timing when loading a bitstream and the default timing-closure effort used during builds.",
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_start()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .child("When loading a bitstream that failed timing"),
                            )
                            .child(load_slider)
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(load_description),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_start()
                            .gap_2()
                            .pt_3()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .child("Default build timing effort"),
                            )
                            .child(strategy_slider)
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(strategy_description),
                            ),
                    );
            }
            SettingsSection::Bitstream => {
                if let Some(state) = &self.project_bitstream {
                    let default_xdc = default_board_bitstream_xdc(state.board);
                    let current_xdc = state.editor.read(cx).value().replace("\r\n", "\n");
                    let is_default =
                        current_xdc.trim_end_matches('\n') == default_xdc.trim_end_matches('\n');
                    let editor_view = SmoothScrollEditor::new(
                        "settings-bitstream-xdc-scroll",
                        &state.smooth_scroll,
                        Editor::new(&state.editor)
                            .gutter_style(code_gutter_style(cx))
                            .aria_label("Vivado Bitstream XDC")
                            .size_full()
                            .bordered(false)
                            .rounded_none()
                            .appearance(false),
                    );
                    let editor_for_bands = state.editor.clone();
                    let editor_chrome =
                        EditorChrome::new(&state.editor, &state.smooth_scroll, editor_view)
                            .editor_style(Rc::new(code_editor_style))
                            .line_bands(Rc::new(move |cx| {
                                let mut bands = Vec::new();
                                if let Some(color) =
                                    cx.theme().highlight_theme.style.editor_active_line
                                {
                                    let state = editor_for_bands.read(cx);
                                    let row = state.text().offset_to_position(state.cursor()).line
                                        as usize;
                                    bands.push((row, color));
                                }
                                bands
                            }));
                    let theme = cx.theme();
                    let editor_bg = theme
                        .highlight_theme
                        .style
                        .editor_background
                        .unwrap_or(theme.background);
                    let mono_font_family = theme.mono_font_family.clone();
                    let mono_font_size = theme.mono_font_size;

                    form = form
                        .child(section_description(
                            "XDC constraints injected into builds. This is local to your project. Invalid settings may cause your project to fail to build or load. Leave it as the default to allow it to change with the board target."
                            ,
                            cx,
                        ))
                        .child(
                            div()
                                .id("settings-bitstream-xdc-editor")
                                .test_support()
                                .w_full()
                                .h(px(280.))
                                .rounded(cx.theme().radius)
                                .border_1()
                                .border_color(cx.theme().border)
                                .bg(editor_bg)
                                .font_family(mono_font_family)
                                .text_size(mono_font_size)
                                .overflow_hidden()
                                .child(editor_chrome),
                        )
                        .child(
                            div().flex().items_center().gap_2().child(
                                secondary_button("settings-bitstream-reset", "Reset to Default", cx)
                                    .small()
                                    .disabled_flat(is_default)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.reset_project_bitstream(window, cx);
                                    })),
                            ),
                        );
                } else {
                    form = form.child(section_description(
                        "Open a Xilinx Artix-7 project (Alchitry Au or Pt) to edit project-level Vivado bitstream XDC constraints.",
                        cx,
                    ));
                }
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
            SettingsSection::Formatting => {
                let settings_for_indent = cx.weak_entity();
                let sv_indent_slider = multi_slider(
                    "settings-sv-indent-slider",
                    vec![
                        MultiSliderOption::new(2_usize, "2 Spaces", "settings-sv-indent-2"),
                        MultiSliderOption::new(4_usize, "4 Spaces", "settings-sv-indent-4"),
                    ],
                    if self.sv_indent_spaces == 4 { 4 } else { 2 },
                    window,
                    cx,
                    move |spaces, _window, cx| {
                        let _ = settings_for_indent.update(cx, |this, cx| {
                            if this.sv_indent_spaces != spaces {
                                this.sv_indent_spaces = spaces;
                                cx.notify();
                            }
                        });
                    },
                );
                form = form
                    .child(section_description(
                        "Configure code formatting options for HDL editors.",
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_start()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_medium()
                                    .child("SystemVerilog indentation"),
                            )
                            .child(sv_indent_slider),
                    );
            }
            SettingsSection::Scrollbars => {
                let settings_for_editor = cx.weak_entity();
                let editor_scrollbar_slider = multi_slider(
                    "settings-editor-scrollbar-slider",
                    vec![
                        MultiSliderOption::new(
                            ScrollbarStyle::Minimap,
                            "Minimap",
                            "settings-editor-scrollbar-minimap",
                        ),
                        MultiSliderOption::new(
                            ScrollbarStyle::Minimal,
                            "Minimal",
                            "settings-editor-scrollbar-minimal",
                        ),
                    ],
                    self.editor_scrollbar,
                    window,
                    cx,
                    move |style, _window, cx| {
                        let _ = settings_for_editor.update(cx, |this, cx| {
                            if this.editor_scrollbar != style {
                                this.editor_scrollbar = style;
                                cx.notify();
                            }
                        });
                    },
                );
                let settings_for_log = cx.weak_entity();
                let log_scrollbar_slider = multi_slider(
                    "settings-build-log-scrollbar-slider",
                    vec![
                        MultiSliderOption::new(
                            ScrollbarStyle::Minimap,
                            "Minimap",
                            "settings-build-log-scrollbar-minimap",
                        ),
                        MultiSliderOption::new(
                            ScrollbarStyle::Minimal,
                            "Minimal",
                            "settings-build-log-scrollbar-minimal",
                        ),
                    ],
                    self.build_log_scrollbar,
                    window,
                    cx,
                    move |style, _window, cx| {
                        let _ = settings_for_log.update(cx, |this, cx| {
                            if this.build_log_scrollbar != style {
                                this.build_log_scrollbar = style;
                                cx.notify();
                            }
                        });
                    },
                );
                form = form
                    .child(section_description(
                        "Choose the scroll bar style for the editor and build output.",
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_start()
                            .gap_2()
                            .child(div().text_sm().font_medium().child("Editor"))
                            .child(editor_scrollbar_slider)
                            .child(div().pt_1().text_sm().font_medium().child("Build output"))
                            .child(log_scrollbar_slider),
                    );
            }
            SettingsSection::EditorTextSize => {
                let is_default = (self.editor_font_size - DEFAULT_EDITOR_FONT_SIZE).abs() < 0.01;
                let preview_size = px(self.editor_font_size * self.ui_scale);
                let mono_font_family = cx.theme().mono_font_family.clone();
                let presets = [12_u32, 16, 20, 24, 28];
                let selected_preset = presets
                    .into_iter()
                    .find(|&size| (self.editor_font_size - size as f32).abs() < 0.05);
                let settings_for_presets = cx.weak_entity();
                let preset_slider = MultiSlider::new_optional(
                    "settings-editor-font-size-presets-slider",
                    presets
                        .into_iter()
                        .map(|size| {
                            MultiSliderOption::new(
                                size,
                                format!("{size} px"),
                                ("settings-editor-font-size-preset", size as usize),
                            )
                        })
                        .collect(),
                    selected_preset,
                    move |size, window, cx| {
                        let _ = settings_for_presets.update(cx, |this, cx| {
                            this.set_editor_font_size(size as f32, true, true, window, cx);
                        });
                    },
                )
                .render(window, cx);
                form = form
                    .child(section_description(
                        "Set the base font size used in the code editor. The effective size also scales with UI Scale.",
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .id("settings-editor-font-size-slider")
                                    .test_support()
                                    .flex_1()
                                    .child(
                                        Slider::new(&self.editor_font_size_slider)
                                            .horizontal()
                                            .accessibility_label("Editor text size"),
                                    ),
                            )
                            .child(
                                div()
                                    .id("settings-editor-font-size-input")
                                    .test_support()
                                    .w(rems(9.5))
                                    .flex_none()
                                    .child(
                                        number_input(&self.editor_font_size_input)
                                            .suffix("px")
                                            .accessibility_label("Editor text size in pixels"),
                                    ),
                            )
                            .child(
                                secondary_button("settings-editor-font-size-reset", "Reset", cx)
                                    .small()
                                    .disabled_flat(is_default)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.reset_editor_font_size(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!(
                                        "Range: {}–{} px (default {} px)",
                                        MIN_EDITOR_FONT_SIZE.round() as u32,
                                        MAX_EDITOR_FONT_SIZE.round() as u32,
                                        DEFAULT_EDITOR_FONT_SIZE.round() as u32,
                                    )),
                            )
                            .child(preset_slider),
                    )
                    .child(
                        div()
                            .id("settings-editor-font-size-preview")
                            .test_support()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .p_3()
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().muted)
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Preview"),
                            )
                            .child(
                                div()
                                    .font_family(mono_font_family)
                                    .text_size(preview_size)
                                    .child("module blinker (input clk, output led) {\n    dff counter[25] (.clk(clk))\n}"),
                            ),
                    );
            }
            SettingsSection::Theme => {
                let settings = cx.weak_entity();
                let theme_slider = multi_slider(
                    "settings-theme-slider",
                    vec![
                        MultiSliderOption::new(ThemeMode::Dark, "Dark", "settings-theme-dark"),
                        MultiSliderOption::new(ThemeMode::Light, "Light", "settings-theme-light"),
                    ],
                    self.theme,
                    window,
                    cx,
                    move |mode, _window, cx| {
                        let _ = settings.update(cx, |this, cx| {
                            if this.theme != mode {
                                this.theme = mode;
                                cx.notify();
                            }
                        });
                    },
                );
                form = form
                    .child(section_description(
                        "Choose the application color theme.",
                        cx,
                    ))
                    .child(div().flex().items_center().child(theme_slider));
            }
            SettingsSection::UiOptions => {
                form = form
                    .child(section_description(
                        "Configure optional user interface indicators and display options.",
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                Checkbox::new("settings-show-fps")
                                    .label("Show frame rate (FPS) indicator")
                                    .checked(self.show_fps)
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        this.show_fps = *checked;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .pl_6()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(
                                        "Displays the live rendering frame rate in the right corner of the status bar.",
                                    ),
                            ),
                    );
            }
            SettingsSection::UiScale => {
                let scale_percent = (self.ui_scale * 100.0).round() as u32;
                let is_default = (self.ui_scale - DEFAULT_UI_SCALE).abs() < 0.001;
                let preview_ui_size = px(APP_FONT_SIZE * self.ui_scale);
                let preview_editor_size = px(self.editor_font_size * self.ui_scale);
                let mono_font_family = cx.theme().mono_font_family.clone();
                let presets = [75_u32, 100, 125, 150];
                let selected_preset = presets
                    .into_iter()
                    .find(|&percent| scale_percent == percent);
                let settings_for_presets = cx.weak_entity();
                let preset_slider = MultiSlider::new_optional(
                    "settings-ui-scale-presets-slider",
                    presets
                        .into_iter()
                        .map(|percent| {
                            MultiSliderOption::new(
                                percent,
                                format!("{percent}%"),
                                ("settings-ui-scale-preset", percent as usize),
                            )
                        })
                        .collect(),
                    selected_preset,
                    move |percent, window, cx| {
                        let _ = settings_for_presets.update(cx, |this, cx| {
                            this.set_ui_scale_percent(percent as f32, true, true, window, cx);
                        });
                    },
                )
                .render(window, cx);
                form = form
                    .child(section_description(
                        "Scale the entire user interface, including menus, panels, dialogs, and editor text.",
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .id("settings-ui-scale-slider")
                                    .test_support()
                                    .flex_1()
                                    .child(
                                        Slider::new(&self.ui_scale_slider)
                                            .horizontal()
                                            .accessibility_label("UI scale"),
                                    ),
                            )
                            .child(
                                div()
                                    .id("settings-ui-scale-input")
                                    .test_support()
                                    .w(rems(9.5))
                                    .flex_none()
                                    .child(
                                        number_input(&self.ui_scale_input)
                                            .suffix("%")
                                            .accessibility_label("UI scale percentage"),
                                    ),
                            )
                            .child(
                                secondary_button("settings-ui-scale-reset", "Reset", cx)
                                    .small()
                                    .disabled_flat(is_default)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.reset_ui_scale(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!(
                                        "Range: {}%–{}% (default {}%)",
                                        (MIN_UI_SCALE * 100.0).round() as u32,
                                        (MAX_UI_SCALE * 100.0).round() as u32,
                                        (DEFAULT_UI_SCALE * 100.0).round() as u32,
                                    )),
                            )
                            .child(preset_slider),
                    )
                    .child(
                        div()
                            .id("settings-ui-scale-preview")
                            .test_support()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .p_3()
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().muted)
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("Preview ({scale_percent}%)")),
                            )
                            .child(
                                div()
                                    .text_size(preview_ui_size)
                                    .child("Alchitry Labs interface text"),
                            )
                            .child(
                                div()
                                    .font_family(mono_font_family)
                                    .text_size(preview_editor_size)
                                    .text_color(cx.theme().muted_foreground)
                                    .child("sig led[8] = 8hAA"),
                            ),
                    );
            }
            SettingsSection::Shortcuts => {
                form = form.child(self.render_shortcuts_section(window, cx));
            }
            SettingsSection::Telemetry => {
                form = form
                    .child(section_description(
                        "Control whether Alchitry Labs sends anonymous usage data and crash reports.",
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                Checkbox::new("settings-send-analytics")
                                    .label("Send anonymous usage analytics")
                                    .checked(self.send_analytics.unwrap_or(false))
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        this.send_analytics = Some(*checked);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .pl_6()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(
                                        "Helps us understand which boards, toolchains, and features are used. Data is held privately by Aptabase and is never shared or sold to third parties.",
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                Checkbox::new("settings-send-crash-reports")
                                    .label("Send crash reports")
                                    .checked(self.send_crash_reports.unwrap_or(false))
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        this.send_crash_reports = Some(*checked);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .pl_6()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(
                                        "Automatically sends panic backtraces and error diagnostics to Sentry to help us diagnose and fix bugs.",
                                    ),
                            ),
                    );
            }
        }

        if let Some(error) = &self.error {
            form = form.child(form_error(error.clone(), cx));
        }
        form
    }
}
