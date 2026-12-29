//! Reusable recessed text input with an embedded radix dropdown selector
//! prefix separated by a vertical hairline divider.

use std::rc::Rc;

use gpui_kit::{
    base::Disableable as _,
    component::{
        ActiveTheme, Sizable as _, button::ButtonVariants, input::InputState, menu::PopupMenuItem,
    },
    *,
};

use crate::ui::{LabsButton, LabsButtonExt, LabsDropdownMenu, text_input};

/// One selectable radix entry displayed inside a [`RadixInput`] dropdown.
#[derive(Clone, Debug)]
pub(crate) struct RadixInputOption<T> {
    pub(crate) value: T,
    pub(crate) prefix: SharedString,
    pub(crate) name: SharedString,
}

impl<T> RadixInputOption<T> {
    pub(crate) fn new(
        value: T,
        prefix: impl Into<SharedString>,
        name: impl Into<SharedString>,
    ) -> Self {
        Self {
            value,
            prefix: prefix.into(),
            name: name.into(),
        }
    }
}

type RadixSelectHandler<V, T> = Rc<dyn Fn(&mut V, T, &mut Window, &mut Context<V>)>;

/// Reusable text input embedding a compact radix dropdown button on its left
/// edge, keeping the radix selector visually integrated with the value being
/// edited.
pub(crate) struct RadixInput<V: 'static, T: Copy + PartialEq + 'static> {
    entity: Entity<V>,
    radix_button_id: ElementId,
    input_state: Entity<InputState>,
    options: Vec<RadixInputOption<T>>,
    selected: T,
    tooltip: Option<SharedString>,
    invalid: bool,
    disabled: bool,
    on_select: RadixSelectHandler<V, T>,
}

impl<V: 'static, T: Copy + PartialEq + 'static> RadixInput<V, T> {
    pub(crate) fn new(
        entity: Entity<V>,
        radix_button_id: impl Into<ElementId>,
        input_state: Entity<InputState>,
        options: Vec<RadixInputOption<T>>,
        selected: T,
        on_select: impl Fn(&mut V, T, &mut Window, &mut Context<V>) + 'static,
    ) -> Self {
        Self {
            entity,
            radix_button_id: radix_button_id.into(),
            input_state,
            options,
            selected,
            tooltip: None,
            invalid: false,
            disabled: false,
            on_select: Rc::new(on_select),
        }
    }

    pub(crate) fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    pub(crate) fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }

    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub(crate) fn render(self, cx: &mut Context<V>) -> AnyElement {
        let theme = cx.theme().clone();
        let selected = self.selected;
        let current = self.options.iter().find(|opt| opt.value == selected);
        let selected_prefix = current
            .map(|opt| opt.prefix.clone())
            .unwrap_or_else(|| SharedString::from(""));
        let tooltip = self.tooltip.unwrap_or_else(|| {
            let name = current.map_or("", |opt| opt.name.as_ref());
            format!("Radix: {name} · Click to switch").into()
        });

        let entity_for_menu = self.entity.clone();
        let options = self.options;
        let on_select = self.on_select;
        let radix_btn = LabsButton::new(self.radix_button_id)
            .secondary()
            .xsmall()
            .compact()
            .dropdown_caret(true)
            .px_1p5()
            .font_family(theme.mono_font_family.clone())
            .label(selected_prefix)
            .tooltip(tooltip)
            .disabled_flat(self.disabled)
            .dropdown_menu(move |mut menu, window, _cx| {
                for option in &options {
                    let view = entity_for_menu.clone();
                    let on_select = on_select.clone();
                    let value = option.value;
                    menu = menu.item(
                        PopupMenuItem::new(format!("{}  {}", option.prefix, option.name))
                            .checked(selected == value)
                            .on_click(window.listener_for(&view, move |view, _, window, cx| {
                                on_select(view, value, window, cx);
                            })),
                    );
                }
                menu
            });

        text_input(&self.input_state)
            .invalid(self.invalid)
            .disabled(self.disabled)
            .prefix(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .ml(px(-4.))
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .child(radix_btn)
                    .child(div().w(px(1.)).h(px(16.)).bg(theme.border)),
            )
            .into_any_element()
    }
}
