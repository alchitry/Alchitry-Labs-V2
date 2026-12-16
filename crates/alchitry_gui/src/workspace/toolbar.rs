use gpui_kit::{
    App,
    component::{
        ActiveTheme, Icon, IconName, Sizable, TitleBar,
        button::{Button, ButtonCustomVariant, ButtonRounded, ButtonVariants},
        menu::DropdownMenu,
    },
    px, *,
};

use super::{
    actions::{
        DarkTheme, EraseFlash, FormatDocument, LightTheme, LoadToFlash, LoadToRam, NewAcfFile,
        NewLucidFile, NewProject, NewPythonTestbench, NewSystemVerilogFile, OpenProject,
        OpenSettings, SaveFiles, SaveProjectCopy,
    },
    shell::WorkspaceShell,
};
use crate::svg_image::svg_image;

/// A toolbar button that fills the toolbar's height with a 1:1 aspect ratio
/// and shows only an icon. The given text is displayed as a tooltip on hover,
/// and the button gets a darker background with square corners while hovered.
fn toolbar_icon_button(
    cx: &App,
    id: impl Into<ElementId>,
    icon_path: &'static str,
    tooltip: impl Into<SharedString>,
) -> Button {
    // The accent-tinted hover is more noticeable than the ghost variant's
    // semi-transparent fill, and the button keeps a 1:1 aspect at the
    // title bar's `h_12` height.
    let accent = cx.theme().primary;
    let hover = accent.opacity(if cx.theme().mode.is_dark() { 0.7 } else { 0.9 });
    Button::new(id)
        .custom(ButtonCustomVariant::new(cx).hover(hover))
        .rounded(ButtonRounded::None)
        .size(px(48.))
        .icon(Icon::default().path(icon_path))
        .tooltip(tooltip)
}

impl WorkspaceShell {
    pub(super) fn render_titlebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        TitleBar::new()
            .h_12()
            .border_b_0()
            .bg(cx.theme().title_bar)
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
                    .h_full()
                    .child(
                        div()
                            .id("alchitry-logo")
                            .h_full()
                            .aspect_square()
                            .flex_shrink_0()
                            .test_support()
                            .child(
                                svg_image(
                                    include_bytes!("../../assets/icons/alchitry_icon.svg")
                                        .as_slice(),
                                )
                                .size_full(),
                            ),
                    )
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
                                    .menu("Load to RAM", Box::new(LoadToRam))
                                    .menu("Load to Flash", Box::new(LoadToFlash))
                                    .menu("Erase Flash", Box::new(EraseFlash))
                                    .separator()
                                    .menu("Settings…", Box::new(OpenSettings))
                                    .menu("Dark Theme", Box::new(DarkTheme))
                                    .menu("Light Theme", Box::new(LightTheme))
                            }),
                    )
                    .child(div().text_sm().child("Alchitry Labs"))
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
                        Button::new("load-project")
                            .ghost()
                            .small()
                            .icon(Icon::default().path("alchitry/icons/build.svg"))
                            .label("Load")
                            .dropdown_menu(|menu, _, _| {
                                menu.menu("Load to RAM", Box::new(LoadToRam))
                                    .menu("Load to Flash", Box::new(LoadToFlash))
                                    .menu("Erase Flash", Box::new(EraseFlash))
                            }),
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
                    )
                    .child(
                        toolbar_icon_button(
                            cx,
                            "minimize-window",
                            "alchitry/icons/minimize.svg",
                            "Minimize",
                        )
                        .on_click(|_, window, _| window.minimize_window()),
                    )
                    .child(
                        toolbar_icon_button(
                            cx,
                            "maximize-window",
                            "alchitry/icons/maximize.svg",
                            "Maximize",
                        )
                        .on_click(|_, window, _| window.zoom_window()),
                    ),
            )
    }
}
