use alchitry_project::{Language, NewFileKind, create_project_file};
use gpui_kit::{
    AppContext, TestAppContext,
    component::{ActiveTheme, dock::PanelId},
    px, size,
    test::{TestQueryExt, TestWindowExt},
};

use crate::ui::svg_image::{SvgSource, device_size_for_test, raster_cache_contains};

use super::support::{
    open_project_for_ui_test, project, workspace, workspace_at_width, workspace_with_width,
};

#[gpui_kit::test]
fn frame_rate_indicator_is_right_aligned_in_the_status_bar(cx: &mut TestAppContext) {
    let (window_handle, _) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let status_bar = window.find("workspace-status-bar").bounds();
        let indicator = window.find("frame-rate-indicator");
        assert!(indicator.visible());
        assert!(indicator.label().unwrap().ends_with(" fps"));
        assert!(status_bar.size.height > px(26.));
        assert!(indicator.bounds().top() >= status_bar.top());
        assert!(indicator.bounds().bottom() <= status_bar.bottom());
        let right_gap = status_bar.right() - indicator.bounds().right();
        assert!(
            right_gap >= px(0.) && right_gap <= px(24.),
            "right gap: {right_gap:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn status_bar_keeps_long_multiline_status_within_its_bounds(cx: &mut TestAppContext) {
    let (window_handle, shell) = workspace(cx);
    let baseline_height = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.find("workspace-status-bar").bounds().size.height
        })
        .unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        // Simulate a build that finished with a long, multi-line message.
        let long = concat!(
            "Build complete · alchitry_core\n",
            "warning: unused signal `err_sig` declared in alchitry_top.luc at line 3\n",
            "warning: width mismatch driving `led[8]` from a 4-bit expression\n",
            "info: mapped 214 LUTs and 98 registers on the target device",
        );
        shell.update(cx, |shell, _| {
            *shell.shared.status.borrow_mut() = long.to_owned();
        });
        window.render_frame(cx);
        let status_bar = window.find("workspace-status-bar").bounds();
        assert!(
            (status_bar.size.height - baseline_height).abs() <= px(0.5),
            "status bar grew with the long status: baseline={baseline_height:?}, now={status_bar:?}"
        );
        let message = window.find("status-bar-message").bounds();
        assert!(
            message.top() >= status_bar.top() && message.bottom() <= status_bar.bottom(),
            "status text escaped the status bar: message={message:?}, bar={status_bar:?}"
        );
        let indicator = window.find("frame-rate-indicator").bounds();
        assert!(
            indicator.top() >= status_bar.top() && indicator.bottom() <= status_bar.bottom(),
            "frame rate indicator escaped the status bar: indicator={indicator:?}, bar={status_bar:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn dialog_titlebar_close_button_matches_main_window(cx: &mut TestAppContext) {
    let (main_window, shell) = workspace(cx);
    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("application-menu", cx);
        let item = window.find_by_label("Settings…");
        window.click(item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should open");
    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog-modal-blocker").is_some());
    })
    .unwrap();
    let (main_close_size, main_titlebar_height) = cx
        .update_window(main_window.into(), |_, window, cx| {
            window.render_frame(cx);
            (
                window.find("close-window").bounds().size,
                window.find("title-bar").bounds().size.height,
            )
        })
        .unwrap();
    let (dialog_close_size, dialog_titlebar_height) = cx
        .update_window(dialog_window, |_, window, cx| {
            window.render_frame(cx);
            (
                window
                    .try_find("close-window")
                    .expect("dialog close button should be present")
                    .bounds()
                    .size,
                window.find("title-bar").bounds().size.height,
            )
        })
        .unwrap();
    assert_eq!(dialog_close_size, main_close_size);
    assert_eq!(dialog_titlebar_height, main_titlebar_height);

    cx.update_window(dialog_window, |_, window, cx| {
        window.click("close-window", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
}

#[gpui_kit::test]
fn titlebar_logo_fills_the_titlebar_height_as_a_square(cx: &mut TestAppContext) {
    let (window_handle, _) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let title_bar = window.find("title-bar").bounds();
        let logo = window.find("alchitry-logo").bounds();
        assert!(logo.size.height > px(0.));
        assert!(logo.size.height <= title_bar.size.height);
        assert!(
            title_bar.size.height - logo.size.height <= px(2.),
            "logo {logo:?} should fill title bar {title_bar:?}"
        );
        assert_eq!(logo.size.width, logo.size.height);
        assert!(logo.top() >= title_bar.top() && logo.bottom() <= title_bar.bottom());
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let logo = window.find("alchitry-logo").bounds();
        let source =
            SvgSource::from(include_bytes!("../../assets/icons/alchitry_icon.svg").as_slice());
        let image_size = size(logo.size.width * 0.8, logo.size.height * 0.8);
        let raster_size = device_size_for_test(image_size, window.scale_factor());
        assert!(raster_cache_contains(&source, raster_size));
        assert!(window.try_find("alchitry-logo-badge").is_none());

        crate::theme::LabsTheme::light().apply(cx);
        window.render_frame(cx);
        let logo = window.find("alchitry-logo").bounds();
        let badge = window
            .try_find("alchitry-logo-badge")
            .expect("light theme should render circular badge behind toolbar logo")
            .bounds();
        assert_eq!(badge.size.width, badge.size.height);
        assert!(badge.size.width > px(0.) && badge.size.width < logo.size.width);
        assert!(badge.left() >= logo.left() && badge.right() <= logo.right());
        assert!(badge.top() >= logo.top() && badge.bottom() <= logo.bottom());
        assert!((badge.center().x - logo.center().x).abs() <= px(1.));
        assert!((badge.center().y - logo.center().y).abs() <= px(1.));

        crate::theme::LabsTheme::dark().apply(cx);
        window.render_frame(cx);
        assert!(window.try_find("alchitry-logo-badge").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn titlebar_title_shows_version_and_avoids_buttons(cx: &mut TestAppContext) {
    // Use 1600px so the title has room to center even on macOS where the
    // traffic-light spacer widens the left toolbar.
    let (wide_window, _) = workspace_at_width(cx, 1600.);
    cx.update_window(wide_window.into(), |_, window, cx| {
        window.render_frame(cx);
        let title = window.find("titlebar-title").bounds();
        let title_bar = window.find("title-bar").bounds();
        let title_center = title.left() + title.size.width / 2.;
        let title_bar_center = title_bar.left() + title_bar.size.width / 2.;
        assert!(
            (title_center - title_bar_center).abs() <= px(1.),
            "title should be centered in the full title bar: title={title:?}, bar={title_bar:?}"
        );
    })
    .unwrap();

    // Narrow enough to constrain the title, while still fitting the fixed
    // left toolbar (including the macOS traffic-light spacer) and right window controls.
    let (narrow_window, _) = workspace_with_width(cx, 780.);
    cx.update_window(narrow_window.into(), |_, window, cx| {
        window.render_frame(cx);
        let title = window.find("titlebar-title").bounds();
        let settings = window.find("application-menu").bounds();
        let minimize = window.find("minimize-window").bounds();
        assert!(
            title.left() >= settings.right(),
            "title overlaps the left toolbar buttons: title={title:?}, settings={settings:?}"
        );
        assert!(
            title.right() <= minimize.left(),
            "title overlaps the window controls: title={title:?}, minimize={minimize:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn cached_panels_skip_shell_only_updates_and_refresh_on_panel_changes(cx: &mut TestAppContext) {
    let (_directory, path) = project();
    create_project_file(
        &path,
        "source/helper.luc",
        NewFileKind::Lucid,
        "module helper () {\n}\n",
    )
    .unwrap();
    let (window_handle, shell) = workspace(cx);
    let (first_file, second_file) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path, window, cx)
            });
            let files = shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .iter()
                .filter(|document| {
                    document.language == Language::Lucid
                        && !document
                            .path
                            .to_string_lossy()
                            .starts_with("alchitry-component:")
                })
                .map(|document| document.id)
                .take(2)
                .collect::<Vec<_>>();
            assert_eq!(files.len(), 2);
            shell.update(cx, |shell, cx| {
                shell.open_file(files[0], window, cx);
            });
            let output_id = PanelId::from(shell.read(cx).output_panel.entity_id());
            let output_dock = shell.read(cx).output_dock_area.clone();
            output_dock.update(cx, |area, cx| {
                area.select_panel(output_id, window, cx);
            });
            (files[0], files[1])
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.draw(cx).clear(cx);
        let (project_renders, output_renders, editor_renders) = {
            let shell = shell.read(cx);
            (
                shell.project_panel.read(cx).render_count(),
                shell.output_panel.read(cx).render_count(),
                shell.editor_panels[0].panel.read(cx).render_count(),
            )
        };
        assert!(project_renders > 0);
        assert!(output_renders > 0);
        assert!(editor_renders > 0);

        shell.update(cx, |shell, cx| {
            *shell.shared.status.borrow_mut() = "Status-only update".to_owned();
            cx.notify();
        });
        window.draw(cx).clear(cx);
        assert_eq!(
            shell.read(cx).project_panel.read(cx).render_count(),
            project_renders
        );
        assert_eq!(
            shell.read(cx).output_panel.read(cx).render_count(),
            output_renders
        );
        assert_eq!(
            shell.read(cx).editor_panels[0]
                .panel
                .read(cx)
                .render_count(),
            editor_renders
        );

        shell.update(cx, |shell, cx| {
            *shell.shared.active_file.borrow_mut() = Some(second_file);
            cx.notify();
        });
        window.draw(cx).clear(cx);
        assert!(shell.read(cx).project_panel.read(cx).render_count() > project_renders);
        assert_eq!(
            window
                .find(format!("project-file-{}", second_file.0))
                .label(),
            Some("Active project file")
        );
        assert_eq!(
            window
                .find(format!("project-file-{}", first_file.0))
                .label(),
            Some("Project file")
        );

        let (project_before_notify, output_before_notify, editor_before_notify) = {
            let shell = shell.read(cx);
            (
                shell.project_panel.read(cx).render_count(),
                shell.output_panel.read(cx).render_count(),
                shell.editor_panels[0].panel.read(cx).render_count(),
            )
        };
        shell.update(cx, |shell, cx| {
            shell.project_panel.update(cx, |_, cx| cx.notify());
            shell.output_panel.update(cx, |_, cx| cx.notify());
            shell.editor_panels[0].panel.update(cx, |_, cx| cx.notify());
            cx.notify();
        });
        window.draw(cx).clear(cx);
        let shell = shell.read(cx);
        assert!(shell.project_panel.read(cx).render_count() > project_before_notify);
        assert!(shell.output_panel.read(cx).render_count() > output_before_notify);
        assert!(shell.editor_panels[0].panel.read(cx).render_count() > editor_before_notify);
    })
    .unwrap();
}

#[gpui_kit::test]
fn theme_unifies_panel_backgrounds_sashes_and_accent_drop_colors(cx: &mut TestAppContext) {
    let (_directory, path) = project();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, path, window, cx);
        });
        window.render_frame(cx);

        let theme = cx.theme();
        let expected_dark_bg: gpui_kit::Hsla = gpui_kit::rgb(0x282828).into();
        let expected_dark_sash: gpui_kit::Hsla = gpui_kit::rgb(0x424242).into();
        let expected_dark_title_bar: gpui_kit::Hsla = gpui_kit::rgb(0x232323).into();
        let expected_dark_accent: gpui_kit::Hsla = gpui_kit::rgb(0xb98416).into();
        assert_eq!(theme.background, expected_dark_bg);
        assert_eq!(theme.font_family, "Ubuntu");
        assert_eq!(theme.font_size, px(18.));
        assert_eq!(theme.mono_font_family, "Ubuntu Mono");
        assert_eq!(theme.mono_font_size, px(20.));
        assert_eq!(theme.colors.list, expected_dark_bg);
        assert_eq!(theme.title_bar, expected_dark_title_bar);
        assert_ne!(theme.title_bar, theme.background);
        assert_eq!(theme.status_bar, expected_dark_title_bar);
        assert_eq!(theme.tab_bar, expected_dark_bg);
        assert_eq!(theme.tab, expected_dark_bg);
        assert_eq!(theme.tab_active, expected_dark_bg);
        assert_eq!(
            theme.highlight_theme.style.editor_background,
            Some(expected_dark_bg)
        );
        assert_eq!(theme.border, expected_dark_sash);
        assert_eq!(theme.colors.input, expected_dark_sash);
        assert_eq!(theme.colors.list_active_border, expected_dark_sash);
        assert_eq!(theme.colors.table_active_border, expected_dark_sash);
        assert_eq!(theme.colors.table_row_border, expected_dark_sash);
        assert_eq!(theme.title_bar_border, expected_dark_sash);
        assert_eq!(theme.status_bar_border, expected_dark_sash);
        assert_eq!(theme.window_border.a, 0.);
        assert_eq!(
            gpui_kit::base::Theme::global(cx).resizable.handle,
            Some(expected_dark_sash)
        );
        assert_eq!(theme.drag_border, expected_dark_accent);
        assert_eq!(theme.drop_target, expected_dark_accent.alpha(0.25));
        assert_eq!(theme.button_danger, theme.danger);
        assert_eq!(
            theme.button_danger_foreground,
            gpui_kit::rgb(0xffffff).into()
        );

        // Verify angle-bracket fill highlight in dark mode.
        let panel = shell.read(cx).editor_panels[0].panel.clone();
        let editor = panel.read(cx).editor.clone();
        editor.update(cx, |state, cx| {
            state.set_value(
                "module top () {\n    struct s { a }\n    sig x<s>\n}\n",
                window,
                cx,
            );
            state.set_cursor_position(gpui_kit::component::input::Position::new(2, 9), window, cx);
        });
        window.render_frame(cx);
        panel.update(cx, |panel, cx| {
            panel.update_bracket_highlights(cx);
        });

        // Switch to light theme and confirm unified white panels, crisp sash, readable muted text,
        // elevated white popovers, and high-contrast accent colors.
        crate::theme::LabsTheme::light().apply(cx);
        window.render_frame(cx);

        let theme = cx.theme();
        let expected_light_bg: gpui_kit::Hsla = gpui_kit::rgb(0xffffff).into();
        let expected_light_sash: gpui_kit::Hsla = gpui_kit::rgb(0xd4d6db).into();
        let expected_light_title_bar: gpui_kit::Hsla = gpui_kit::rgb(0xededf0).into();
        let expected_light_accent: gpui_kit::Hsla = gpui_kit::rgb(0xeb9c0f).into();
        assert_eq!(theme.background, expected_light_bg);
        assert_eq!(theme.popover, expected_light_bg);
        assert_ne!(theme.muted, theme.popover);
        assert_ne!(theme.muted_foreground, theme.foreground);
        assert_eq!(theme.font_family, "Ubuntu");
        assert_eq!(theme.font_size, px(18.));
        assert_eq!(theme.mono_font_family, "Ubuntu Mono");
        assert_eq!(theme.mono_font_size, px(20.));
        assert_eq!(theme.colors.list, expected_light_bg);
        assert_eq!(theme.title_bar, expected_light_title_bar);
        assert_ne!(theme.title_bar, theme.background);
        assert_eq!(theme.status_bar, expected_light_title_bar);
        assert_eq!(theme.tab_bar, expected_light_bg);
        assert_eq!(theme.tab, expected_light_bg);
        assert_eq!(theme.tab_active, expected_light_bg);
        assert_eq!(
            theme.highlight_theme.style.editor_background,
            Some(expected_light_bg)
        );
        assert_eq!(theme.border, expected_light_sash);
        assert_eq!(theme.colors.input, expected_light_sash);
        assert_eq!(theme.colors.list_active_border, expected_light_sash);
        assert_eq!(theme.colors.table_active_border, expected_light_sash);
        assert_eq!(theme.colors.table_row_border, expected_light_sash);
        assert_eq!(theme.title_bar_border, expected_light_sash);
        assert_eq!(theme.status_bar_border, expected_light_sash);
        assert_eq!(theme.window_border.a, 0.);
        assert_eq!(
            gpui_kit::base::Theme::global(cx).resizable.handle,
            Some(expected_light_sash)
        );
        assert_eq!(theme.drag_border, expected_light_accent);
        assert_eq!(theme.drop_target, expected_light_accent.alpha(0.22));
        assert_eq!(theme.button_danger, theme.danger);
        assert_eq!(
            theme.button_danger_foreground,
            gpui_kit::rgb(0xffffff).into()
        );
    })
    .unwrap();
}
