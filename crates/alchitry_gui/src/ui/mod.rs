//! Reusable GPUI UI components shared across Alchitry Labs.
//!
//! Modules in this directory are decoupled from workspace state and project
//! logic so they can be composed freely across panels, dialogs, and windows.

pub(crate) mod animated_visibility;
pub(crate) mod board_connection;
pub(crate) mod buttons;
pub(crate) mod card;
pub(crate) mod checkbox;
pub(crate) mod dialog;
pub(crate) mod dock_skin;
pub(crate) mod drag_reorder;
pub(crate) mod dropdown_menu;
pub(crate) mod editor;
pub(crate) mod expand_shrink;
pub(crate) mod frame_rate;
pub(crate) mod inputs;
pub(crate) mod multi_slider;
pub(crate) mod panel_toolbar;
pub(crate) mod radix_input;
pub(crate) mod slider;
pub(crate) mod smooth_scroll;
pub mod svg_image;
pub(crate) mod switch;
pub(crate) mod tooltip;
pub(crate) mod tree_view;
pub(crate) mod waveform_graph;

pub(crate) use animated_visibility::{VisibilityTransition, animated_visibility};
pub(crate) use board_connection::{
    BoardConnectionControls, BoardConnectionState, SerialBoardConnectionControls,
};
#[allow(unused_imports)]
pub(crate) use buttons::WIDGET_SHADOW_INTENSITY;
pub(crate) use buttons::{
    LabsButton, LabsButtonExt, compact_toggle_button, danger_button, dropdown_button,
    fading_tab_close_button, ghost_button, icon_button, overlay_shadow, popup_shadow,
    pressed_button_shadow, primary_button, raised_button_shadow, recessed_container_shadow,
    scaled_shadow_alpha, secondary_button, secondary_icon_button, subtle_danger_button,
    tab_close_button, titlebar_close_button, toggle_button, toggle_icon_button,
    toolbar_action_button, toolbar_action_button_accent, toolbar_icon_button,
};
pub(crate) use card::{card, selectable_card};
pub(crate) use checkbox::LabsCheckbox;
pub(crate) use dialog::{
    AlchitryDialogOptions, ChoiceDialog, ChoicePrompt, ConfirmationDialog, ConfirmationPrompt,
    DialogChoice, FailedTimingChoice, FailedTimingDialog, FailedTimingPrompt, PathField,
    StaleBuildChoice, StaleBuildDialog, StaleBuildPrompt, TelemetryConsentChoice,
    TelemetryConsentDialog, ValidatedInput, dialog_footer, form_error, modal_backdrop,
    open_alchitry_dialog, path_input_state, section_description,
};
pub(crate) use dock_skin::{
    AlchitryDockRenderer, TAB_BAR_HEIGHT, TabContextMenuHandler, TabHoverHandler,
    sash_handle_appearance,
};
pub(crate) use drag_reorder::{
    ActiveReorderDrag, BoundsObserver, DragSessionListener, ReorderBoundsRegistry,
};
pub(crate) use dropdown_menu::LabsDropdownMenu;
pub(crate) use editor::{
    CodeActionRow, CodeActionsPopover, EditorChrome, EditorSearchBar, HoverQuickFix,
    MarkdownHoverPopover, Minimap, MinimapSource, MinimapState, RenameSymbolPopover,
    horizontal_only_scrollbar_renderer,
};
pub(crate) use frame_rate::{FrameRateMonitor, FrameRateSample};
pub(crate) use inputs::{input_well_background, number_input, text_input};
pub(crate) use multi_slider::{MultiSlider, MultiSliderOption, multi_slider, multi_slider_compact};
pub(crate) use panel_toolbar::PanelToolbar;
pub(crate) use radix_input::{RadixInput, RadixInputOption};
pub(crate) use slider::LabsSlider;
pub(crate) use smooth_scroll::{
    SmoothEditorScroll, SmoothScrollEditor, SmoothScrollExt, SmoothScrollHandle,
    SmoothUniformListExt, SmoothUniformListScrollHandle, smooth_vertical_scroll_region,
};
pub(crate) use switch::{SwitchChangeHandler, labs_switch};
pub(crate) use tooltip::labs_tooltip;
pub(crate) use tree_view::{TreeItem, TreeView, TreeViewState};
