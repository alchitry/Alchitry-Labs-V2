use gpui_kit::hsla;

use super::{
    MINIMAP_SCALE, MinimapGeometry, MinimapSource, MinimapState,
    model::{
        MinimapRowsKey, build_minimap_model, compute_row_runs, display_row_range, hsla_bits,
        minimap_run_span,
    },
    raster::{MINIMAP_INK_DENSITY, MinimapInkRect, MinimapRect, rasterize_minimap_bgra},
};

fn ink_rect(left: f64, top: f64, right: f64, bottom: f64, color: gpui_kit::Hsla) -> MinimapInkRect {
    MinimapInkRect {
        rect: MinimapRect {
            left,
            top,
            right,
            bottom,
        },
        color,
    }
}

fn pixel_at(bgra: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * width + x) * 4) as usize;
    [bgra[idx], bgra[idx + 1], bgra[idx + 2], bgra[idx + 3]]
}

#[test]
fn rasterizer_applies_density_to_a_full_device_pixel() {
    let bgra = rasterize_minimap_bgra(
        &[ink_rect(0.0, 0.0, 1.0, 1.0, hsla(0.0, 1.0, 0.5, 1.0))],
        1.0,
        1,
        0,
        1,
    )
    .unwrap();

    let [b, g, r, a] = pixel_at(&bgra, 1, 0, 0);
    assert_eq!((r, g, b), (255, 0, 0));
    assert!((f64::from(a) / 255.0 - MINIMAP_INK_DENSITY).abs() < 0.005);
}

#[test]
fn rasterizer_fills_adjacent_columns_with_identical_color() {
    let bgra = rasterize_minimap_bgra(
        &[ink_rect(0.0, 0.0, 2.0, 1.0, hsla(0.0, 1.0, 0.5, 1.0))],
        1.0,
        2,
        0,
        1,
    )
    .unwrap();

    assert_eq!(pixel_at(&bgra, 2, 0, 0), pixel_at(&bgra, 2, 1, 0));
    assert!(pixel_at(&bgra, 2, 0, 0)[3] > 0);
}

#[test]
fn rasterizer_softens_a_half_pixel_wide_run() {
    let bgra = rasterize_minimap_bgra(
        &[ink_rect(0.0, 0.0, 0.5, 1.0, hsla(0.0, 1.0, 0.5, 1.0))],
        1.0,
        1,
        0,
        1,
    )
    .unwrap();

    let [_, _, _, a] = pixel_at(&bgra, 1, 0, 0);
    assert!((f64::from(a) / 255.0 - MINIMAP_INK_DENSITY / 2.0).abs() < 0.005);
}

#[test]
fn rasterizer_aligns_pixels_at_high_dpi() {
    let bgra = rasterize_minimap_bgra(
        &[ink_rect(0.5, 1.0, 1.0, 1.5, hsla(0.0, 1.0, 0.5, 1.0))],
        2.0,
        4,
        0,
        4,
    )
    .unwrap();

    assert_eq!(pixel_at(&bgra, 4, 0, 2)[3], 0);
    assert!(pixel_at(&bgra, 4, 1, 2)[3] > 0);
    assert_eq!(pixel_at(&bgra, 4, 2, 2)[3], 0);
    assert_eq!(pixel_at(&bgra, 4, 1, 1)[3], 0);
    assert_eq!(pixel_at(&bgra, 4, 1, 3)[3], 0);
}

#[test]
fn rasterizer_mixes_overlapping_colors_and_caps_coverage() {
    let bgra = rasterize_minimap_bgra(
        &[
            ink_rect(0.0, 0.0, 1.0, 1.0, hsla(0.0, 1.0, 0.5, 1.0)),
            ink_rect(0.0, 0.0, 1.0, 1.0, hsla(2.0 / 3.0, 1.0, 0.5, 1.0)),
        ],
        1.0,
        1,
        0,
        1,
    )
    .unwrap();

    let [b, _, r, a] = pixel_at(&bgra, 1, 0, 0);
    assert!((f64::from(r) / 255.0 - 0.5).abs() < 0.01);
    assert!((f64::from(b) / 255.0 - 0.5).abs() < 0.01);
    assert!((f64::from(a) / 255.0 - MINIMAP_INK_DENSITY).abs() < 0.005);
}

#[test]
fn rasterizer_returns_none_for_empty_input_or_zero_scale() {
    assert!(rasterize_minimap_bgra(&[], 1.0, 1, 0, 1).is_none());
    assert!(
        rasterize_minimap_bgra(
            &[ink_rect(0.0, 0.0, 1.0, 1.0, hsla(0.0, 1.0, 0.5, 1.0))],
            0.0,
            1,
            0,
            1,
        )
        .is_none()
    );
}

#[test]
fn minimap_runs_follow_horizontal_scroll_and_clip_to_the_content_area() {
    assert_eq!(
        minimap_run_span(2.0, 5.0, 10.0, 0.08, 0.0, 3.0, 20.0),
        Some((4.6, 7.0))
    );
    assert_eq!(
        minimap_run_span(2.0, 5.0, 10.0, 0.08, -10.0, 3.0, 20.0),
        Some((3.8, 6.2))
    );
    assert_eq!(
        minimap_run_span(0.0, 3.0, 10.0, 0.08, -5.0, 3.0, 20.0),
        Some((3.0, 5.0))
    );
    assert_eq!(
        minimap_run_span(2.0, 5.0, 10.0, 0.08, -100.0, 3.0, 20.0),
        None
    );
}

#[test]
fn geometry_scales_and_tracks_the_editor_viewport() {
    let geometry = MinimapGeometry::new(100.0, 0.2, 10.0, 1000.0, 100.0, -450.0);
    assert_eq!(geometry.scale, 0.2);
    assert_eq!(geometry.line_px, 2.0);
    assert_eq!(geometry.slider, Some((40.0, 20.0)));
    assert_eq!(geometry.minimap_scroll, 50.0);
}

#[test]
fn geometry_keeps_scrollable_content_aligned_when_minimap_content_fits() {
    let geometry = MinimapGeometry::new(100.0, 0.2, 10.0, 300.0, 100.0, -100.0);
    assert_eq!(geometry.minimap_scroll, 0.0);
    assert_eq!(geometry.slider, Some((20.0, 20.0)));
}

#[test]
fn geometry_slider_reaches_the_end_of_the_minimap_content() {
    let geometry = MinimapGeometry::new(100.0, 0.2, 10.0, 1000.0, 100.0, -900.0);
    let (top, height) = geometry.slider.unwrap();
    assert_eq!(top + height, 100.0);
}

#[test]
fn geometry_has_no_slider_for_non_scrollable_or_empty_content() {
    assert_eq!(
        MinimapGeometry::new(100.0, 0.2, 10.0, 0.0, 100.0, 0.0).slider,
        None
    );
    assert_eq!(
        MinimapGeometry::new(100.0, 0.2, 10.0, 50.0, 100.0, 0.0).slider,
        None
    );
}

#[test]
fn y_to_scroll_mapping_round_trips_and_clamps_with_a_grab_offset() {
    let geometry = MinimapGeometry::new(100.0, 0.2, 10.0, 1000.0, 100.0, -450.0);
    let (slider_top, _) = geometry.slider.unwrap();
    let grab_offset = 5.0;
    assert_eq!(
        geometry.scroll_for_y(slider_top + grab_offset, grab_offset),
        -450.0
    );
    assert_eq!(geometry.scroll_for_y(-10.0, 10.0), 0.0);
    assert_eq!(geometry.scroll_for_y(110.0, 10.0), -900.0);
}

#[test]
fn minimap_rows_use_display_ranges_for_wrap_spacers_tabs_and_colors() {
    let foreground = hsla(0.0, 0.0, 0.5, 1.0);
    let keyword = hsla(0.1, 0.8, 0.5, 1.0);
    let model = build_minimap_model(
        " a\tb\n xyz",
        &[(1..2, keyword)],
        foreground,
        &[Some(0..3), Some(3..4), None, Some(5..9)],
        vec![0, 3],
    );

    assert_eq!(model.rows.len(), 4);
    assert_eq!(model.rows[0].len(), 1);
    assert_eq!(model.rows[1].len(), 1);
    assert_eq!(model.rows[2].len(), 0);
    assert_eq!(model.rows[3].len(), 1);
    assert_eq!(model.rows[0][0].color, keyword);
    assert_eq!(model.rows[1][0].color, foreground);
    assert_eq!(model.rows[3][0].color, foreground);
    assert_eq!(model.rows[0][0].start, 1.0);
    assert_eq!(model.rows[0][0].end, 2.0);
    assert_eq!(model.row_for_line(1), 3);
}

#[test]
fn ensure_source_caches_by_revision_and_foreground() {
    let mut state = MinimapState::default();
    let fg1 = hsla(0.0, 0.0, 0.9, 1.0);
    let fg2 = hsla(0.0, 0.0, 0.1, 1.0);
    let mut calls = 0usize;

    let first = state.ensure_source(1, fg1, || {
        calls += 1;
        ("abc\ndef".to_owned(), Vec::new())
    });
    let second = state.ensure_source(1, fg1, || {
        calls += 1;
        ("should not run".to_owned(), Vec::new())
    });
    assert_eq!(calls, 1);
    assert!(std::rc::Rc::ptr_eq(&first, &second));

    let third = state.ensure_source(2, fg1, || {
        calls += 1;
        ("updated".to_owned(), Vec::new())
    });
    assert_eq!(calls, 2);
    assert!(!std::rc::Rc::ptr_eq(&first, &third));

    let fourth = state.ensure_source(2, fg2, || {
        calls += 1;
        ("updated".to_owned(), Vec::new())
    });
    assert_eq!(calls, 3);
    assert!(!std::rc::Rc::ptr_eq(&third, &fourth));
}

#[test]
fn rasterizer_produces_identical_output_for_unsorted_rects() {
    let unsorted = rasterize_minimap_bgra(
        &[
            ink_rect(0.0, 5.0, 2.0, 6.0, hsla(0.3, 0.8, 0.5, 1.0)),
            ink_rect(0.0, 1.0, 2.0, 2.0, hsla(0.0, 0.8, 0.5, 1.0)),
            ink_rect(1.0, 1.0, 3.0, 2.0, hsla(0.6, 0.8, 0.5, 1.0)),
        ],
        1.0,
        4,
        0,
        8,
    );
    let sorted = rasterize_minimap_bgra(
        &[
            ink_rect(0.0, 1.0, 2.0, 2.0, hsla(0.0, 0.8, 0.5, 1.0)),
            ink_rect(1.0, 1.0, 3.0, 2.0, hsla(0.6, 0.8, 0.5, 1.0)),
            ink_rect(0.0, 5.0, 2.0, 6.0, hsla(0.3, 0.8, 0.5, 1.0)),
        ],
        1.0,
        4,
        0,
        8,
    );
    assert_eq!(unsorted, sorted);
}

#[test]
fn rasterizer_dense_hidpi_tile_completes_quickly() {
    let color_a = hsla(0.5, 0.8, 0.5, 1.0);
    let color_b = hsla(0.1, 0.8, 0.5, 1.0);
    let mut dense = Vec::with_capacity(500 * 10);
    let line_px = 20.0 * MINIMAP_SCALE;
    for row in 0..500 {
        let y = row as f64 * line_px;
        for token in 0..10 {
            let left = 3.0 + token as f64 * 7.5;
            dense.push(ink_rect(
                left,
                y + line_px * 0.2,
                left + 6.0,
                y + line_px * 0.8,
                if token % 2 == 0 { color_a } else { color_b },
            ));
        }
    }
    #[cfg(not(debug_assertions))]
    let start = std::time::Instant::now();
    let tile = rasterize_minimap_bgra(&dense, 2.0, 180, 0, 256);
    assert!(tile.is_some());
    #[cfg(not(debug_assertions))]
    {
        let elapsed = start.elapsed();
        assert!(
            elapsed < std::time::Duration::from_millis(250),
            "rasterizing dense HiDPI minimap tile took too long: {elapsed:?}"
        );
    }
}

#[gpui_kit::test]
fn vertical_scrolling_reuses_cached_minimap_tiles(cx: &mut gpui_kit::TestAppContext) {
    let mut text = String::new();
    for i in 0..1_200 {
        text.push_str(&format!("sig line_{i:04} = 8hAA;\n"));
    }
    let fg = hsla(0.0, 0.0, 1.0, 1.0);
    let source = MinimapSource::new(1, text.clone(), Vec::new(), fg);
    cx.update(|cx| {
        let mut map = gpui_kit::base::input::DisplayMap::new(
            gpui_kit::font("Ubuntu Mono"),
            gpui_kit::px(20.0),
            None,
        );
        let rope = gpui_kit::base::input::Rope::from(text.as_str());
        map.set_text(&rope, cx);
        let row_count = map.display_row_count();
        let mut state = MinimapState::default();
        let mut evicted = Vec::new();
        let geom0 = MinimapGeometry::new(
            400.0,
            MINIMAP_SCALE,
            30.0,
            row_count as f64 * 30.0,
            400.0,
            0.0,
        );
        let (_, tiles0) = state.ensure_visible_tiles(
            &source,
            &map,
            true,
            map.version(),
            row_count,
            geom0,
            10.0,
            0.0,
            100.0,
            400.0,
            2.0,
            &mut evicted,
        );
        assert!(!tiles0.is_empty());
        let first_id = tiles0[0].image.as_ref().unwrap().id;

        // Scrolling slightly in document space must reuse the exact same RenderImage tile.
        let geom1 = MinimapGeometry::new(
            400.0,
            MINIMAP_SCALE,
            30.0,
            row_count as f64 * 30.0,
            400.0,
            -300.0,
        );
        let (_, tiles1) = state.ensure_visible_tiles(
            &source,
            &map,
            true,
            map.version(),
            row_count,
            geom1,
            10.0,
            0.0,
            100.0,
            400.0,
            2.0,
            &mut evicted,
        );
        assert_eq!(tiles1[0].image.as_ref().unwrap().id, first_id);
        assert!(evicted.is_empty());

        // Editing the DisplayMap while MinimapSource is waiting for its debounced refresh
        // (`use_display_map == false`) must reuse existing cached tiles with zero re-rasterization.
        let edited_text = format!("{text}\n// typed line\n");
        let edited_rope = gpui_kit::base::input::Rope::from(edited_text.as_str());
        map.set_text(&edited_rope, cx);
        let (_, tiles2) = state.ensure_visible_tiles(
            &source,
            &map,
            false,
            map.version(),
            source.line_ranges.len(),
            geom1,
            10.0,
            0.0,
            100.0,
            400.0,
            2.0,
            &mut evicted,
        );
        assert_eq!(tiles2[0].image.as_ref().unwrap().id, first_id);
        assert!(evicted.is_empty());
    });
}

#[gpui_kit::test]
fn display_row_range_partitions_wrapped_lines_accurately(cx: &mut gpui_kit::TestAppContext) {
    let mut text = String::new();
    for i in 0..100 {
        text.push_str(&format!(
            "line {i:03} with enough words to soft-wrap across multiple display rows inside a narrow editor\n"
        ));
    }
    text.push_str("final line");

    let source = MinimapSource::new(1, text.clone(), Vec::new(), hsla(0.0, 0.0, 1.0, 1.0));
    let (display_row_count, reconstructed) = cx.update(|cx| {
        let mut map = gpui_kit::base::input::DisplayMap::new(
            gpui_kit::font("Ubuntu Mono"),
            gpui_kit::px(14.0),
            Some(gpui_kit::px(180.0)),
        );
        let rope = gpui_kit::base::input::Rope::from(text.as_str());
        map.set_text(&rope, cx);
        let count = map.display_row_count();
        assert!(
            count > source.line_ranges.len(),
            "expected lines to wrap into more display rows than buffer lines"
        );
        let mut by_line: Vec<String> = vec![String::new(); source.line_ranges.len()];
        for row in 0..count {
            let range = display_row_range(row, &source, &map)
                .expect("valid display row range")
                .expect("no spacer rows");
            let line = map.display_row_to_buffer_line(row);
            by_line[line].push_str(&source.text[range]);
        }
        (count, by_line.join("\n"))
    });
    assert!(display_row_count > 100);
    assert_eq!(reconstructed, text);
}

#[gpui_kit::test]
fn sync_visible_rows_slides_window_and_invalidates_on_rewrap(cx: &mut gpui_kit::TestAppContext) {
    let mut text = String::new();
    for i in 0..40 {
        text.push_str(&format!("line_{i:02} alpha beta gamma delta epsilon\n"));
    }
    let fg = hsla(0.0, 0.0, 1.0, 1.0);
    let source = MinimapSource::new(1, text.clone(), Vec::new(), fg);
    cx.update(|cx| {
        let mut map = gpui_kit::base::input::DisplayMap::new(
            gpui_kit::font("Ubuntu Mono"),
            gpui_kit::px(14.0),
            Some(gpui_kit::px(160.0)),
        );
        let rope = gpui_kit::base::input::Rope::from(text.as_str());
        map.set_text(&rope, cx);
        let count = map.display_row_count();
        assert!(count >= 40);

        let mut state = MinimapState::default();
        let make_key = |m: &gpui_kit::base::input::DisplayMap| MinimapRowsKey {
            revision: 1,
            foreground: hsla_bits(fg),
            use_display_map: true,
            display_map_version: m.version(),
            display_row_count: m.display_row_count(),
        };

        let key = make_key(&map);
        let expected_row = |row: usize, m: &gpui_kit::base::input::DisplayMap| {
            let mut span_index = 0;
            let mut last_offset = usize::MAX;
            compute_row_runs(row, &source, m, true, &mut span_index, &mut last_offset)
        };

        for window in [5..15, 10..20, 7..17, 25..35] {
            state.sync_visible_rows(key, window.clone(), &source, &map, true);
            assert_eq!(state.cached_rows_start, window.start);
            assert_eq!(state.cached_rows.len(), window.len());
            for (offset, row) in window.enumerate() {
                assert_eq!(state.cached_rows[offset], expected_row(row, &map));
            }
        }

        // Rewrap to a different width and verify cache invalidation updates rows.
        map.on_layout_changed(Some(gpui_kit::px(90.0)), cx);
        let new_key = make_key(&map);
        assert_ne!(new_key, key);
        state.sync_visible_rows(new_key, 0..10, &source, &map, true);
        assert_eq!(state.cached_rows_start, 0);
        assert_eq!(state.cached_rows.len(), 10);
        for (row, actual) in state.cached_rows.iter().enumerate() {
            assert_eq!(actual, &expected_row(row, &map));
        }
    });
}
