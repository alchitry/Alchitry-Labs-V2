//! Reusable GPUI UI components shared across Alchitry Labs.
//!
//! Modules in this directory are decoupled from workspace state and project
//! logic so they can be composed freely across panels, dialogs, and windows.

pub(crate) mod card;
pub(crate) mod confirmation_dialog;
pub(crate) mod dialog;
pub(crate) mod dock_skin;
pub(crate) mod editor_chrome;
pub(crate) mod expand_shrink;
pub(crate) mod form;
pub(crate) mod frame_rate;
pub(crate) mod hover_popover;
pub(crate) mod minimap;
pub(crate) mod search_bar;
pub(crate) mod smooth_scroll;
pub mod svg_image;
pub(crate) mod tab_close_button;
pub(crate) mod toggle_icon_button;
pub(crate) mod toolbar_button;
pub(crate) mod tree_view;

pub(crate) use card::{card, selectable_card};
pub(crate) use confirmation_dialog::{ConfirmationDialog, ConfirmationPrompt};
pub(crate) use dialog::{
    AlchitryDialogOptions, dialog_footer, modal_backdrop, open_alchitry_dialog,
};
pub(crate) use dock_skin::{AlchitryDockRenderer, TabHoverHandler, sash_handle_appearance};
pub(crate) use editor_chrome::EditorChrome;
#[cfg(test)]
pub(crate) use editor_chrome::band_side_strips;
pub(crate) use form::{PathField, ValidatedInput, form_error, path_input_state, section_description};
pub(crate) use frame_rate::{FrameRateMonitor, FrameRateSample};
pub(crate) use hover_popover::MarkdownHoverPopover;
pub(crate) use minimap::{Minimap, MinimapState, horizontal_only_scrollbar_renderer};
pub(crate) use search_bar::EditorSearchBar;
pub(crate) use smooth_scroll::{
    SmoothEditorScroll, SmoothScrollEditor, SmoothScrollExt, SmoothScrollHandle,
    smooth_vertical_scroll_region,
};
pub(crate) use tab_close_button::{fading_tab_close_button, tab_close_button};
#[allow(unused_imports)]
pub(crate) use toggle_icon_button::toggle_icon_button;
pub(crate) use toolbar_button::{
    titlebar_close_button, toolbar_action_button, toolbar_icon_button,
};
pub(crate) use tree_view::{TreeItem, TreeView, TreeViewState};
