//! Alchitry Labs V2 palettes and embedded assets.
//!
//! Colors and resources are based on Alchitry-Labs-V2; see assets/README.md.
use std::{borrow::Cow, cell::Cell, sync::Arc};

use gpui_kit::{
    App, AssetSource, FontWeight, Global, HighlightStyle, Hsla, SharedString,
    component::{Colorize, Theme, ThemeMode},
    px, rgb,
};

const APP_FONT_FAMILY: &str = "Ubuntu";
pub(crate) const APP_FONT_SIZE: f32 = 18.;
const EDITOR_FONT_FAMILY: &str = "Ubuntu Mono";
pub(crate) const DEFAULT_EDITOR_FONT_SIZE: f32 = 20.;
pub(crate) const MIN_EDITOR_FONT_SIZE: f32 = 8.;
pub(crate) const MAX_EDITOR_FONT_SIZE: f32 = 48.;
pub(crate) const DEFAULT_UI_SCALE: f32 = 1.0;
pub(crate) const MIN_UI_SCALE: f32 = 0.5;
pub(crate) const MAX_UI_SCALE: f32 = 2.0;

pub(crate) fn clamp_ui_scale(scale: f32) -> f32 {
    if scale.is_finite() {
        scale.clamp(MIN_UI_SCALE, MAX_UI_SCALE)
    } else {
        DEFAULT_UI_SCALE
    }
}

pub(crate) fn clamp_editor_font_size(size: f32) -> f32 {
    if size.is_finite() {
        size.clamp(MIN_EDITOR_FONT_SIZE, MAX_EDITOR_FONT_SIZE)
    } else {
        DEFAULT_EDITOR_FONT_SIZE
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SyntaxPalette {
    pub keyword: u32,
    pub annotation: u32,
    pub declaration: u32,
    pub module: u32,
    pub string: u32,
    pub number: u32,
    pub real: u32,
    pub comment: u32,
    pub type_name: u32,
    pub function: u32,
    pub constant: u32,
    pub namespace: u32,
    pub operator: u32,
    pub punctuation: u32,
}

impl Default for SyntaxPalette {
    fn default() -> Self {
        Self {
            keyword: 0x0abfbf,
            annotation: 0x33a87b,
            declaration: 0x0a8dbf,
            module: 0xfaac1f,
            string: 0x77bf0a,
            number: 0xa269dc,
            real: 0xb262cb,
            comment: 0x969696,
            type_name: 0xfaac1f,
            function: 0x1bddaf,
            constant: 0xd45ada,
            namespace: 0xda5a8c,
            operator: 0xed4343,
            punctuation: 0x787878,
        }
    }
}
impl SyntaxPalette {
    pub(crate) fn light() -> Self {
        Self {
            keyword: 0x007b83,
            annotation: 0x2a7d5c,
            declaration: 0x0b63a8,
            module: 0xa85d08,
            string: 0x3f7d0a,
            number: 0x733db8,
            real: 0x8a38a8,
            comment: 0x6e7681,
            type_name: 0xa85d08,
            function: 0x0a7e63,
            constant: 0x9e2fa8,
            namespace: 0xb82d63,
            operator: 0xc92a2a,
            punctuation: 0x5c616b,
        }
    }

    pub(crate) fn style(&self, kind: &str) -> HighlightStyle {
        let color = match kind {
            "keyword" | "default_keyword" | "signed" => self.keyword,
            "annotation" => self.annotation,
            "declaration" => self.declaration,
            "module" => self.module,
            "string" => self.string,
            "number" => self.number,
            "real" => self.real,
            "comment" => self.comment,
            "type" => self.type_name,
            "function" => self.function,
            "constant" => self.constant,
            "namespace" => self.namespace,
            "operator" => self.operator,
            "punctuation" => self.punctuation,
            _ => return HighlightStyle::default(),
        };
        HighlightStyle {
            color: Some(rgb(color).into()),
            font_weight: matches!(kind, "keyword" | "module").then_some(FontWeight::BOLD),
            ..HighlightStyle::default()
        }
    }
}

thread_local! {
    // GPUI's editor and theme are accessed on the UI thread.
    static SYNTAX: Cell<SyntaxPalette> = Cell::new(SyntaxPalette::default());
}

pub(crate) fn current_syntax_palette() -> SyntaxPalette {
    SYNTAX.with(Cell::get)
}

pub(crate) fn syntax_style(kind: &str) -> HighlightStyle {
    SYNTAX.with(|palette| palette.get().style(kind))
}

/// A theme can be copied and modified before applying it at runtime.
#[derive(Clone, Debug)]
pub(crate) struct LabsTheme {
    pub mode: ThemeMode,
    pub ui_scale: f32,
    pub editor_font_size: f32,
    pub background: u32,
    pub foreground: u32,
    pub surface: u32,
    pub surface_variant: u32,
    pub sash: u32,
    pub title_bar: u32,
    pub muted_foreground: u32,
    pub line_number: u32,
    pub accent: u32,
    pub selection: u32,
    pub syntax: SyntaxPalette,
}

impl LabsTheme {
    pub(crate) fn from_settings(settings: &crate::services::settings::ToolSettings) -> Self {
        let mut theme = match settings.theme {
            crate::services::settings::ThemeMode::Dark => Self::dark(),
            crate::services::settings::ThemeMode::Light => Self::light(),
        };
        theme.ui_scale = settings.ui_scale;
        theme.editor_font_size = settings.editor_font_size;
        theme
    }

    pub(crate) fn dark() -> Self {
        Self {
            mode: ThemeMode::Dark,
            ui_scale: DEFAULT_UI_SCALE,
            editor_font_size: DEFAULT_EDITOR_FONT_SIZE,
            background: 0x282828,
            foreground: 0xffffff,
            surface: 0x282828,
            surface_variant: 0x333333,
            sash: 0x424242,
            title_bar: 0x232323,
            muted_foreground: 0xa1a1a1,
            line_number: 0x6b6b6b,
            accent: 0xb98416,
            selection: 0x6c5600,
            syntax: SyntaxPalette::default(),
        }
    }

    pub(crate) fn light() -> Self {
        Self {
            mode: ThemeMode::Light,
            ui_scale: DEFAULT_UI_SCALE,
            editor_font_size: DEFAULT_EDITOR_FONT_SIZE,
            background: 0xffffff,
            foreground: 0x1e2024,
            surface: 0xffffff,
            surface_variant: 0xf0f1f4,
            sash: 0xd4d6db,
            title_bar: 0xededf0,
            muted_foreground: 0x5c616b,
            line_number: 0x868c96,
            accent: 0xeb9c0f,
            selection: 0xfde2a8,
            syntax: SyntaxPalette::light(),
        }
    }

    /// Call after `gpui_kit::init`; use this again to switch palettes.
    pub(crate) fn apply(&self, cx: &mut App) {
        let ui_scale = clamp_ui_scale(self.ui_scale);
        let editor_font_size = clamp_editor_font_size(self.editor_font_size);
        SYNTAX.with(|palette| palette.set(self.syntax));
        Theme::change(self.mode, None, cx);
        Theme::update(cx, |theme| {
            theme.font_family = SharedString::from(APP_FONT_FAMILY);
            theme.font_size = px(APP_FONT_SIZE * ui_scale);
            theme.mono_font_family = SharedString::from(EDITOR_FONT_FAMILY);
            theme.mono_font_size = px(editor_font_size * ui_scale);
            let is_dark = self.mode.is_dark();
            let accent: Hsla = rgb(self.accent).into();
            let background: Hsla = rgb(self.background).into();
            let foreground: Hsla = rgb(self.foreground).into();
            let surface_variant: Hsla = rgb(self.surface_variant).into();
            let popover = if is_dark { surface_variant } else { background };
            let muted_foreground: Hsla = rgb(self.muted_foreground).into();
            let sash: Hsla = rgb(self.sash).into();
            let primary_foreground = foreground;
            let colors = &mut theme.colors;
            colors.background = background;
            colors.foreground = foreground;
            colors.caret = foreground;
            colors.list = rgb(self.surface).into();
            colors.list_hover = surface_variant;
            colors.table_hover = surface_variant;
            colors.popover = popover;
            colors.popover_foreground = foreground;
            colors.accent = popover.mix(foreground, if is_dark { 0.12 } else { 0.09 });
            colors.accent_foreground = foreground;
            colors.input = sash;
            colors.sidebar = background;
            colors.sidebar_foreground = foreground;
            colors.sidebar_border = sash;
            colors.tab = background;
            colors.tab_bar = background;
            colors.tab_active = background;
            colors.tab_foreground = muted_foreground;
            colors.tab_active_foreground = foreground;
            colors.title_bar = rgb(self.title_bar).into();
            colors.title_bar_border = sash;
            colors.status_bar = rgb(self.title_bar).into();
            colors.status_bar_border = sash;
            colors.border = sash;
            colors.list_active_border = sash;
            colors.table_active_border = sash;
            colors.table_row_border = sash;
            colors.window_border = gpui_kit::transparent_black();
            colors.muted = surface_variant;
            colors.muted_foreground = muted_foreground;
            colors.switch = sash;
            colors.switch_thumb = if is_dark {
                muted_foreground
            } else {
                background
            };
            let secondary_bg: Hsla = if is_dark {
                rgb(0x363636).into()
            } else {
                rgb(0xf7f8fa).into()
            };
            let secondary_hover: Hsla = if is_dark {
                rgb(0x404040).into()
            } else {
                rgb(0xffffff).into()
            };
            let secondary_active: Hsla = if is_dark {
                rgb(0x2c2c2c).into()
            } else {
                rgb(0xe8eaef).into()
            };
            colors.secondary = secondary_bg;
            colors.secondary_hover = secondary_hover;
            colors.secondary_active = secondary_active;
            colors.secondary_foreground = foreground;
            colors.button = secondary_bg;
            colors.button_hover = secondary_hover;
            colors.button_active = secondary_active;
            colors.button_foreground = foreground;
            colors.button_secondary = secondary_bg;
            colors.button_secondary_hover = secondary_hover;
            colors.button_secondary_active = secondary_active;
            colors.button_secondary_foreground = foreground;
            colors.primary = accent;
            colors.primary_foreground = primary_foreground;
            // Primary buttons (e.g. "Save" in dialogs) use the Alchitry accent.
            colors.button_primary = accent;
            colors.button_primary_hover = if is_dark {
                accent.lighten(0.12)
            } else {
                accent.darken(0.08)
            };
            colors.button_primary_active = if is_dark {
                accent.darken(0.15)
            } else {
                accent.darken(0.16)
            };
            colors.button_primary_foreground = primary_foreground;
            colors.ring = accent;
            colors.slider_bar = accent;
            colors.slider_thumb = rgb(0xffffff).into();
            colors.drag_border = accent;
            colors.drop_target = accent.alpha(if is_dark { 0.25 } else { 0.22 });
            colors.selection = rgb(self.selection).into();
            if is_dark {
                colors.progress_bar = rgb(0xe19a1a).into();
                colors.success = rgb(0x1bc91b).into();
                colors.warning = rgb(0xcbcb18).into();
                colors.danger = rgb(0xce1111).into();
                colors.info = rgb(0x29a2cc).into();
            } else {
                colors.progress_bar = accent;
                colors.success = rgb(0x15803d).into();
                colors.warning = rgb(0xb45309).into();
                colors.danger = rgb(0xc81e1e).into();
                colors.info = rgb(0x0369a1).into();
            }
            let danger_foreground: Hsla = rgb(0xffffff).into();
            colors.danger_foreground = danger_foreground;
            colors.button_danger = colors.danger;
            colors.button_danger_hover = if is_dark {
                colors.danger.lighten(0.10)
            } else {
                colors.danger.darken(0.08)
            };
            colors.button_danger_active = if is_dark {
                colors.danger.darken(0.15)
            } else {
                colors.danger.darken(0.16)
            };
            colors.button_danger_foreground = danger_foreground;
            colors.red = colors.danger;
            colors.yellow = colors.warning;

            let mut highlight_theme = (*theme.highlight_theme).clone();
            highlight_theme.appearance = self.mode;
            highlight_theme.style.editor_background = Some(background);
            highlight_theme.style.editor_gutter_background = Some(background);
            highlight_theme.style.editor_foreground = Some(foreground);
            highlight_theme.style.editor_active_line = Some(if is_dark {
                rgb(0xffffff).alpha(0.04).into()
            } else {
                rgb(0x000000).alpha(0.035).into()
            });
            highlight_theme.style.editor_line_number = Some(rgb(self.line_number).into());
            highlight_theme.style.editor_active_line_number = Some(muted_foreground);
            theme.highlight_theme = Arc::new(highlight_theme);
        });
        install_code_block_highlighter(cx);
        if !cx.has_global::<TextViewHighlighterObserver>() {
            cx.set_global(TextViewHighlighterObserver);
            cx.observe_global::<gpui_kit::base::Theme>(|cx| {
                install_code_block_highlighter(cx);
            })
            .detach();
        }
        cx.defer(|cx| {
            install_code_block_highlighter(cx);
            cx.refresh_windows();
        });
    }
}

struct TextViewHighlighterObserver;

impl Global for TextViewHighlighterObserver {}

fn install_code_block_highlighter(cx: &mut App) {
    gpui_kit::base::text::TextViewDefaults::global(cx)
        .with_code_block_highlighter(|block| {
            let Some(language) = block.lang() else {
                return Vec::new();
            };
            crate::language::highlight_code_block(language.as_ref(), block.code().as_ref())
        })
        .install(cx);
}

// Generated by build.rs: embeds every file under `assets/` and rebuilds
// automatically when files are added or removed.
include!(concat!(env!("OUT_DIR"), "/assets.rs"));

/// Looks up an embedded asset slice by its `alchitry/`-prefixed path.
pub(crate) fn embedded_asset_bytes(path: &str) -> Option<&'static [u8]> {
    ASSETS
        .iter()
        .find(|(name, _)| *name == path)
        .map(|(_, bytes)| *bytes)
}

/// Combines Labs resources with GPUI Kit's existing component icons.
pub(crate) struct LabsAssets;

impl AssetSource for LabsAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = ASSETS.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        if path.starts_with("alchitry/") {
            return Ok(None);
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut result = gpui_kit::assets::Assets.list(path)?;
        result.extend(
            ASSETS
                .iter()
                .filter(|(name, _)| name.starts_with(path))
                .map(|(name, _)| (*name).into()),
        );
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labs_palette_is_customizable() {
        let mut theme = LabsTheme::dark();
        assert_eq!(
            theme.syntax.style("module").color,
            Some(rgb(0xfaac1f).into())
        );
        assert_eq!(
            theme.syntax.style("keyword").font_weight,
            Some(FontWeight::BOLD)
        );
        assert_eq!(theme.syntax.style("default_keyword").font_weight, None);
        theme.syntax.keyword = 0x123456;
        assert_eq!(
            theme.syntax.style("keyword").color,
            Some(rgb(0x123456).into())
        );
        assert_eq!(theme.syntax.style("unknown"), HighlightStyle::default());
    }

    #[test]
    fn light_theme_syntax_and_hierarchy_meet_legibility_targets() {
        fn luminance(hex: u32) -> f64 {
            let channel = |shift: u32| {
                let value = f64::from((hex >> shift) & 0xff) / 255.0;
                if value <= 0.03928 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
        }
        fn contrast(a: u32, b: u32) -> f64 {
            let (l1, l2) = (luminance(a), luminance(b));
            (l1.max(l2) + 0.05) / (l1.min(l2) + 0.05)
        }

        let light = LabsTheme::light();
        assert!(contrast(light.foreground, light.background) >= 12.0);
        assert!(contrast(light.muted_foreground, light.background) >= 4.5);
        assert!(contrast(light.muted_foreground, light.title_bar) >= 4.5);
        assert!(luminance(light.muted_foreground) > luminance(light.foreground));
        assert!(contrast(light.accent, light.foreground) >= 7.0);

        let syntax = light.syntax;
        for color in [
            syntax.keyword,
            syntax.annotation,
            syntax.declaration,
            syntax.module,
            syntax.string,
            syntax.number,
            syntax.real,
            syntax.comment,
            syntax.type_name,
            syntax.function,
            syntax.constant,
            syntax.namespace,
            syntax.operator,
            syntax.punctuation,
        ] {
            assert!(
                contrast(color, light.background) >= 4.5,
                "light syntax color #{color:06x} has insufficient contrast on #{:06x}",
                light.background
            );
        }
    }

    #[test]
    fn assets_are_namespaced_and_preserve_kit_icons() {
        let assets = LabsAssets;
        let paths = assets.list("alchitry/icons/").unwrap();
        assert!(
            paths
                .iter()
                .any(|path| path.as_ref() == "alchitry/icons/alchitry_icon.svg")
        );
        assert!(
            assets
                .load("alchitry/icons/alchitry_icon.svg")
                .unwrap()
                .unwrap()
                .starts_with(b"<")
        );
        assert!(
            paths
                .iter()
                .any(|path| path.as_ref() == "alchitry/icons/regex.svg")
        );
        assert!(
            assets
                .load("alchitry/icons/regex.svg")
                .unwrap()
                .unwrap()
                .starts_with(b"<")
        );
        assert!(
            paths
                .iter()
                .any(|path| path.as_ref() == "alchitry/icons/pin_planner.svg")
        );
        assert!(
            assets
                .load("alchitry/icons/pin_planner.svg")
                .unwrap()
                .unwrap()
                .starts_with(b"<")
        );
        assert!(assets.load("alchitry/icons/missing.svg").unwrap().is_none());
        let built_in = gpui_kit::assets::Assets.list("icons/").unwrap();
        assert!(!built_in.is_empty());
        assert!(assets.load(built_in[0].as_ref()).unwrap().is_some());
    }

    #[gpui_kit::test]
    fn slider_bar_uses_labs_accent_color(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::component::ActiveTheme;

        cx.update(|cx| {
            gpui_kit::init(cx);
            let dark = LabsTheme::dark();
            dark.apply(cx);
            let dark_accent: Hsla = rgb(dark.accent).into();
            assert_eq!(cx.theme().slider_bar, dark_accent);
            assert_eq!(cx.theme().tokens.slider_bar.color, dark_accent);

            let light = LabsTheme::light();
            light.apply(cx);
            let light_accent: Hsla = rgb(light.accent).into();
            assert_eq!(cx.theme().slider_bar, light_accent);
            assert_eq!(cx.theme().tokens.slider_bar.color, light_accent);
        });
    }

    #[gpui_kit::test]
    fn dark_and_light_themes_unify_panel_backgrounds_and_keep_interactive_tokens_distinct(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::component::ActiveTheme;

        cx.update(|cx| {
            gpui_kit::init(cx);
            for labs_theme in [LabsTheme::dark(), LabsTheme::light()] {
                labs_theme.apply(cx);
                let colors = &cx.theme().colors;
                let bg: Hsla = rgb(labs_theme.background).into();
                let accent: Hsla = rgb(labs_theme.accent).into();

                assert_eq!(colors.background, bg);
                assert_eq!(colors.sidebar, bg);
                assert_eq!(colors.tab, bg);
                assert_eq!(colors.tab_bar, bg);
                assert_eq!(colors.tab_active, bg);
                assert_eq!(cx.theme().highlight_theme.style.editor_background, Some(bg));
                assert_eq!(
                    cx.theme().highlight_theme.style.editor_gutter_background,
                    Some(bg)
                );

                assert_eq!(colors.primary, accent);
                assert_eq!(colors.drag_border, accent);
                assert_ne!(colors.accent, colors.popover);
                assert_ne!(colors.list_hover, bg);
                assert_ne!(colors.drop_target, bg);
                assert!(colors.drop_target.a > 0.0 && colors.drop_target.a < 1.0);
                assert_ne!(colors.button_primary_hover, colors.button_primary);
                assert_ne!(colors.button_primary_active, colors.button_primary);
            }
        });
    }
}
