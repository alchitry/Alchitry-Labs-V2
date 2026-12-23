use std::collections::HashMap;

use alchitry_diagnostics::FileId;
use alchitry_project::{OutlineItem, OutlineKind, extract_file_outline};
use gpui_kit::{App, Context, Hsla, component::ActiveTheme};

use crate::{services::document::DocumentModel, theme::syntax_style, ui::TreeItem};

use super::ProjectPanel;

pub(super) struct OutlineCache {
    file: FileId,
    revision: u64,
    items: Vec<OutlineItem>,
}

impl OutlineCache {
    pub(super) fn get_or_update<'a>(
        cache: &'a mut Option<Self>,
        document: &DocumentModel,
    ) -> &'a [OutlineItem] {
        let needs_rebuild = cache
            .as_ref()
            .is_none_or(|entry| entry.file != document.id || entry.revision != document.revision);
        if needs_rebuild {
            let items = extract_file_outline(document.language, &document.path, &document.text);
            *cache = Some(Self {
                file: document.id,
                revision: document.revision,
                items,
            });
        }
        cache
            .as_ref()
            .map(|entry| entry.items.as_slice())
            .unwrap_or(&[])
    }
}

pub(super) fn outline_kind_badge(kind: OutlineKind, cx: &App) -> (&'static str, Hsla) {
    let fg = cx.theme().foreground;
    let muted = cx.theme().muted_foreground;
    let color = |syntax: &str, fallback: Hsla| syntax_style(syntax).color.unwrap_or(fallback);
    match kind {
        OutlineKind::Module => ("M", color("module", cx.theme().primary)),
        OutlineKind::Global => ("G", color("namespace", cx.theme().primary)),
        OutlineKind::Interface => ("IF", color("type", cx.theme().primary)),
        OutlineKind::Package => ("PKG", color("namespace", cx.theme().info)),
        OutlineKind::Parameter => ("PRM", color("constant", fg)),
        OutlineKind::Localparam => ("LP", color("constant", fg)),
        OutlineKind::PortInput => ("IN", color("keyword", cx.theme().info)),
        OutlineKind::PortOutput => ("OUT", color("function", cx.theme().success)),
        OutlineKind::PortInOut => ("IO", color("module", cx.theme().warning)),
        OutlineKind::Port => ("P", color("keyword", cx.theme().info)),
        OutlineKind::Const => ("C", color("constant", fg)),
        OutlineKind::Signal => ("SIG", color("declaration", cx.theme().info)),
        OutlineKind::Dff => ("DFF", color("number", fg)),
        OutlineKind::Fsm => ("FSM", color("module", cx.theme().primary)),
        OutlineKind::State => ("ST", color("constant", fg)),
        OutlineKind::Struct => ("STR", color("type", cx.theme().primary)),
        OutlineKind::Field => ("FLD", color("declaration", fg)),
        OutlineKind::Instance => ("I", color("module", cx.theme().primary)),
        OutlineKind::Always => ("ALW", color("keyword", cx.theme().info)),
        OutlineKind::Function => ("fn", color("function", cx.theme().success)),
        OutlineKind::Task => ("tsk", color("function", cx.theme().success)),
        OutlineKind::Class => ("CLS", color("type", cx.theme().primary)),
        OutlineKind::Test => ("TST", cx.theme().success),
        OutlineKind::Pin => ("PIN", color("declaration", cx.theme().info)),
        OutlineKind::Clock => ("CLK", color("module", cx.theme().primary)),
        OutlineKind::Block => ("BLK", muted),
    }
}

pub(super) fn build_outline_items(
    file: FileId,
    items: &[OutlineItem],
    cx: &mut Context<ProjectPanel>,
) -> Vec<TreeItem<ProjectPanel>> {
    build_outline_level(file, None, items, cx)
}

fn build_outline_level(
    file: FileId,
    prefix: Option<&str>,
    items: &[OutlineItem],
    cx: &mut Context<ProjectPanel>,
) -> Vec<TreeItem<ProjectPanel>> {
    let mut seen: HashMap<&str, usize> = HashMap::new();
    items
        .iter()
        .map(|item| {
            let count = seen.entry(item.name.as_str()).or_insert(0);
            let segment = if *count == 0 {
                item.name.clone()
            } else {
                format!("{}#{}", item.name, *count)
            };
            *count += 1;
            let path_id = match prefix {
                Some(prefix) => format!("{prefix}/{segment}"),
                None => segment,
            };
            let tree_key = format!("outline:{}:{}", file.0, path_id);
            let element_id = format!("outline-item-{path_id}");
            let (badge_label, badge_color) = outline_kind_badge(item.kind, cx);
            let offset = usize::from(item.range.start());
            let emphasized = matches!(
                item.kind,
                OutlineKind::Module
                    | OutlineKind::Global
                    | OutlineKind::Interface
                    | OutlineKind::Package
                    | OutlineKind::Class
            );

            let children = build_outline_level(file, Some(&path_id), &item.children, cx);
            let mut tree_item = if children.is_empty() {
                TreeItem::leaf(tree_key, element_id, item.name.clone())
            } else {
                TreeItem::branch(tree_key, element_id, item.name.clone())
                    .chevron_toggles(true)
                    .children(children)
            };

            tree_item = tree_item
                .leading_badge(
                    badge_label,
                    badge_color.alpha(0.15),
                    badge_color.alpha(0.35),
                    badge_color,
                )
                .text_color(cx.theme().foreground)
                .emphasized(emphasized)
                .on_click(move |this: &mut ProjectPanel, _, window, cx| {
                    this.navigate_to_location(file, offset, window, cx);
                });

            if let Some(detail) = &item.detail {
                tree_item = tree_item.secondary_label(detail.clone(), cx.theme().muted_foreground);
            }

            tree_item
        })
        .collect()
}
