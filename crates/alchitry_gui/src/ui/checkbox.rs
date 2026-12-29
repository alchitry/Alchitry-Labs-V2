//! Borderless tactile checkbox matching Alchitry Labs' recessed-well &
//! pressed-gold-latch design language.
//!
//! - **Unchecked:** borderless recessed well (matching text boxes and slider
//!   tracks) with `recessed_container_shadow`.
//! - **Checked / Indeterminate:** borderless solid Alchitry gold with
//!   `pressed_button_shadow` inset shadow and a spring-faded check/minus glyph.
//! - **Disabled:** flat dimmed surface with no shadow.

use std::rc::Rc;

use gpui_base::{Checkbox as BaseCheckbox, CheckboxIndicator, CheckboxState, spring};
use gpui_kit::{
    AnyElement, App, BoxShadow, ElementId, Hsla, InteractiveElement, IntoElement, ParentElement,
    RenderOnce, SharedString, StatefulInteractiveElement, StyleRefinement, Styled, Window,
    base::{Disableable, StyledExt},
    component::{
        ActiveTheme, Colorize, Icon, IconName, Selectable, Sizable, Size, Theme, tooltip::Tooltip,
    },
    div,
    prelude::FluentBuilder as _,
    px, relative, rems, rgb,
};

use super::{
    buttons::{pressed_button_shadow, recessed_container_shadow},
    inputs::input_well_background,
};

/// Computes the opaque indicator fill and inner shadow stack for a tactile
/// Alchitry checkbox (shared with `TreeView` checkable rows).
pub(crate) fn checkbox_indicator_appearance(
    is_dark: bool,
    filled: bool,
    disabled: bool,
    theme: &Theme,
) -> (Hsla, Hsla, Vec<BoxShadow>) {
    if disabled {
        let bg = if filled {
            theme.primary.mix(theme.background, 0.55)
        } else if is_dark {
            rgb(0x323232).into()
        } else {
            rgb(0xe4e8ef).into()
        };
        return (bg, bg, Vec::new());
    }

    if filled {
        let bg = theme.primary;
        let hover_bg = theme.button_primary_hover;
        (bg, hover_bg, pressed_button_shadow(is_dark))
    } else {
        let bg = input_well_background(is_dark, false, false, false);
        let hover_bg: Hsla = if is_dark {
            rgb(0x191919).into()
        } else {
            rgb(0xe1e5ec).into()
        };
        (bg, hover_bg, recessed_container_shadow(is_dark))
    }
}

type ChangeHandler = Rc<dyn Fn(&bool, &mut Window, &mut App) + 'static>;

/// Tactile borderless checkbox built on `gpui_base::Checkbox`.
#[derive(IntoElement)]
pub(crate) struct LabsCheckbox {
    id: ElementId,
    base: BaseCheckbox,
    style: StyleRefinement,
    label: Option<SharedString>,
    accessibility_label: Option<SharedString>,
    children: Vec<AnyElement>,
    checked: bool,
    indeterminate: bool,
    disabled: bool,
    size: Size,
    tab_stop: bool,
    tab_index: isize,
    on_click: Option<ChangeHandler>,
    tooltip: Option<SharedString>,
}

impl LabsCheckbox {
    pub(crate) fn new(id: impl Into<ElementId>) -> Self {
        let id = id.into();
        Self {
            id: id.clone(),
            base: BaseCheckbox::new(id),
            style: StyleRefinement::default(),
            label: None,
            accessibility_label: None,
            children: Vec::new(),
            checked: false,
            indeterminate: false,
            disabled: false,
            size: Size::default(),
            tab_stop: true,
            tab_index: 0,
            on_click: None,
            tooltip: None,
        }
    }

    pub(crate) fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub(crate) fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

    pub(crate) fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    #[allow(dead_code)]
    pub(crate) fn indeterminate(mut self, indeterminate: bool) -> Self {
        self.indeterminate = indeterminate;
        self
    }

    pub(crate) fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    pub(crate) fn on_click(self, handler: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change(handler)
    }

    pub(crate) fn on_change(
        mut self,
        handler: impl Fn(&bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl InteractiveElement for LabsCheckbox {
    fn interactivity(&mut self) -> &mut gpui_kit::Interactivity {
        self.base.interactivity()
    }
}

impl StatefulInteractiveElement for LabsCheckbox {}

impl Styled for LabsCheckbox {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl Disableable for LabsCheckbox {
    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl Selectable for LabsCheckbox {
    fn selected(self, selected: bool) -> Self {
        self.checked(selected)
    }

    fn is_selected(&self) -> bool {
        self.checked
    }
}

impl ParentElement for LabsCheckbox {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl Sizable for LabsCheckbox {
    fn with_size(mut self, size: impl Into<Size>) -> Self {
        self.size = size.into();
        self
    }
}

impl RenderOnce for LabsCheckbox {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = if self.indeterminate {
            CheckboxState::Indeterminate
        } else if self.checked {
            CheckboxState::Checked
        } else {
            CheckboxState::Unchecked
        };
        let filled = state != CheckboxState::Unchecked;
        let has_content = self.label.is_some() || !self.children.is_empty();

        let (indicator_rem, label_rem, glyph_size) = match self.size {
            Size::XSmall => (0.85, 0.75, Size::XSmall),
            Size::Small => (0.95, 0.875, Size::XSmall),
            Size::Medium => (1.05, 0.875, Size::Small),
            Size::Large => (1.2, 1.0, Size::Small),
            Size::Size(_) => (1.05, 1.0, Size::Small),
        };
        let indicator_size = rems(indicator_rem);
        let indicator_offset = rems(((label_rem * 1.25 - indicator_rem) * 0.5).max(0.));

        let focus_handle = window
            .use_keyed_state((self.id.clone(), "labs-checkbox-focus"), cx, |_, cx| {
                cx.focus_handle()
            })
            .read(cx)
            .clone();
        let is_focused = focus_handle.is_focused(window);

        let is_indeterminate_mark = match state {
            CheckboxState::Checked => Some(false),
            CheckboxState::Indeterminate => Some(true),
            CheckboxState::Unchecked => None,
        };
        let shown_indeterminate = window.use_keyed_state(
            ElementId::NamedChild(self.id.clone().into(), "mark-icon".into()),
            cx,
            |_, _| is_indeterminate_mark.unwrap_or(false),
        );
        if let Some(indeterminate) = is_indeterminate_mark
            && *shown_indeterminate.read(cx) != indeterminate
        {
            shown_indeterminate.update(cx, |shown, _| *shown = indeterminate);
        }
        let mark_icon = if *shown_indeterminate.read(cx) {
            IconName::Minus
        } else {
            IconName::Check
        };
        let spring_config = cx.theme().motion_tokens().spring_control;
        let mark_opacity = spring(
            (self.id.clone(), "mark"),
            if is_indeterminate_mark.is_some() {
                1.
            } else {
                0.
            },
            spring_config,
            window,
            cx,
        )
        .clamp(0.0, 1.0);

        let theme = cx.theme();
        let is_dark = theme.is_dark();
        let radius = theme.radius.min(px(4.));
        let (indicator_bg, indicator_hover_bg, mut indicator_shadows) =
            checkbox_indicator_appearance(is_dark, filled, self.disabled, theme);
        if is_focused && !self.disabled {
            indicator_shadows.push(
                BoxShadow::new(px(0.), px(0.), theme.primary.alpha(0.65))
                    .blur_radius(px(0.))
                    .spread_radius(px(1.5)),
            );
        }
        let mark_color = if self.disabled {
            theme.primary_foreground.opacity(0.6)
        } else {
            theme.primary_foreground
        };
        let label_color = if self.disabled {
            theme.muted_foreground
        } else {
            theme.foreground
        };

        let accessibility_label = self.accessibility_label.or_else(|| self.label.clone());
        let text_size = rems(label_rem);
        let tooltip = self.tooltip;
        let on_click = self.on_click;
        let children = self.children;
        let instance_style = self.style.clone();
        let hover_group: SharedString = format!("labs-checkbox:{:?}", self.id).into();

        self.base
            .group(hover_group.clone())
            .state(state)
            .disabled(self.disabled)
            .tab_stop(self.tab_stop && !self.disabled)
            .tab_index(self.tab_index)
            .when(!self.disabled || is_focused, |this| {
                this.track_focus(&focus_handle)
            })
            .when(!self.disabled, |this| this.cursor_pointer())
            .when(self.disabled, |this| this.cursor_not_allowed())
            .when_some(accessibility_label, |this, label| {
                this.accessibility_label(label)
            })
            .when_some(on_click, |this, on_click| {
                this.on_change(move |next, _, window, cx| {
                    window.prevent_default();
                    on_click(&(next == CheckboxState::Checked), window, cx);
                })
            })
            .when_some(tooltip, |this, tip| {
                this.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            })
            .flex()
            .flex_row()
            .gap_2()
            .items_start()
            .line_height(relative(1.))
            .text_size(text_size)
            .text_color(label_color)
            .refine_style(&instance_style)
            .child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(indicator_size)
                    .when(has_content, |this| this.mt(indicator_offset))
                    .flex_shrink_0()
                    .rounded(radius)
                    .bg(indicator_bg)
                    .when(!indicator_shadows.is_empty(), |this| {
                        this.shadow(indicator_shadows)
                    })
                    .when(!self.disabled, |this| {
                        this.group_hover(hover_group, move |style| style.bg(indicator_hover_bg))
                    })
                    .child(
                        CheckboxIndicator::new()
                            .state(state)
                            .disabled(self.disabled)
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(mark_opacity > 0.01, |this| {
                                this.child(
                                    Icon::new(mark_icon)
                                        .with_size(glyph_size)
                                        .text_color(mark_color)
                                        .opacity(mark_opacity),
                                )
                            }),
                    ),
            )
            .when(self.label.is_some() || !children.is_empty(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .overflow_hidden()
                        .line_height(relative(1.25))
                        .gap_1()
                        .when_some(self.label, |this, label| {
                            this.child(div().size_full().text_color(label_color).child(label))
                        })
                        .children(children),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{TestAppContext, component::ActiveTheme};

    use super::*;

    #[gpui_kit::test]
    fn checkbox_indicator_uses_inset_shadows_and_flat_disabled(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            for dark in [true, false] {
                if dark {
                    crate::theme::LabsTheme::dark().apply(cx);
                } else {
                    crate::theme::LabsTheme::light().apply(cx);
                }
                let theme = cx.theme();
                let (unchecked_bg, _, unchecked_shadows) =
                    checkbox_indicator_appearance(dark, false, false, theme);
                assert!((unchecked_bg.a - 1.0).abs() < 1e-4);
                assert!(!unchecked_shadows.is_empty());
                assert!(unchecked_shadows.iter().all(|s| s.inset));

                let (checked_bg, _, checked_shadows) =
                    checkbox_indicator_appearance(dark, true, false, theme);
                assert!((checked_bg.a - 1.0).abs() < 1e-4);
                assert!(!checked_shadows.is_empty());
                assert!(checked_shadows.iter().all(|s| s.inset));

                let (dis_bg, _, dis_shadows) =
                    checkbox_indicator_appearance(dark, true, true, theme);
                assert!((dis_bg.a - 1.0).abs() < 1e-4);
                assert!(dis_shadows.is_empty());
            }
        });
    }
}
