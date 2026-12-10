use gpui_kit::{
    base::StyledExt,
    component::{
        Icon, IconName, Sizable, TitleBar,
        button::{Button, ButtonVariants},
        menu::DropdownMenu,
    },
    *,
};

use super::{
    SplitOrientation,
    actions::{
        DarkTheme, FormatDocument, LightTheme, NewAcfFile, NewLucidFile, NewProject,
        NewPythonTestbench, NewSystemVerilogFile, OpenProject, OpenSettings, SaveFiles,
        SaveProjectCopy,
    },
    shell::WorkspaceShell,
};

impl WorkspaceShell {
    pub(super) fn render_titlebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        TitleBar::new()
            .on_close_window(cx.listener(|this, _, window, cx| {
                if this.request_close(window, cx) {
                    window.remove_window();
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .flex_1()
                    .child(
                        Button::new("application-menu")
                            .ghost()
                            .small()
                            .icon(Icon::default().path("alchitry/icons/menu.svg"))
                            .dropdown_menu(|menu, _, _| {
                                menu.menu("New Project", Box::new(NewProject))
                                    .menu("Open Project", Box::new(OpenProject))
                                    .menu("Save Files", Box::new(SaveFiles))
                                    .menu("Save Project As", Box::new(SaveProjectCopy))
                                    .separator()
                                    .menu("New Lucid File", Box::new(NewLucidFile))
                                    .menu("New SystemVerilog File", Box::new(NewSystemVerilogFile))
                                    .menu("New ACF File", Box::new(NewAcfFile))
                                    .menu("New Python Testbench", Box::new(NewPythonTestbench))
                                    .separator()
                                    .menu("Format Document", Box::new(FormatDocument))
                                    .separator()
                                    .menu("Settings…", Box::new(OpenSettings))
                                    .menu("Dark Theme", Box::new(DarkTheme))
                                    .menu("Light Theme", Box::new(LightTheme))
                            }),
                    )
                    .child(svg().path("alchitry/icons/alchitry_icon.svg").size(px(20.)))
                    .child(div().text_sm().font_semibold().child("Alchitry Labs"))
                    .child(div().flex_1())
                    .child(
                        Button::new("save-files")
                            .ghost()
                            .small()
                            .icon(Icon::default().path("alchitry/icons/save.svg"))
                            .label("Save")
                            .on_click(cx.listener(|this, _, _, cx| this.save_all(cx))),
                    )
                    .child(
                        Button::new("build-project")
                            .ghost()
                            .small()
                            .icon(Icon::default().path("alchitry/icons/build.svg"))
                            .label("Build")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.start_build(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("run-simulation")
                            .ghost()
                            .small()
                            .icon(Icon::default().path("alchitry/icons/simulate.svg"))
                            .label("Run")
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.start_simulation(window, cx)
                                }),
                            ),
                    )
                    .child(
                        Button::new("cancel-job")
                            .ghost()
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_job(cx))),
                    )
                    .child(
                        Button::new("split-horizontal")
                            .ghost()
                            .small()
                            .label("Split ↔")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.split_editor(SplitOrientation::Horizontal, window, cx)
                            })),
                    )
                    .child(
                        Button::new("split-vertical")
                            .ghost()
                            .small()
                            .label("Split ↕")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.split_editor(SplitOrientation::Vertical, window, cx)
                            })),
                    )
                    .child(
                        Button::new("close-split")
                            .ghost()
                            .small()
                            .label("× Split")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_editor_split(window, cx)
                            })),
                    )
                    .child(
                        Button::new("open-project")
                            .ghost()
                            .small()
                            .icon(Icon::default().path("alchitry/icons/open.svg"))
                            .label("Open")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_project(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("new-project")
                            .ghost()
                            .small()
                            .icon(Icon::default().path("alchitry/icons/add.svg"))
                            .label("New")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.begin_create_project(window, cx)
                            })),
                    )
                    .child(
                        Button::new("open-settings")
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::Settings))
                            .label("Settings")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_settings(window, cx)),
                            ),
                    ),
            )
    }
}
