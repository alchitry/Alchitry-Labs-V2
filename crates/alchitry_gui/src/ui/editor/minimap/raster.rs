use std::sync::Arc;

use gpui_kit::{Hsla, RenderImage, Rgba};

use super::model::MinimapRowsKey;

pub(super) const MINIMAP_INK_TOP: f64 = 0.2;
pub(super) const MINIMAP_INK_BOTTOM: f64 = 0.8;
pub(super) const MINIMAP_INK_DENSITY: f64 = 0.55;
pub(super) const TILE_DEVICE_HEIGHT: i64 = 256;
pub(super) const TILE_CACHE_CAPACITY: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MinimapTileCacheKey {
    pub(super) rows_key: MinimapRowsKey,
    pub(super) pixel_width: u32,
    pub(super) scale_factor_bits: u64,
    pub(super) line_px_bits: u64,
    pub(super) char_advance_bits: u64,
    pub(super) scroll_x_bits: u64,
}

#[derive(Clone)]
pub(super) struct CachedTile {
    pub(super) dev_top: i64,
    pub(super) dev_height: u32,
    pub(super) image: Option<Arc<RenderImage>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct MinimapRect {
    pub(super) left: f64,
    pub(super) top: f64,
    pub(super) right: f64,
    pub(super) bottom: f64,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct MinimapInkRect {
    pub(super) rect: MinimapRect,
    pub(super) color: Hsla,
}

#[derive(Clone, Copy, Default)]
struct MinimapPixelAccumulation {
    red: f64,
    green: f64,
    blue: f64,
    coverage: f64,
    alpha: f64,
}

struct ClippedInkRect {
    rect: MinimapRect,
    color: Rgba,
    first_y: i64,
    end_y: i64,
    first_x: i64,
    end_x: i64,
}

pub(super) fn rasterize_minimap_bgra(
    rects: &[MinimapInkRect],
    scale_factor: f64,
    pixel_width: u32,
    dev_top: i64,
    dev_height: u32,
) -> Option<Vec<u8>> {
    if !scale_factor.is_finite() || scale_factor <= 0.0 || pixel_width == 0 || dev_height == 0 {
        return None;
    }

    let min_x = 0i64;
    let max_x = i64::from(pixel_width);
    let min_y = dev_top;
    let max_y = dev_top + i64::from(dev_height);
    let clip = MinimapRect {
        left: 0.0,
        top: min_y as f64 / scale_factor,
        right: max_x as f64 / scale_factor,
        bottom: max_y as f64 / scale_factor,
    };

    let mut clipped_rects = Vec::with_capacity(rects.len());
    let mut sorted = true;
    let mut prev_first_y = i64::MIN;
    for ink in rects {
        let rect = ink.rect;
        if ![rect.left, rect.top, rect.right, rect.bottom]
            .into_iter()
            .all(f64::is_finite)
        {
            continue;
        }
        let clipped = MinimapRect {
            left: rect.left.max(clip.left),
            top: rect.top.max(clip.top),
            right: rect.right.min(clip.right),
            bottom: rect.bottom.min(clip.bottom),
        };
        if clipped.right <= clipped.left || clipped.bottom <= clipped.top {
            continue;
        }
        let first_y = ((clipped.top * scale_factor).floor() as i64).max(min_y);
        let end_y = ((clipped.bottom * scale_factor).ceil() as i64).min(max_y);
        let first_x = ((clipped.left * scale_factor).floor() as i64).max(min_x);
        let end_x = ((clipped.right * scale_factor).ceil() as i64).min(max_x);
        if first_y >= end_y || first_x >= end_x {
            continue;
        }
        if first_y < prev_first_y {
            sorted = false;
        }
        prev_first_y = first_y;
        clipped_rects.push(ClippedInkRect {
            rect: clipped,
            color: ink.color.to_rgb(),
            first_y,
            end_y,
            first_x,
            end_x,
        });
    }

    if clipped_rects.is_empty() {
        return None;
    }
    if !sorted {
        clipped_rects.sort_by_key(|item| item.first_y);
    }

    let width = pixel_width as usize;
    let height = dev_height as usize;
    let mut bgra = vec![0u8; width * height * 4];
    let mut pixels = vec![MinimapPixelAccumulation::default(); width];
    let mut active: Vec<usize> = Vec::new();
    let mut next_rect = 0usize;
    let mut pixel_y = min_y;
    let mut any_ink = false;

    while pixel_y < max_y {
        if active.is_empty() {
            if next_rect >= clipped_rects.len() {
                break;
            }
            pixel_y = pixel_y.max(clipped_rects[next_rect].first_y);
            if pixel_y >= max_y {
                break;
            }
        }
        while next_rect < clipped_rects.len() && clipped_rects[next_rect].first_y <= pixel_y {
            if clipped_rects[next_rect].end_y > pixel_y {
                active.push(next_rect);
            }
            next_rect += 1;
        }
        if active.is_empty() {
            pixel_y += 1;
            continue;
        }

        let pixel_top = pixel_y as f64 / scale_factor;
        let pixel_bottom = (pixel_y + 1) as f64 / scale_factor;
        let mut min_touched = width;
        let mut max_touched = 0usize;

        for &rect_idx in &active {
            let item = &clipped_rects[rect_idx];
            let rect = item.rect;
            let overlap_top = rect.top.max(pixel_top);
            let overlap_bottom = rect.bottom.min(pixel_bottom);
            if overlap_bottom <= overlap_top {
                continue;
            }
            let color = item.color;
            let y_coverage = (overlap_bottom - overlap_top) * scale_factor;
            let alpha_clamped = f64::from(color.a.clamp(0.0, 1.0));
            let r = f64::from(color.r);
            let g = f64::from(color.g);
            let b = f64::from(color.b);
            let start_col = item.first_x as usize;
            let end_col = item.end_x as usize;
            min_touched = min_touched.min(start_col);
            max_touched = max_touched.max(end_col);

            for pixel_x in item.first_x..item.end_x {
                let pixel_left = pixel_x as f64 / scale_factor;
                let pixel_right = (pixel_x + 1) as f64 / scale_factor;
                let overlap_left = rect.left.max(pixel_left);
                let overlap_right = rect.right.min(pixel_right);
                if overlap_right <= overlap_left {
                    continue;
                }

                let coverage =
                    ((overlap_right - overlap_left) * scale_factor * y_coverage).clamp(0.0, 1.0);
                let weight = coverage * alpha_clamped;
                let pixel = &mut pixels[pixel_x as usize];
                pixel.red += r * weight;
                pixel.green += g * weight;
                pixel.blue += b * weight;
                pixel.coverage += coverage;
                pixel.alpha += weight;
            }
        }

        if min_touched < max_touched {
            let row_offset = ((pixel_y - min_y) as usize) * width * 4;
            for (offset, slot) in pixels[min_touched..max_touched].iter_mut().enumerate() {
                let pixel = std::mem::take(slot);
                if pixel.alpha <= 0.0 {
                    continue;
                }
                let alpha = (pixel.coverage.min(1.0)
                    * (pixel.alpha / pixel.coverage)
                    * MINIMAP_INK_DENSITY)
                    .clamp(0.0, 1.0);
                let channel = |value: f64| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
                let a = channel(alpha);
                if a == 0 {
                    continue;
                }
                any_ink = true;
                let dst = row_offset + (min_touched + offset) * 4;
                // RenderImage stores straight (un-premultiplied) BGRA8 pixels.
                bgra[dst] = channel(pixel.blue / pixel.alpha);
                bgra[dst + 1] = channel(pixel.green / pixel.alpha);
                bgra[dst + 2] = channel(pixel.red / pixel.alpha);
                bgra[dst + 3] = a;
            }
        }

        let next_y = pixel_y + 1;
        active.retain(|&idx| clipped_rects[idx].end_y > next_y);
        pixel_y = next_y;
    }

    any_ink.then_some(bgra)
}

pub(super) fn rasterize_minimap_tile(
    rects: &[MinimapInkRect],
    scale_factor: f64,
    pixel_width: u32,
    dev_top: i64,
    dev_height: u32,
) -> Option<Arc<RenderImage>> {
    let bgra = rasterize_minimap_bgra(rects, scale_factor, pixel_width, dev_top, dev_height)?;
    let buffer = image::RgbaImage::from_raw(pixel_width, dev_height, bgra)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
}
