use gpui_kit::{
    AnyElement, App, Bounds, ContentMask, Element, ElementId, FlexDirection, GlobalElementId,
    InspectorElementId, LayoutId, Overflow, Pixels, Style, Window, point, px, relative,
};

/// A layout element that smoothly reveals or collapses its child vertically
/// according to `progress` in `0.0..=1.0`, clipping overflow while measuring
/// the child's natural height.
pub(crate) struct ExpandShrink {
    id: ElementId,
    progress: f32,
    child: AnyElement,
}

#[derive(Clone, Copy, Default)]
struct ExpandShrinkState {
    height: Option<Pixels>,
}

impl ExpandShrink {
    pub(crate) fn new(id: impl Into<ElementId>, progress: f32, child: AnyElement) -> Self {
        Self {
            id: id.into(),
            progress: progress.clamp(0.0, 1.0),
            child,
        }
    }
}

impl Element for ExpandShrink {
    type RequestLayoutState = LayoutId;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let child_layout_id = self.child.request_layout(window, cx);
        let height = window.with_element_state(
            global_id.expect("ExpandShrink must have an id"),
            |state: Option<ExpandShrinkState>, _| {
                let state = state.unwrap_or_default();
                (state.height, state)
            },
        );
        let mut style = Style {
            flex_direction: FlexDirection::Column,
            overflow: point(Overflow::Hidden, Overflow::Hidden),
            ..Style::default()
        };
        style.min_size.height = px(0.0).into();
        style.size.width = relative(1.0).into();
        if self.progress < 1.0 {
            match height {
                None if self.progress > 0.0 => {}
                None => style.size.height = px(0.0).into(),
                Some(height) => style.size.height = (height * self.progress).into(),
            }
        }
        (
            window.request_layout(style, Some(child_layout_id), cx),
            child_layout_id,
        )
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        child_layout_id: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let natural_bounds = window.layout_bounds(*child_layout_id);
        let natural_height = natural_bounds.size.height;
        let changed = window.with_element_state(
            global_id.expect("ExpandShrink must have an id"),
            |state: Option<ExpandShrinkState>, _| {
                let mut state = state.unwrap_or_default();
                let changed = state.height != Some(natural_height);
                state.height = Some(natural_height);
                (changed, state)
            },
        );
        if changed && self.progress > 0.0 && self.progress < 1.0 {
            window.request_animation_frame();
        }
        let offset_y = bounds.size.height - natural_height;
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            window.with_element_offset(point(px(0.0), offset_y), |window| {
                self.child.prepaint(window, cx);
            });
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            self.child.paint(window, cx);
        });
    }
}
