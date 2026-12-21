pub(crate) mod chrome;
pub(crate) mod hover_popover;
pub(crate) mod minimap;
pub(crate) mod search_bar;

pub(crate) use chrome::EditorChrome;
#[cfg(test)]
pub(crate) use chrome::band_side_strips;
pub(crate) use hover_popover::MarkdownHoverPopover;
pub(crate) use minimap::{Minimap, MinimapState, horizontal_only_scrollbar_renderer};
pub(crate) use search_bar::EditorSearchBar;
