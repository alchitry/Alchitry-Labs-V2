//! Alchitry Labs V2 palettes and embedded assets.
//!
//! Colors and resources are based on Alchitry-Labs-V2; see assets/README.md.
use std::{borrow::Cow, cell::Cell};

use gpui_kit::{
    App, AssetSource, FontWeight, HighlightStyle, SharedString,
    component::{Theme, ThemeMode},
    rgb,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SyntaxPalette {
    pub keyword: u32,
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
    pub(crate) fn style(&self, kind: &str) -> HighlightStyle {
        let color = match kind {
            "keyword" | "default_keyword" | "signed" => self.keyword,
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

pub(crate) fn syntax_style(kind: &str) -> HighlightStyle {
    SYNTAX.with(|palette| palette.get().style(kind))
}

/// A theme can be copied and modified before applying it at runtime.
#[derive(Clone, Debug)]
pub(crate) struct LabsTheme {
    pub mode: ThemeMode,
    pub background: u32,
    pub foreground: u32,
    pub surface: u32,
    pub surface_variant: u32,
    pub muted_foreground: u32,
    pub accent: u32,
    pub selection: u32,
    pub syntax: SyntaxPalette,
}

impl LabsTheme {
    pub(crate) fn dark() -> Self {
        Self {
            mode: ThemeMode::Dark,
            background: 0x424242,
            foreground: 0xffffff,
            surface: 0x282828,
            surface_variant: 0x333333,
            muted_foreground: 0xa1a1a1,
            accent: 0xb98416,
            selection: 0x6c5600,
            syntax: SyntaxPalette::default(),
        }
    }

    pub(crate) fn light() -> Self {
        Self {
            mode: ThemeMode::Light,
            background: 0xcccccc,
            foreground: 0x000000,
            surface: 0xffffff,
            surface_variant: 0xf3f3f3,
            muted_foreground: 0x101010,
            accent: 0xfaac1f,
            selection: 0xffd68f,
            syntax: SyntaxPalette::default(),
        }
    }

    /// Call after `gpui_kit::init`; use this again to switch palettes.
    pub(crate) fn apply(&self, cx: &mut App) {
        SYNTAX.with(|palette| palette.set(self.syntax));
        Theme::change(self.mode, None, cx);
        Theme::update(cx, |theme| {
            let colors = &mut theme.colors;
            colors.background = rgb(self.background).into();
            colors.foreground = rgb(self.foreground).into();
            colors.list = rgb(self.surface).into();
            colors.popover = rgb(self.surface).into();
            colors.popover_foreground = rgb(self.foreground).into();
            colors.sidebar = rgb(self.surface_variant).into();
            colors.sidebar_foreground = rgb(self.foreground).into();
            colors.tab = rgb(self.surface_variant).into();
            colors.tab_bar = rgb(self.background).into();
            colors.tab_active = rgb(self.surface).into();
            colors.tab_active_foreground = rgb(self.foreground).into();
            colors.title_bar = rgb(self.background).into();
            colors.status_bar = rgb(self.background).into();
            colors.muted = rgb(self.surface_variant).into();
            colors.muted_foreground = rgb(self.muted_foreground).into();
            colors.primary = rgb(self.accent).into();
            colors.ring = rgb(self.accent).into();
            colors.selection = rgb(self.selection).into();
            colors.progress_bar = rgb(0xe19a1a).into();
            colors.success = rgb(0x1bc91b).into();
            colors.warning = rgb(0xcbcb18).into();
            colors.danger = rgb(0xce1111).into();
            colors.red = colors.danger;
            colors.yellow = colors.warning;
            colors.info = rgb(0x29a2cc).into();
        });
        gpui_kit::base::text::TextViewDefaults::global(cx)
            .with_code_block_highlighter(|block| {
                let Some(language) = block.lang() else {
                    return Vec::new();
                };
                super::highlight_code_block(language.as_ref(), block.code().as_ref())
            })
            .install(cx);
    }
}

const ASSETS: &[(&str, &[u8])] = &[
    (
        "alchitry/icons/alchitry_icon.svg",
        include_bytes!("../assets/icons/alchitry_icon.svg"),
    ),
    (
        "alchitry/icons/alchitry_icon_black.svg",
        include_bytes!("../assets/icons/alchitry_icon_black.svg"),
    ),
    (
        "alchitry/icons/add.svg",
        include_bytes!("../assets/icons/add.svg"),
    ),
    (
        "alchitry/icons/build.svg",
        include_bytes!("../assets/icons/build.svg"),
    ),
    (
        "alchitry/icons/close.svg",
        include_bytes!("../assets/icons/close.svg"),
    ),
    (
        "alchitry/icons/maximize.svg",
        include_bytes!("../assets/icons/maximize.svg"),
    ),
    (
        "alchitry/icons/menu.svg",
        include_bytes!("../assets/icons/menu.svg"),
    ),
    (
        "alchitry/icons/minimize.svg",
        include_bytes!("../assets/icons/minimize.svg"),
    ),
    (
        "alchitry/icons/open.svg",
        include_bytes!("../assets/icons/open.svg"),
    ),
    (
        "alchitry/icons/save.svg",
        include_bytes!("../assets/icons/save.svg"),
    ),
    (
        "alchitry/icons/simulate.svg",
        include_bytes!("../assets/icons/simulate.svg"),
    ),
];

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
        assert!(assets.load("alchitry/icons/missing.svg").unwrap().is_none());
        let built_in = gpui_kit::assets::Assets.list("icons/").unwrap();
        assert!(!built_in.is_empty());
        assert!(assets.load(built_in[0].as_ref()).unwrap().is_some());
    }
}
