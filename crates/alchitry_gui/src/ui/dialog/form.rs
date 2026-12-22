use std::path::Path;

use gpui_kit::{
    App, AppContext, ClickEvent, Div, ElementId, Entity, InteractiveElement, IntoElement,
    ParentElement, Pixels, Rems, SharedString, StatefulInteractiveElement, Styled, Window,
    base::{Disableable, StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Sizable,
        button::{Button, ButtonVariants},
        input::{Input, InputState},
    },
    div, px,
};

/// Matches the width and opacity of the theme's focus ring.
const ERROR_RING_WIDTH: Pixels = px(3.);
const ERROR_RING_OPACITY: f32 = 0.5;

/// Muted body text used to describe a form section or dialog step.
pub(crate) fn section_description(description: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(description.into())
}

/// Inline validation or submission error text.
pub(crate) fn form_error(message: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().danger)
        .child(message.into())
}

/// Creates a text [`InputState`] pre-populated with an optional filesystem path.
pub(crate) fn path_input_state(
    path: Option<&Path>,
    placeholder: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<InputState> {
    let placeholder = placeholder.into();
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
    if let Some(path) = path {
        input.update(cx, |state, cx| {
            state.set_value(path.to_string_lossy().into_owned(), window, cx);
        });
    }
    input
}

/// A text input with an optional danger focus ring and validation error text.
pub(crate) struct ValidatedInput<'a> {
    input_id: ElementId,
    state: &'a Entity<InputState>,
    error: Option<SharedString>,
    error_id: Option<ElementId>,
    error_gap: Option<Rems>,
    reserved_error_lines: Option<(Rems, f32)>,
}

impl<'a> ValidatedInput<'a> {
    pub(crate) fn new(input_id: impl Into<ElementId>, state: &'a Entity<InputState>) -> Self {
        Self {
            input_id: input_id.into(),
            state,
            error: None,
            error_id: None,
            error_gap: None,
            reserved_error_lines: None,
        }
    }

    pub(crate) fn error(mut self, error: Option<impl Into<SharedString>>) -> Self {
        self.error = error.map(Into::into);
        self
    }

    pub(crate) fn error_id(mut self, id: impl Into<ElementId>) -> Self {
        self.error_id = Some(id.into());
        self
    }

    /// Overrides the vertical gap between the input box and the error line.
    pub(crate) fn error_gap(mut self, gap: Rems) -> Self {
        self.error_gap = Some(gap);
        self
    }

    /// Reserves space for `lines` lines of error text even when no error is
    /// currently displayed (useful in fit-to-content dialogs).
    pub(crate) fn reserve_error_lines(mut self, line_height: Rems, lines: f32) -> Self {
        self.reserved_error_lines = Some((line_height, lines));
        self
    }

    pub(crate) fn render(self, cx: &App) -> Div {
        let has_error = self.error.is_some();
        let mut input = Input::new(self.state).id(self.input_id);
        if has_error {
            input = input.focus_bordered(false).border_color(cx.theme().danger);
        }
        let mut field = div().relative().child(input);
        if has_error {
            field = field.child(
                div()
                    .absolute()
                    .top(-ERROR_RING_WIDTH)
                    .left(-ERROR_RING_WIDTH)
                    .right(-ERROR_RING_WIDTH)
                    .bottom(-ERROR_RING_WIDTH)
                    .border(ERROR_RING_WIDTH)
                    .border_color(cx.theme().danger.alpha(ERROR_RING_OPACITY))
                    .rounded(cx.theme().radius + ERROR_RING_WIDTH),
            );
        }

        let mut group = div().flex().flex_col();
        group = match self.error_gap {
            Some(gap) => group.gap(gap),
            None => group.gap_1(),
        };
        group = group.child(field);

        let build_error = |error: SharedString| {
            let color = cx.theme().danger;
            if let Some(error_id) = self.error_id {
                div()
                    .id(error_id)
                    .test_support()
                    .aria_label(error.clone())
                    .text_sm()
                    .text_color(color)
                    .child(error)
                    .into_any_element()
            } else {
                div()
                    .text_sm()
                    .text_color(color)
                    .child(error)
                    .into_any_element()
            }
        };

        if let Some((line_height, lines)) = self.reserved_error_lines {
            let mut error_area = div()
                .text_sm()
                .line_height(line_height)
                .min_h(line_height * lines);
            if let Some(error) = self.error {
                error_area = error_area.child(build_error(error));
            }
            group.child(error_area)
        } else if let Some(error) = self.error {
            group.child(build_error(error))
        } else {
            group
        }
    }
}

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// A filesystem path input paired with a `Browse…` button, optional `Clear`
/// button, optional field label, and optional status line.
pub(crate) struct PathField<'a> {
    label: Option<SharedString>,
    input_id: ElementId,
    state: &'a Entity<InputState>,
    browse: Option<(ElementId, bool, ClickHandler)>,
    clear: Option<(ElementId, ClickHandler)>,
    small_buttons: bool,
    status: Option<(SharedString, bool)>,
}

impl<'a> PathField<'a> {
    pub(crate) fn new(input_id: impl Into<ElementId>, state: &'a Entity<InputState>) -> Self {
        Self {
            label: None,
            input_id: input_id.into(),
            state,
            browse: None,
            clear: None,
            small_buttons: false,
            status: None,
        }
    }

    pub(crate) fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub(crate) fn browse_button(
        mut self,
        id: impl Into<ElementId>,
        disabled: bool,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.browse = Some((id.into(), disabled, Box::new(on_click)));
        self
    }

    pub(crate) fn clear_button(
        mut self,
        id: impl Into<ElementId>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.clear = Some((id.into(), Box::new(on_click)));
        self
    }

    pub(crate) fn small_buttons(mut self, small: bool) -> Self {
        self.small_buttons = small;
        self
    }

    pub(crate) fn status(mut self, text: impl Into<SharedString>, ok: bool) -> Self {
        self.status = Some((text.into(), ok));
        self
    }

    pub(crate) fn render(self, cx: &App) -> Div {
        let mut row = div().flex().items_center().gap_2().child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(self.state).id(self.input_id)),
        );

        if let Some((browse_id, disabled, on_browse)) = self.browse {
            let mut button = Button::new(browse_id)
                .outline()
                .label("Browse…")
                .disabled(disabled)
                .on_click(on_browse);
            if self.small_buttons {
                button = button.small();
            }
            row = row.child(button);
        }

        if let Some((clear_id, on_clear)) = self.clear {
            let mut button = Button::new(clear_id)
                .ghost()
                .label("Clear")
                .on_click(on_clear);
            if self.small_buttons {
                button = button.small();
            }
            row = row.child(button);
        }

        if self.label.is_none() && self.status.is_none() {
            return row;
        }

        let mut container = div().flex().flex_col().gap_1();
        if let Some(label) = self.label {
            container = container.child(div().text_sm().font_medium().child(label));
        }
        container = container.child(row);
        if let Some((status_text, status_ok)) = self.status {
            container = container.child(
                div()
                    .text_sm()
                    .text_color(if status_ok {
                        cx.theme().muted_foreground
                    } else {
                        cx.theme().warning
                    })
                    .child(status_text),
            );
        }
        container
    }
}
