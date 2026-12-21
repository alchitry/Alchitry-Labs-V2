use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MinimapGeometry {
    pub(crate) area_height: f64,
    pub(crate) line_px: f64,
    pub(crate) scale: f64,
    pub(crate) content_height: f64,
    pub(crate) viewport_height: f64,
    pub(crate) max_editor_scroll: f64,
    pub(crate) minimap_scroll: f64,
    pub(crate) slider: Option<(f64, f64)>,
}

impl MinimapGeometry {
    pub(crate) fn new(
        area_height: f64,
        scale: f64,
        line_height: f64,
        content_height: f64,
        viewport_height: f64,
        scroll_y: f64,
    ) -> Self {
        let area_height = area_height.max(0.0);
        let scale = scale.max(0.0);
        let line_px = line_height.max(0.0) * scale;
        let content_height = content_height.max(0.0);
        let viewport_height = viewport_height.max(0.0);
        let max_editor_scroll = (content_height - viewport_height).max(0.0);
        let scroll_fraction = if max_editor_scroll > 0.0 {
            (-scroll_y / max_editor_scroll).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let minimap_content_height = content_height * scale;
        let max_minimap_scroll = (minimap_content_height - area_height).max(0.0);
        let minimap_scroll = scroll_fraction * max_minimap_scroll;
        let slider = (max_editor_scroll > 0.0 && area_height > 0.0).then(|| {
            let height = (viewport_height * scale).min(area_height);
            let top =
                (-scroll_y * scale - minimap_scroll).clamp(0.0, (area_height - height).max(0.0));
            (top, height)
        });

        Self {
            area_height,
            line_px,
            scale,
            content_height,
            viewport_height,
            max_editor_scroll,
            minimap_scroll,
            slider,
        }
    }

    pub(crate) fn scroll_for_y(self, y: f64, grab_offset: f64) -> f64 {
        let Some(_) = self.slider else {
            return 0.0;
        };
        let max_minimap_scroll = (self.content_height * self.scale - self.area_height).max(0.0);
        let travel = (self.max_editor_scroll * self.scale - max_minimap_scroll).max(0.0);
        let top = (y - grab_offset).clamp(0.0, travel);
        let scroll = if travel > 0.0 {
            top / travel * self.max_editor_scroll
        } else {
            0.0
        };
        -scroll
    }

    pub(super) fn visible_rows(self, row_count: usize) -> Range<usize> {
        if self.line_px <= 0.0 || self.area_height <= 0.0 {
            return 0..0;
        }
        let start = (self.minimap_scroll / self.line_px).floor().max(0.0) as usize;
        let end = ((self.minimap_scroll + self.area_height) / self.line_px)
            .ceil()
            .min(row_count as f64) as usize;
        start.min(row_count)..end.max(start.min(row_count))
    }
}
