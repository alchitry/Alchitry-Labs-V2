use gpui_kit::{
    AnyElement, App, ClickEvent, ElementId, FocusHandle, InteractiveElement, Interactivity,
    IntoElement, ParentElement, RenderOnce, SharedString, StatefulInteractiveElement,
    StyleRefinement, Styled, Window,
    base::Disableable,
    component::{
        Icon, Selectable, Sizable, Size,
        button::{Button, ButtonRounded, ButtonVariant, ButtonVariants},
    },
    div,
};

use super::style::LabsButtonExt;
use crate::ui::labs_tooltip;

/// Thin wrapper around `gpui_kit::component::button::Button` whose `.tooltip(...)`
/// renders via [`labs_tooltip`] so every button tooltip uses Alchitry Labs'
/// theme-aware `popup_shadow` instead of `gpui-component`'s hardcoded `.shadow_md()`.
#[derive(IntoElement)]
pub(crate) struct LabsButton {
    id: ElementId,
    button: Button,
    tooltip: Option<SharedString>,
    has_label: bool,
    has_accessibility_label: bool,
}

impl LabsButton {
    pub(crate) fn new(id: impl Into<ElementId>) -> Self {
        let id = id.into();
        Self {
            id: id.clone(),
            button: Button::new(id),
            tooltip: None,
            has_label: false,
            has_accessibility_label: false,
        }
    }

    pub(crate) fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.has_label = true;
        self.button = self.button.label(label);
        self
    }

    pub(crate) fn icon(mut self, icon: impl Into<Icon>) -> Self {
        self.button = self.button.icon(icon);
        self
    }

    pub(crate) fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    pub(crate) fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.has_accessibility_label = true;
        self.button = self.button.accessibility_label(label);
        self
    }

    pub(crate) fn rounded(mut self, rounded: impl Into<ButtonRounded>) -> Self {
        self.button = self.button.rounded(rounded);
        self
    }

    pub(crate) fn compact(mut self) -> Self {
        self.button = self.button.compact();
        self
    }

    pub(crate) fn dropdown_caret(mut self, dropdown_caret: bool) -> Self {
        self.button = self.button.dropdown_caret(dropdown_caret);
        self
    }

    pub(crate) fn toggled(mut self, toggled: bool) -> Self {
        self.button = self.button.toggled(toggled);
        self
    }

    #[allow(dead_code)]
    pub(crate) fn loading(mut self, loading: bool) -> Self {
        self.button = self.button.loading(loading);
        self
    }

    #[allow(dead_code)]
    pub(crate) fn tab_stop(mut self, tab_stop: bool) -> Self {
        self.button = self.button.tab_stop(tab_stop);
        self
    }

    #[allow(dead_code)]
    pub(crate) fn track_focus(mut self, focus_handle: &FocusHandle) -> Self {
        self.button = self.button.track_focus(focus_handle);
        self
    }

    pub(crate) fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.button = self.button.on_click(handler);
        self
    }

    #[allow(dead_code)]
    pub(crate) fn on_hover(
        mut self,
        handler: impl Fn(&bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.button = self.button.on_hover(handler);
        self
    }
}

impl Styled for LabsButton {
    fn style(&mut self) -> &mut StyleRefinement {
        self.button.style()
    }
}

impl InteractiveElement for LabsButton {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.button.interactivity()
    }
}

impl ParentElement for LabsButton {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.button.extend(elements);
    }
}

impl Sizable for LabsButton {
    fn with_size(mut self, size: impl Into<Size>) -> Self {
        self.button = self.button.with_size(size);
        self
    }
}

impl Disableable for LabsButton {
    fn disabled(mut self, disabled: bool) -> Self {
        self.button = self.button.disabled(disabled);
        self
    }
}

impl Selectable for LabsButton {
    fn selected(mut self, selected: bool) -> Self {
        self.button = self.button.selected(selected);
        self
    }

    fn is_selected(&self) -> bool {
        self.button.is_selected()
    }
}

impl ButtonVariants for LabsButton {
    fn with_variant(mut self, variant: ButtonVariant) -> Self {
        self.button = self.button.with_variant(variant);
        self
    }
}

impl LabsButtonExt for LabsButton {
    fn raised(mut self, cx: &App) -> Self {
        self.button = self.button.raised(cx);
        self
    }

    fn pressed_in(mut self, cx: &App) -> Self {
        self.button = self.button.pressed_in(cx);
        self
    }

    fn disabled_flat(mut self, disabled: bool) -> Self {
        self.button = self.button.disabled_flat(disabled);
        self
    }
}

impl RenderOnce for LabsButton {
    fn render(mut self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let Some(tip) = self.tooltip else {
            return self.button.into_any_element();
        };
        if !self.has_label && !self.has_accessibility_label {
            self.button = self.button.accessibility_label(tip.clone());
        }

        // Preserve outer flex/sizing/margin properties on the tooltip wrapper so
        // wrapping the button never alters its layout inside flex toolbars.
        let btn_style = self.button.style();
        let width = btn_style.size.width;
        let height = btn_style.size.height;
        let min_w = btn_style.min_size.width;
        let max_w = btn_style.max_size.width;
        let flex_grow = btn_style.flex_grow;
        let flex_shrink = btn_style.flex_shrink;
        let flex_basis = btn_style.flex_basis;
        let margin = std::mem::take(&mut btn_style.margin);

        let mut wrap = div()
            .id((self.id, "labs-btn-tooltip"))
            .flex()
            .items_center()
            .tooltip(move |window, cx| labs_tooltip(tip.clone(), window, cx))
            .child(self.button);
        let wrap_style = wrap.style();
        wrap_style.size.width = width;
        wrap_style.size.height = height;
        wrap_style.min_size.width = min_w;
        wrap_style.max_size.width = max_w;
        wrap_style.flex_grow = flex_grow;
        wrap_style.flex_shrink = flex_shrink;
        wrap_style.flex_basis = flex_basis;
        wrap_style.margin = margin;
        wrap.into_any_element()
    }
}
