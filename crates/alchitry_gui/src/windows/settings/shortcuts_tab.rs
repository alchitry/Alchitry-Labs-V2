use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{ActiveTheme, Sizable, kbd::Kbd},
    prelude::FluentBuilder,
    *,
};

use crate::{
    services::settings::KeymapPreset,
    ui::{
        LabsButtonExt, MultiSliderOption, ghost_button, multi_slider, secondary_button,
        section_description, text_input,
    },
    workspace::shortcuts::{
        SHORTCUTS, ShortcutCategory, ShortcutSpec, effective_bindings, effective_keystrokes,
        find_conflicts, is_modified,
    },
};

use super::SettingsWindow;

impl SettingsWindow {
    pub(super) fn render_shortcuts_section(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let os = cx.platform_info().os;
        let query = self
            .shortcut_search_input
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        let conflicts = find_conflicts(self.keymap, &self.shortcuts, os);
        let has_any_modified = SHORTCUTS
            .iter()
            .any(|spec| is_modified(spec, self.keymap, &self.shortcuts, os));

        let settings = cx.weak_entity();
        let preset_slider = multi_slider(
            "settings-shortcuts-preset-slider",
            KeymapPreset::ALL
                .iter()
                .copied()
                .map(|preset| {
                    MultiSliderOption::new(
                        preset,
                        preset.label(),
                        format!("settings-shortcuts-preset-{}", preset.id()),
                    )
                    .tooltip(preset.description())
                })
                .collect(),
            self.keymap,
            window,
            cx,
            move |preset, _window, cx| {
                let _ = settings.update(cx, |this, cx| this.select_keymap_preset(preset, cx));
            },
        );

        let keymap_selector = div()
            .id("settings-shortcuts-keymap-selector")
            .test_support()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted.alpha(0.35))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(div().text_sm().font_semibold().child("Keymap Preset"))
                    .child(
                        div()
                            .id("settings-shortcuts-preset-description")
                            .test_support()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(self.keymap.description()),
                    ),
            )
            .child(div().flex().items_center().child(preset_slider))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("Switch all shortcuts to match a familiar IDE. Selecting a different preset clears custom overrides."),
            );

        let mut content = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(section_description(
                "Customize keyboard shortcuts for workspace and editor commands. Click a shortcut to record a new key combination, press Esc to cancel, or use Clear to unbind.",
                cx,
            ))
            .child(keymap_selector)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .child(
                                text_input(&self.shortcut_search_input)
                                    .id("settings-shortcuts-search"),
                            ),
                    )
                    .child(
                        secondary_button(
                            "settings-shortcuts-reset-all",
                            "Reset all to defaults",
                            cx,
                        )
                        .small()
                        .disabled_flat(!has_any_modified)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reset_all_shortcuts(cx);
                            })),
                    ),
            );

        if let Some(recording_error) = &self.recording_error {
            content = content.child(
                div()
                    .id("settings-shortcut-recording-error")
                    .test_support()
                    .text_sm()
                    .text_color(cx.theme().warning)
                    .child(recording_error.clone()),
            );
        }

        let mut total_matches = 0usize;
        for &category in ShortcutCategory::ALL {
            let matching_specs: Vec<&'static ShortcutSpec> = SHORTCUTS
                .iter()
                .filter(|spec| spec.category == category)
                .filter(|spec| {
                    if query.is_empty() {
                        return true;
                    }
                    if spec.label.to_ascii_lowercase().contains(&query)
                        || spec.category.title().to_ascii_lowercase().contains(&query)
                        || spec.id.to_ascii_lowercase().contains(&query)
                    {
                        return true;
                    }
                    let raw_match = effective_bindings(spec, self.keymap, &self.shortcuts, os)
                        .iter()
                        .any(|binding| binding.to_ascii_lowercase().contains(&query));
                    if raw_match {
                        return true;
                    }
                    effective_keystrokes(spec, self.keymap, &self.shortcuts, os)
                        .iter()
                        .any(|ks| Kbd::format(ks).to_ascii_lowercase().contains(&query))
                })
                .collect();
            if matching_specs.is_empty() {
                continue;
            }
            total_matches += matching_specs.len();

            let mut list = div()
                .flex()
                .flex_col()
                .border_1()
                .border_color(cx.theme().border)
                .rounded(cx.theme().radius)
                .overflow_hidden();

            for (index, spec) in matching_specs.into_iter().enumerate() {
                let recording = self.recording_shortcut == Some(spec.id);
                let modified = is_modified(spec, self.keymap, &self.shortcuts, os);
                let keystrokes = effective_keystrokes(spec, self.keymap, &self.shortcuts, os);
                let has_binding = !keystrokes.is_empty();
                let formatted_label = if recording {
                    "Press shortcut…".to_owned()
                } else if has_binding {
                    keystrokes
                        .iter()
                        .map(Kbd::format)
                        .collect::<Vec<_>>()
                        .join(" / ")
                } else {
                    "Not set".to_owned()
                };

                let mut recorder = div()
                    .id(format!("settings-shortcut-record-{}", spec.id))
                    .test_support()
                    .aria_label(formatted_label.clone())
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .min_w(px(148.))
                    .min_h(px(28.))
                    .px_2()
                    .py_1()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .cursor_pointer()
                    .when(recording, |el| {
                        el.border_color(cx.theme().primary)
                            .bg(cx.theme().primary.alpha(0.2))
                    })
                    .when(!recording, |el| {
                        let primary = cx.theme().primary;
                        el.border_color(cx.theme().border)
                            .bg(cx.theme().background)
                            .hover(move |style| style.border_color(primary))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.toggle_record_shortcut(spec.id, window, cx);
                    }));

                if recording {
                    recorder = recorder.child(
                        div()
                            .text_sm()
                            .font_medium()
                            .text_color(cx.theme().foreground)
                            .child("Press shortcut…"),
                    );
                } else if has_binding {
                    for (stroke_ix, keystroke) in keystrokes.into_iter().enumerate() {
                        if stroke_ix > 0 {
                            recorder = recorder.child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("/"),
                            );
                        }
                        recorder = recorder.child(Kbd::new(keystroke));
                    }
                } else {
                    recorder = recorder.child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child("Not set"),
                    );
                }

                let mut label_col = div().flex_1().min_w_0().flex().flex_col().gap_0p5().child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().text_sm().child(spec.label))
                        .when(modified, |row| {
                            row.child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().primary)
                                    .child("Modified"),
                            )
                        }),
                );

                if let Some(conflicting) = conflicts.get(spec.id) {
                    label_col = label_col.child(
                        div()
                            .id(format!("settings-shortcut-conflict-{}", spec.id))
                            .test_support()
                            .text_sm()
                            .text_color(cx.theme().warning)
                            .child(format!("Conflicts with {}", conflicting.join(", "))),
                    );
                }

                let row = div()
                    .id(format!("settings-shortcut-row-{}", spec.id))
                    .test_support()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .when(index > 0, |row| {
                        row.border_t_1().border_color(cx.theme().border)
                    })
                    .child(label_col)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .child(recorder)
                            .child(
                                ghost_button(
                                    format!("settings-shortcut-clear-{}", spec.id),
                                    "Clear",
                                )
                                .small()
                                .disabled_flat(!has_binding)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.clear_shortcut(spec, cx);
                                    },
                                )),
                            )
                            .child(
                                ghost_button(
                                    format!("settings-shortcut-reset-{}", spec.id),
                                    "Reset",
                                )
                                .small()
                                .disabled_flat(!modified)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.reset_shortcut(spec, cx);
                                    },
                                )),
                            ),
                    );
                list = list.child(row);
            }

            content = content.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(div().text_sm().font_semibold().child(category.title()))
                    .child(list),
            );
        }

        if total_matches == 0 {
            content = content.child(
                div()
                    .id("settings-shortcuts-empty")
                    .test_support()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("No shortcuts match your search."),
            );
        }

        content
    }
}
