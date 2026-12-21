use std::rc::Rc;

use gpui_kit::{
    AnyElement, App, Bounds, Element, ElementId, Entity, GlobalElementId, Hitbox, HitboxBehavior,
    Hsla, InspectorElementId, IntoElement, LayoutId, Window,
    base::input::InputEditorStyle,
    component::input::EditorState,
    fill, point, size,
};

use super::smooth_scroll::{SmoothEditorScroll, can_scroll_vertically};

pub(crate) type LineBands = Rc<dyn Fn(&App) -> Vec<(usize, Hsla)>>;
pub(crate) type ScrollabilityChanged = Rc<dyn Fn(bool, &mut Window, &mut App)>;
pub(crate) type EditorStyle = Rc<dyn Fn(&App) -> InputEditorStyle>;

pub(crate) struct EditorChrome {
    editor: Entity<EditorState>,
    smooth: SmoothEditorScroll,
    line_bands: Option<LineBands>,
    on_scrollability: Option<ScrollabilityChanged>,
    editor_style: Option<EditorStyle>,
    child: AnyElement,
}

impl EditorChrome {
    pub(crate) fn new(
        editor: &Entity<EditorState>,
        smooth: &SmoothEditorScroll,
        child: impl IntoElement,
    ) -> Self {
        Self {
            editor: editor.clone(),
            smooth: smooth.clone(),
            line_bands: None,
            on_scrollability: None,
            editor_style: None,
            child: child.into_any_element(),
        }
    }

    pub(crate) fn line_bands(mut self, line_bands: LineBands) -> Self {
        self.line_bands = Some(line_bands);
        self
    }

    pub(crate) fn on_scrollability(mut self, callback: ScrollabilityChanged) -> Self {
        self.on_scrollability = Some(callback);
        self
    }

    pub(crate) fn editor_style(mut self, editor_style: EditorStyle) -> Self {
        self.editor_style = Some(editor_style);
        self
    }
}

impl Element for EditorChrome {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<gpui_kit::Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        if let Some(editor_style) = &self.editor_style {
            let editor_style = editor_style(cx);
            self.editor
                .update(cx, |state, _| state.set_editor_style(editor_style));
        }
        self.child.prepaint(window, cx);
        self.smooth.clear_pending_prepaint();
        if let Some(on_scrollability) = &self.on_scrollability {
            let editor = self.editor.read(cx);
            let viewport_height = f64::from(f32::from(editor.input_bounds().size.height));
            on_scrollability(
                can_scroll_vertically(editor.content_height_f64(), viewport_height),
                window,
                cx,
            );
        }
        hitbox
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<gpui_kit::Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(line_bands) = &self.line_bands {
            let editor = self.editor.read(cx);
            for (row, color) in line_bands(cx) {
                if let Some(row_bounds) = editor.row_bounds(row) {
                    for extension in band_side_strips_array(bounds, row_bounds)
                        .into_iter()
                        .flatten()
                    {
                        window.paint_quad(fill(extension, color));
                    }
                }
            }
        }
        self.child.paint(window, cx);
    }
}

fn band_side_strips_array(
    outer: Bounds<gpui_kit::Pixels>,
    row_bounds: Bounds<gpui_kit::Pixels>,
) -> [Option<Bounds<gpui_kit::Pixels>>; 2] {
    let visible_top = row_bounds.top().max(outer.top());
    let visible_bottom = row_bounds.bottom().min(outer.bottom());
    if visible_bottom <= visible_top
        || row_bounds.right() <= outer.left()
        || row_bounds.left() >= outer.right()
    {
        return [None, None];
    }

    let left = outer.left();
    let right = outer.right();
    let row_left = row_bounds.left().clamp(left, right);
    let row_right = row_bounds.right().clamp(left, right);
    let height = visible_bottom - visible_top;

    let left_strip = (row_left > left).then(|| {
        Bounds::new(point(left, visible_top), size(row_left - left, height))
    });
    let right_strip = (row_right < right).then(|| {
        Bounds::new(
            point(row_right, visible_top),
            size(right - row_right, height),
        )
    });
    [left_strip, right_strip]
}

#[cfg(test)]
pub(crate) fn band_side_strips(
    outer: Bounds<gpui_kit::Pixels>,
    row_bounds: Bounds<gpui_kit::Pixels>,
) -> Vec<Bounds<gpui_kit::Pixels>> {
    band_side_strips_array(outer, row_bounds)
        .into_iter()
        .flatten()
        .collect()
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Bounds, point, px, size};

    use super::band_side_strips;

    #[test]
    fn line_band_side_strips_fill_editor_edges_without_top_extension() {
        let outer = Bounds::new(point(px(10.), px(20.)), size(px(300.), px(200.)));
        let row = Bounds::new(point(px(40.), px(28.)), size(px(200.), px(18.)));

        let strips = band_side_strips(outer, row);
        assert_eq!(strips.len(), 2);
        assert!(strips.iter().any(|bounds| {
            bounds.left() == outer.left() && bounds.right() == px(40.) && bounds.top() == px(28.)
        }));
        assert!(strips.iter().any(|bounds| {
            bounds.left() == px(240.) && bounds.right() == outer.right() && bounds.top() == px(28.)
        }));
        assert!(strips.iter().all(|bounds| bounds.top() >= row.top()));
    }

    #[test]
    fn line_band_side_strips_skip_zero_width_and_out_of_bounds_rows() {
        let outer = Bounds::new(point(px(10.), px(20.)), size(px(300.), px(200.)));
        let zero_width = Bounds::new(point(px(10.), px(48.)), size(px(0.), px(18.)));
        let out_of_bounds = Bounds::new(point(px(40.), px(240.)), size(px(200.), px(18.)));

        assert!(band_side_strips(outer, zero_width).is_empty());
        assert!(band_side_strips(outer, out_of_bounds).is_empty());
    }
}
