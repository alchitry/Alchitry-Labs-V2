use gpui_kit::{
    AnyElement, App, ElementId, InteractiveElement, IntoElement, ParentElement, Refineable,
    RenderOnce, StyleRefinement, Styled, Window, base::TestSupportExt, component::ActiveTheme, div,
};

/// A horizontal toolbar strip docked at the top of a panel (such as the
/// simulation results header, testbench run bar, or board simulator controls).
#[derive(IntoElement)]
pub(crate) struct PanelToolbar {
    id: ElementId,
    style: StyleRefinement,
    children: Vec<AnyElement>,
}

impl PanelToolbar {
    pub(crate) fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            style: StyleRefinement::default(),
            children: Vec::new(),
        }
    }
}

impl Styled for PanelToolbar {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl ParentElement for PanelToolbar {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for PanelToolbar {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let mut bar = div()
            .id(self.id)
            .test_support()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .px_2p5()
            .py_1p5()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .font_family(theme.font_family.clone())
            .text_size(theme.font_size);
        bar.style().refine(&self.style);
        bar.children(self.children)
    }
}
