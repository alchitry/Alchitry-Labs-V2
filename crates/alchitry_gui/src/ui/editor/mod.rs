pub(crate) mod chrome;
pub(crate) mod code_actions_popover;
pub(crate) mod hover_popover;
pub(crate) mod minimap;
pub(crate) mod rename_popover;
pub(crate) mod search_bar;

pub(crate) use chrome::EditorChrome;
pub(crate) use code_actions_popover::{CodeActionRow, CodeActionsPopover};
pub(crate) use hover_popover::{HoverQuickFix, MarkdownHoverPopover};
pub(crate) use minimap::{
    Minimap, MinimapSource, MinimapState, horizontal_only_scrollbar_renderer,
};
pub(crate) use rename_popover::RenameSymbolPopover;
pub(crate) use search_bar::EditorSearchBar;
