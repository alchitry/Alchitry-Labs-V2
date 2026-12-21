use gpui_kit::{
    AnimationExt, App, ElementId, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SpringAnimation, SpringConfig, Styled,
    component::{
        ActiveTheme, IconName, Sizable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
    },
    div, rems,
};

/// A compact circular close button sized for dock tabs.
///
/// The button stops left-mouse-down propagation so clicking it does not start a
/// tab drag or trigger a tab selection click.
pub(crate) fn tab_close_button(id: impl Into<ElementId>, cx: &App) -> Button {
    let theme = cx.theme();
    let foreground = theme.tab_foreground;
    let hover_foreground = theme.foreground;
    let hover = theme.foreground.alpha(0.1);
    let pressed = theme.foreground.alpha(0.2);

    Button::new(id)
        .icon(IconName::Close)
        .xsmall()
        .custom(
            ButtonCustomVariant::new(cx)
                .foreground(hover_foreground)
                .hover_foreground(hover_foreground)
                .hover(hover)
                .active(pressed),
        )
        // The variant's foreground is also used while pressed, so it carries
        // the hover colour and only the resting state is dimmed.
        .text_color(foreground)
        // A fixed square with fully rounded corners keeps the hover fill a true circle.
        .size_5()
        .p_0()
        .rounded_full()
        .tab_stop(false)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// Wraps a [`tab_close_button`] in a spring-animated fade container positioned
/// cleanly at the right edge of a dock tab.
pub(crate) fn fading_tab_close_button(
    animation_id: impl Into<ElementId>,
    visible: bool,
    button: Button,
) -> impl IntoElement {
    let target_opacity = if visible { 1.0 } else { 0.0 };
    div()
        // Pull into the dock tab's 0.75rem padding by 0.25rem so the button
        // sits 0.5rem from both the label and the tab's right edge.
        .mr(-rems(0.25))
        .with_spring(
            animation_id,
            // Twice as fast as a 300/36 spring (stiffness scales with frequency
            // squared) and slightly overdamped so the fade never overshoots.
            SpringAnimation::new(SpringConfig::new(1200., 72., 1.)).to(target_opacity),
            move |close_button, opacity| close_button.opacity(opacity),
        )
        .child(button)
}
