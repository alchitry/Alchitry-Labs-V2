use gpui_kit::{
    AnyElement, App, Bounds, ContentMask, Display, Element, ElementId, FlexDirection,
    GlobalElementId, InspectorElementId, LayoutId, Overflow, Pixels, Size, Style, Window, point,
    px, relative,
};

/// Axis along which [`ExpandShrink`] reveals or collapses its child.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExpandAxis {
    Vertical,
    Horizontal,
}

/// Which edge the child stays anchored to while expanding or collapsing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClipAlignment {
    /// Content slides from/to the trailing edge (matching Compose's default
    /// `expandHorizontally(Alignment.End)` / `expandVertically(Alignment.Bottom)`).
    End,
    /// Content stays anchored to the leading edge while the trailing edge reveals/clips it.
    Start,
}

/// A layout element that smoothly reveals or collapses its child vertically or
/// horizontally according to `progress` in `0.0..=1.0`, clipping overflow while
/// measuring the child's natural size.
pub(crate) struct ExpandShrink {
    id: ElementId,
    axis: ExpandAxis,
    align: ClipAlignment,
    progress: f32,
    child: AnyElement,
}

#[derive(Clone, Copy, Default)]
struct ExpandShrinkState {
    natural_size: Option<Size<Pixels>>,
}

impl ExpandShrink {
    pub(crate) fn new(id: impl Into<ElementId>, progress: f32, child: AnyElement) -> Self {
        Self::vertical(id, progress, ClipAlignment::End, child)
    }

    pub(crate) fn vertical(
        id: impl Into<ElementId>,
        progress: f32,
        align: ClipAlignment,
        child: AnyElement,
    ) -> Self {
        Self {
            id: id.into(),
            axis: ExpandAxis::Vertical,
            align,
            progress: progress.clamp(0.0, 1.0),
            child,
        }
    }

    pub(crate) fn horizontal(
        id: impl Into<ElementId>,
        progress: f32,
        align: ClipAlignment,
        child: AnyElement,
    ) -> Self {
        Self {
            id: id.into(),
            axis: ExpandAxis::Horizontal,
            align,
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
        let natural_size = window.with_element_state(
            global_id.expect("ExpandShrink must have an id"),
            |state: Option<ExpandShrinkState>, _| {
                let state = state.unwrap_or_default();
                (state.natural_size, state)
            },
        );
        let mut style = Style {
            display: Display::Flex,
            flex_direction: match self.axis {
                ExpandAxis::Vertical => FlexDirection::Column,
                ExpandAxis::Horizontal => FlexDirection::Row,
            },
            flex_shrink: 0.0,
            overflow: point(Overflow::Hidden, Overflow::Hidden),
            ..Style::default()
        };
        match self.axis {
            ExpandAxis::Vertical => {
                style.min_size.height = px(0.0).into();
                style.size.width = relative(1.0).into();
                if self.progress < 1.0 {
                    match natural_size.map(|size| size.height) {
                        None if self.progress > 0.0 => {}
                        None => style.size.height = px(0.0).into(),
                        Some(height) => style.size.height = (height * self.progress).into(),
                    }
                }
            }
            ExpandAxis::Horizontal => {
                style.min_size.width = px(0.0).into();
                if self.progress < 1.0 {
                    match natural_size.map(|size| size.width) {
                        None if self.progress > 0.0 => {}
                        None => style.size.width = px(0.0).into(),
                        Some(width) => style.size.width = (width * self.progress).into(),
                    }
                }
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
        let natural_size = window.layout_bounds(*child_layout_id).size;
        let has_nonzero_extent = match self.axis {
            ExpandAxis::Vertical => natural_size.height > px(0.0),
            ExpandAxis::Horizontal => natural_size.width > px(0.0),
        };
        let changed = window.with_element_state(
            global_id.expect("ExpandShrink must have an id"),
            |state: Option<ExpandShrinkState>, _| {
                let mut state = state.unwrap_or_default();
                let changed = if has_nonzero_extent || self.progress >= 1.0 {
                    let changed = state.natural_size != Some(natural_size);
                    state.natural_size = Some(natural_size);
                    changed
                } else {
                    false
                };
                (changed, state)
            },
        );
        if changed && self.progress > 0.0 && self.progress < 1.0 {
            window.request_animation_frame();
        }
        let offset = match (self.axis, self.align) {
            (ExpandAxis::Vertical, ClipAlignment::End) => {
                point(px(0.0), bounds.size.height - natural_size.height)
            }
            (ExpandAxis::Horizontal, ClipAlignment::End) => {
                point(bounds.size.width - natural_size.width, px(0.0))
            }
            (_, ClipAlignment::Start) => point(px(0.0), px(0.0)),
        };
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            window.with_element_offset(offset, |window| {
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
