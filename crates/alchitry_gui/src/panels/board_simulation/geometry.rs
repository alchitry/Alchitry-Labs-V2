use alchitry_boards::{Board, ConverterVersion};
use gpui_kit::{Bounds, Pixels, point, px, size};

/// Axis-aligned rectangle in a board SVG's native `viewBox` coordinate space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SvgRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl SvgRect {
    pub(crate) const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub(crate) fn contains(self, px_x: f32, px_y: f32) -> bool {
        px_x >= self.x
            && px_x <= self.x + self.width
            && px_y >= self.y
            && px_y <= self.y + self.height
    }

    pub(crate) fn to_bounds(self, board_bounds: Bounds<Pixels>, sx: f32, sy: f32) -> Bounds<Pixels> {
        let ox = f32::from(board_bounds.origin.x);
        let oy = f32::from(board_bounds.origin.y);
        Bounds::new(
            point(px(ox + self.x * sx), px(oy + self.y * sy)),
            size(px(self.width * sx), px(self.height * sy)),
        )
    }
}

/// Interactive push button geometry in SVG `viewBox` coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ButtonSpec {
    pub hit_rect: SvgRect,
    pub press_cx: f32,
    pub press_cy: f32,
    pub press_r: f32,
}

impl ButtonSpec {
    pub(crate) const fn new(
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        press_cx: f32,
        press_cy: f32,
        press_r: f32,
    ) -> Self {
        Self {
            hit_rect: SvgRect::new(x, y, width, height),
            press_cx,
            press_cy,
            press_r,
        }
    }
}

/// Vector path operation for rendering 7-segment display shapes without rasterizing extra SVGs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PathOp {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    CubicTo {
        c1x: f32,
        c1y: f32,
        c2x: f32,
        c2y: f32,
        x: f32,
        y: f32,
    },
    Close,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct IoVisualSpec {
    pub asset_path: &'static str,
    pub label: &'static str,
    pub leds: [[SvgRect; 8]; 3],
    pub dips: [[SvgRect; 8]; 3],
    pub buttons: [ButtonSpec; 5],
    /// Origin offset `(dx, dy)` in SVG coordinates for each digit (0 = rightmost, 3 = leftmost).
    pub digit_origins: [(f32, f32); 4],
    /// Exact vector shapes for segments 0..7 (A, B, C, D, E, F, G, DP).
    pub segments: [&'static [PathOp]; 8],
    /// Corner radius for LED quads in SVG coordinates.
    pub led_corner_radius: f32,
    /// Blur radius for LED glow in SVG coordinates.
    pub led_glow_radius: f32,
    /// Stroke width for 7-segment glow halo in SVG coordinates.
    pub seg_glow_width: f32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct BoardVisualSpec {
    pub asset_path: &'static str,
    pub view_width: f32,
    pub view_height: f32,
    pub leds: [SvgRect; 8],
    pub done_led: SvgRect,
    pub reset_button: ButtonSpec,
    pub io_spec: &'static IoVisualSpec,
    pub led_corner_radius: f32,
    pub led_glow_radius: f32,
    pub board_corner_radius: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BoardHitTarget {
    ResetButton,
    IoButton(usize),
    IoDip(usize, usize),
}

impl BoardVisualSpec {
    pub(crate) fn for_board(
        board: Option<Board>,
        io_version: Option<ConverterVersion>,
    ) -> &'static Self {
        match board {
            Some(Board::Au | Board::AuPlus) => &AU_V1_SPEC,
            Some(Board::Cu) => &CU_V1_SPEC,
            Some(Board::AuV2T35 | Board::AuV2T50) => &AU_V2_SPEC,
            Some(Board::CuV2) => &CU_V2_SPEC,
            Some(Board::PtV2T100 | Board::PtV2T200) => &PT_V2_SPEC,
            None => match io_version {
                Some(ConverterVersion::V1) => &AU_V1_SPEC,
                _ => &AU_V2_SPEC,
            },
        }
    }

    pub(crate) fn hit_test(&self, svg_x: f32, svg_y: f32, has_io: bool) -> Option<BoardHitTarget> {
        if has_io {
            for (idx, button) in self.io_spec.buttons.iter().enumerate() {
                if button.hit_rect.contains(svg_x, svg_y) {
                    return Some(BoardHitTarget::IoButton(idx));
                }
            }
            for (bank, bank_dips) in self.io_spec.dips.iter().enumerate() {
                for (bit, rect) in bank_dips.iter().enumerate() {
                    // Expand DIP hit target slightly horizontally for effortless clicking while
                    // staying strictly non-overlapping (pitch is 1.3mm V1 / 10.8 V2).
                    let pad = rect.width * 0.22;
                    let expanded = SvgRect::new(
                        rect.x - pad,
                        rect.y - pad,
                        rect.width + pad * 2.0,
                        rect.height + pad * 2.0,
                    );
                    if expanded.contains(svg_x, svg_y) {
                        return Some(BoardHitTarget::IoDip(bank, bit));
                    }
                }
            }
        }
        if self.reset_button.hit_rect.contains(svg_x, svg_y) {
            return Some(BoardHitTarget::ResetButton);
        }
        None
    }
}

/// Computes the largest aspect-preserving board rectangle centered inside `container`.
pub(crate) fn fit_board_rect(
    container: Bounds<Pixels>,
    view_width: f32,
    view_height: f32,
    padding_px: f32,
) -> Bounds<Pixels> {
    let avail_w = (f32::from(container.size.width) - padding_px * 2.0).max(1.0);
    let avail_h = (f32::from(container.size.height) - padding_px * 2.0).max(1.0);
    let scale = (avail_w / view_width).min(avail_h / view_height);
    let width = view_width * scale;
    let height = view_height * scale;
    let x = f32::from(container.origin.x) + (f32::from(container.size.width) - width) * 0.5;
    let y = f32::from(container.origin.y) + (f32::from(container.size.height) - height) * 0.5;
    Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
}

const fn make_led_column(x: f32, y0: f32, dy: f32, w: f32, h: f32) -> [SvgRect; 8] {
    [
        SvgRect::new(x, y0 + dy * 0.0, w, h),
        SvgRect::new(x, y0 + dy * 1.0, w, h),
        SvgRect::new(x, y0 + dy * 2.0, w, h),
        SvgRect::new(x, y0 + dy * 3.0, w, h),
        SvgRect::new(x, y0 + dy * 4.0, w, h),
        SvgRect::new(x, y0 + dy * 5.0, w, h),
        SvgRect::new(x, y0 + dy * 6.0, w, h),
        SvgRect::new(x, y0 + dy * 7.0, w, h),
    ]
}

const fn make_row_8(x0: f32, dx: f32, y: f32, w: f32, h: f32) -> [SvgRect; 8] {
    [
        SvgRect::new(x0 + dx * 0.0, y, w, h),
        SvgRect::new(x0 + dx * 1.0, y, w, h),
        SvgRect::new(x0 + dx * 2.0, y, w, h),
        SvgRect::new(x0 + dx * 3.0, y, w, h),
        SvgRect::new(x0 + dx * 4.0, y, w, h),
        SvgRect::new(x0 + dx * 5.0, y, w, h),
        SvgRect::new(x0 + dx * 6.0, y, w, h),
        SvgRect::new(x0 + dx * 7.0, y, w, h),
    ]
}

// -----------------------------------------------------------------------------
// V1 Board & Io Geometry (viewBox 0 0 65 45)
// -----------------------------------------------------------------------------

const V1_VIEW_W: f32 = 65.0;
const V1_VIEW_H: f32 = 45.0;

const V1_LEDS: [SvgRect; 8] = make_led_column(61.089, 10.366, 2.0, 1.820, 1.268);
const V1_DONE_LED: SvgRect = SvgRect::new(2.089, 26.866, 1.820, 1.268);
const V1_RESET_BUTTON: ButtonSpec =
    ButtonSpec::new(59.080, 30.125, 4.838, 4.750, 61.499, 32.500, 1.1775);

pub(crate) static AU_V1_SPEC: BoardVisualSpec = BoardVisualSpec {
    asset_path: "alchitry/boards/au.svg",
    view_width: V1_VIEW_W,
    view_height: V1_VIEW_H,
    leds: V1_LEDS,
    done_led: V1_DONE_LED,
    reset_button: V1_RESET_BUTTON,
    io_spec: &IO_V1_SPEC,
    led_corner_radius: 0.3,
    led_glow_radius: 0.45,
    board_corner_radius: 1.5,
};

pub(crate) static CU_V1_SPEC: BoardVisualSpec = BoardVisualSpec {
    asset_path: "alchitry/boards/cu.svg",
    view_width: V1_VIEW_W,
    view_height: V1_VIEW_H,
    leds: V1_LEDS,
    done_led: V1_DONE_LED,
    reset_button: V1_RESET_BUTTON,
    io_spec: &IO_V1_SPEC,
    led_corner_radius: 0.3,
    led_glow_radius: 0.45,
    board_corner_radius: 1.5,
};

pub(crate) static IO_V1_SPEC: IoVisualSpec = IoVisualSpec {
    asset_path: "alchitry/boards/io.svg",
    label: "Io V1",
    leds: [
        make_row_8(54.366, -2.0, 24.841, 1.268, 1.820),
        make_row_8(36.371, -2.0, 24.841, 1.268, 1.820),
        make_row_8(18.376, -2.0, 24.841, 1.268, 1.820),
    ],
    dips: [
        make_row_8(52.150, -1.3, 33.900, 0.800, 3.200),
        make_row_8(34.150, -1.3, 33.900, 0.800, 3.200),
        make_row_8(16.150, -1.3, 33.900, 0.800, 3.200),
    ],
    buttons: [
        // 0: Up, 1: Center, 2: Down, 3: Left, 4: Right
        ButtonSpec::new(46.125, 3.581, 4.750, 4.838, 48.500, 6.000, 1.156),
        ButtonSpec::new(46.125, 10.081, 4.750, 4.838, 48.500, 12.500, 1.156),
        ButtonSpec::new(46.125, 16.581, 4.750, 4.838, 48.500, 19.000, 1.156),
        ButtonSpec::new(39.581, 10.125, 4.838, 4.750, 42.000, 12.500, 1.1775),
        ButtonSpec::new(52.581, 10.125, 4.838, 4.750, 55.000, 12.500, 1.1775),
    ],
    digit_origins: [(29.0, 10.5), (21.25, 10.5), (13.5, 10.5), (5.75, 10.5)],
    segments: [
        V1_SEG_0, V1_SEG_1, V1_SEG_2, V1_SEG_3, V1_SEG_4, V1_SEG_5, V1_SEG_6, V1_SEG_7,
    ],
    led_corner_radius: 0.3,
    led_glow_radius: 0.45,
    seg_glow_width: 0.32,
};

// Exact V1 7-segment paths in local (7.5 x 10.0) digit space (extracted from io_0..7.svg).
const V1_SEG_0: &[PathOp] = &[
    PathOp::MoveTo(6.063135, 1.123313),
    PathOp::LineTo(2.964422, 1.123313),
    PathOp::CubicTo {
        c1x: 2.783160,
        c1y: 1.123010,
        c2x: 2.648376,
        c2y: 1.301209,
        x: 2.762055,
        y: 1.435345,
    },
    PathOp::LineTo(3.214826, 1.985206),
    PathOp::LineTo(5.328083, 1.985206),
    PathOp::LineTo(6.121786, 1.337189),
    PathOp::CubicTo {
        c1x: 6.196626,
        c1y: 1.276389,
        c2x: 6.168156,
        c2y: 1.124570,
        x: 6.063135,
        y: 1.123313,
    },
    PathOp::Close,
];

const V1_SEG_1: &[PathOp] = &[
    PathOp::MoveTo(5.564918, 2.213489),
    PathOp::LineTo(5.188424, 4.328842),
    PathOp::LineTo(5.545453, 4.721635),
    PathOp::LineTo(6.089167, 4.298193),
    PathOp::LineTo(6.537176, 1.818976),
    PathOp::CubicTo {
        c1x: 6.610836,
        c1y: 1.573109,
        c2x: 6.410067,
        c2y: 1.488889,
        x: 6.243914,
        y: 1.637404,
    },
    PathOp::Close,
];

const V1_SEG_2: &[PathOp] = &[
    PathOp::MoveTo(5.473942, 5.158495),
    PathOp::LineTo(4.928509, 5.697859),
    PathOp::LineTo(4.542796, 7.764071),
    PathOp::LineTo(5.013470, 8.348375),
    PathOp::CubicTo {
        c1x: 5.133561,
        c1y: 8.477362,
        c2x: 5.309492,
        c2y: 8.410145,
        x: 5.341474,
        y: 8.312075,
    },
    PathOp::LineTo(5.902196, 5.622931),
    PathOp::Close,
];

const V1_SEG_3: &[PathOp] = &[
    PathOp::MoveTo(2.151806, 7.948124),
    PathOp::LineTo(1.545572, 8.440149),
    PathOp::CubicTo {
        c1x: 1.343392,
        c1y: 8.604449,
        c2x: 1.257842,
        c2y: 8.830066,
        x: 1.620452,
        y: 8.836149,
    },
    PathOp::LineTo(4.542796, 8.842349),
    PathOp::CubicTo {
        c1x: 4.745181,
        c1y: 8.842279,
        c2x: 4.846119,
        c2y: 8.610702,
        x: 4.705701,
        y: 8.452643,
    },
    PathOp::LineTo(4.327571, 7.960238),
    PathOp::Close,
];

const V1_SEG_4: &[PathOp] = &[
    PathOp::MoveTo(2.019169, 5.140007),
    PathOp::LineTo(1.494233, 5.558531),
    PathOp::LineTo(1.009435, 8.099131),
    PathOp::CubicTo {
        c1x: 0.961806,
        c1y: 8.323154,
        c2x: 1.156810,
        c2y: 8.346014,
        x: 1.258308,
        y: 8.265968,
    },
    PathOp::LineTo(1.906055, 7.762681),
    PathOp::LineTo(2.349246, 5.610101),
    PathOp::Close,
];

const V1_SEG_5: &[PathOp] = &[
    PathOp::MoveTo(2.966517, 2.243844),
    PathOp::LineTo(2.505888, 1.671318),
    PathOp::CubicTo {
        c1x: 2.438004,
        c1y: 1.588808,
        c2x: 2.249958,
        c2y: 1.488773,
        x: 2.199222,
        y: 1.699958,
    },
    PathOp::LineTo(1.731975, 4.219258),
    PathOp::LineTo(2.079598, 4.687301),
    PathOp::LineTo(2.589032, 4.260135),
    PathOp::Close,
];

const V1_SEG_6: &[PathOp] = &[
    PathOp::MoveTo(2.779457, 4.556089),
    PathOp::LineTo(4.892685, 4.565189),
    PathOp::LineTo(5.247149, 4.936811),
    PathOp::LineTo(4.769929, 5.384661),
    PathOp::LineTo(2.640833, 5.395001),
    PathOp::LineTo(2.327934, 4.955474),
    PathOp::Close,
];

// Ellipse cx=6.361661, cy=8.419577, rx=0.482611, ry=0.471454 (kappa = 0.55228475).
const V1_SEG_7: &[PathOp] = &[
    PathOp::MoveTo(6.844272, 8.419577),
    PathOp::CubicTo {
        c1x: 6.844272,
        c1y: 8.679954,
        c2x: 6.628200,
        c2y: 8.891030,
        x: 6.361661,
        y: 8.891030,
    },
    PathOp::CubicTo {
        c1x: 6.095122,
        c1y: 8.891030,
        c2x: 5.879050,
        c2y: 8.679954,
        x: 5.879050,
        y: 8.419577,
    },
    PathOp::CubicTo {
        c1x: 5.879050,
        c1y: 8.159200,
        c2x: 6.095122,
        c2y: 7.948123,
        x: 6.361661,
        y: 7.948123,
    },
    PathOp::CubicTo {
        c1x: 6.628200,
        c1y: 7.948123,
        c2x: 6.844272,
        c2y: 8.159200,
        x: 6.844272,
        y: 8.419577,
    },
    PathOp::Close,
];

// -----------------------------------------------------------------------------
// V2 Board & Io Geometry (viewBox 0 0 467.76 382.74)
// -----------------------------------------------------------------------------

const V2_VIEW_W: f32 = 467.76;
const V2_VIEW_H: f32 = 382.74;

pub(crate) static AU_V2_SPEC: BoardVisualSpec = BoardVisualSpec {
    asset_path: "alchitry/boards/au_v2.svg",
    view_width: V2_VIEW_W,
    view_height: V2_VIEW_H,
    leds: make_led_column(438.75, 91.64, 17.0, 15.47, 10.78),
    done_led: SvgRect::new(54.14, 17.35, 7.55, 7.79),
    reset_button: ButtonSpec::new(417.35, 256.18, 41.12, 40.38, 437.94, 276.37, 10.01),
    io_spec: &IO_V2_SPEC,
    led_corner_radius: 2.4,
    led_glow_radius: 3.8,
    board_corner_radius: 12.0,
};

pub(crate) static CU_V2_SPEC: BoardVisualSpec = BoardVisualSpec {
    asset_path: "alchitry/boards/cu_v2.svg",
    view_width: V2_VIEW_W,
    view_height: V2_VIEW_H,
    leds: make_led_column(438.78, 91.76, 17.0, 15.47, 10.78),
    done_led: SvgRect::new(54.16, 17.48, 7.55, 7.79),
    reset_button: ButtonSpec::new(417.38, 256.30, 41.12, 40.38, 437.97, 276.49, 10.01),
    io_spec: &IO_V2_SPEC,
    led_corner_radius: 2.4,
    led_glow_radius: 3.8,
    board_corner_radius: 12.0,
};

pub(crate) static PT_V2_SPEC: BoardVisualSpec = BoardVisualSpec {
    asset_path: "alchitry/boards/pt_v2.svg",
    view_width: V2_VIEW_W,
    view_height: V2_VIEW_H,
    leds: make_led_column(438.75, 91.64, 17.0, 15.47, 10.78),
    done_led: SvgRect::new(54.14, 17.35, 7.55, 7.79),
    reset_button: ButtonSpec::new(413.77, 264.86, 41.12, 40.38, 434.36, 285.04, 10.01),
    io_spec: &IO_V2_SPEC,
    led_corner_radius: 2.4,
    led_glow_radius: 3.8,
    board_corner_radius: 12.0,
};

pub(crate) static IO_V2_SPEC: IoVisualSpec = IoVisualSpec {
    asset_path: "alchitry/boards/io_v2.svg",
    label: "Io V2",
    leds: [
        make_row_8(411.43, -17.0, 219.46, 10.78, 15.47),
        make_row_8(266.84, -17.0, 219.46, 10.78, 15.47),
        make_row_8(122.25, -17.0, 219.46, 10.78, 15.47),
    ],
    dips: [
        make_row_8(391.58, -10.8, 284.20, 6.80, 27.22),
        make_row_8(246.96, -10.8, 284.20, 6.80, 27.22),
        make_row_8(102.35, -10.8, 284.20, 6.80, 27.22),
    ],
    buttons: [
        // 0: Up, 1: Center, 2: Down, 3: Left, 4: Right
        ButtonSpec::new(321.14, 39.05, 40.91, 41.67, 341.59, 59.91, 10.14),
        ButtonSpec::new(321.14, 98.66, 40.91, 41.67, 341.59, 119.53, 10.14),
        ButtonSpec::new(321.14, 158.28, 40.91, 41.67, 341.59, 179.14, 10.14),
        ButtonSpec::new(261.02, 99.05, 41.67, 40.91, 281.89, 119.51, 10.14),
        ButtonSpec::new(380.08, 99.05, 41.67, 40.91, 400.95, 119.51, 10.14),
    ],
    // Digit 0 is rightmost (+191.805), Digit 3 is leftmost (0.0).
    digit_origins: [(191.805, 0.0), (127.870, 0.0), (63.935, 0.0), (0.0, 0.0)],
    segments: [
        V2_SEG_0, V2_SEG_1, V2_SEG_2, V2_SEG_3, V2_SEG_4, V2_SEG_5, V2_SEG_6, V2_SEG_7,
    ],
    led_corner_radius: 2.4,
    led_glow_radius: 3.8,
    seg_glow_width: 3.0,
};

// Exact V2 7-segment paths for the leftmost digit in io_v2.svg (path68..path75).
const V2_SEG_0: &[PathOp] = &[
    PathOp::MoveTo(48.01, 96.92),
    PathOp::LineTo(16.80, 96.92),
    PathOp::CubicTo {
        c1x: 14.97,
        c1y: 96.92,
        c2x: 13.83,
        c2y: 98.71,
        x: 15.14,
        y: 100.06,
    },
    PathOp::LineTo(20.37, 105.60),
    PathOp::LineTo(41.66, 105.60),
    PathOp::LineTo(48.87, 99.07),
    PathOp::CubicTo {
        c1x: 49.55,
        c1y: 98.46,
        c2x: 49.08,
        c2y: 96.93,
        x: 48.02,
        y: 96.92,
    },
    PathOp::Close,
];

const V2_SEG_1: &[PathOp] = &[
    PathOp::MoveTo(43.31, 107.90),
    PathOp::LineTo(42.09, 129.21),
    PathOp::LineTo(46.16, 133.17),
    PathOp::LineTo(51.12, 128.91),
    PathOp::LineTo(52.62, 103.94),
    PathOp::CubicTo {
        c1x: 53.06,
        c1y: 101.46,
        c2x: 50.94,
        c2y: 100.62,
        x: 49.45,
        y: 102.11,
    },
    PathOp::LineTo(43.31, 107.91),
    PathOp::Close,
];

const V2_SEG_2: &[PathOp] = &[
    PathOp::MoveTo(45.97, 137.57),
    PathOp::LineTo(41.13, 143.00),
    PathOp::LineTo(39.75, 163.81),
    PathOp::LineTo(45.20, 169.70),
    PathOp::CubicTo {
        c1x: 46.57,
        c1y: 171.00,
        c2x: 48.26,
        c2y: 170.32,
        x: 48.46,
        y: 169.33,
    },
    PathOp::LineTo(50.84, 142.24),
    PathOp::LineTo(45.96, 137.56),
    PathOp::Close,
];

const V2_SEG_3: &[PathOp] = &[
    PathOp::MoveTo(16.89, 165.66),
    PathOp::LineTo(11.38, 170.62),
    PathOp::CubicTo {
        c1x: 9.54,
        c1y: 172.27,
        c2x: 8.96,
        c2y: 174.55,
        x: 12.61,
        y: 174.61,
    },
    PathOp::LineTo(42.05, 174.67),
    PathOp::CubicTo {
        c1x: 44.09,
        c1y: 174.67,
        c2x: 44.82,
        c2y: 172.34,
        x: 43.22,
        y: 170.74,
    },
    PathOp::LineTo(38.81, 165.78),
    PathOp::LineTo(16.88, 165.66),
    PathOp::Close,
];

const V2_SEG_4: &[PathOp] = &[
    PathOp::MoveTo(13.15, 137.38),
    PathOp::LineTo(8.37, 141.60),
    PathOp::LineTo(6.57, 167.19),
    PathOp::CubicTo {
        c1x: 6.36,
        c1y: 169.45,
        c2x: 8.35,
        c2y: 169.68,
        x: 9.28,
        y: 168.87,
    },
    PathOp::LineTo(15.19, 163.80),
    PathOp::LineTo(17.04, 142.12),
    PathOp::LineTo(13.14, 137.39),
    PathOp::Close,
];

const V2_SEG_5: &[PathOp] = &[
    PathOp::MoveTo(19.18, 108.21),
    PathOp::LineTo(13.85, 102.44),
    PathOp::CubicTo {
        c1x: 13.07,
        c1y: 101.61,
        c2x: 11.05,
        c2y: 100.60,
        x: 10.80,
        y: 102.73,
    },
    PathOp::LineTo(9.15, 128.10),
    PathOp::LineTo(13.22, 132.81),
    PathOp::LineTo(17.83, 128.51),
    PathOp::LineTo(19.19, 108.20),
    PathOp::Close,
];

const V2_SEG_6: &[PathOp] = &[
    PathOp::MoveTo(19.10, 131.50),
    PathOp::LineTo(40.40, 131.59),
    PathOp::LineTo(44.42, 135.33),
    PathOp::LineTo(40.16, 139.84),
    PathOp::LineTo(18.73, 139.94),
    PathOp::LineTo(15.05, 135.51),
    PathOp::LineTo(19.11, 131.49),
    PathOp::Close,
];

const V2_SEG_7: &[PathOp] = &[
    PathOp::MoveTo(60.56, 170.41),
    PathOp::CubicTo {
        c1x: 60.56,
        c1y: 173.03,
        c2x: 58.38,
        c2y: 175.16,
        x: 55.70,
        y: 175.16,
    },
    PathOp::CubicTo {
        c1x: 53.02,
        c1y: 175.16,
        c2x: 50.84,
        c2y: 173.03,
        x: 50.84,
        y: 170.41,
    },
    PathOp::CubicTo {
        c1x: 50.84,
        c1y: 167.79,
        c2x: 53.02,
        c2y: 165.66,
        x: 55.70,
        y: 165.66,
    },
    PathOp::CubicTo {
        c1x: 58.38,
        c1y: 165.66,
        c2x: 60.56,
        c2y: 167.79,
        x: 60.56,
        y: 170.41,
    },
    PathOp::Close,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn board_specs_map_every_board_to_expected_svg_and_io_overlay() {
        assert_eq!(
            BoardVisualSpec::for_board(Some(Board::Au), None).asset_path,
            "alchitry/boards/au.svg"
        );
        assert_eq!(
            BoardVisualSpec::for_board(Some(Board::AuPlus), None).asset_path,
            "alchitry/boards/au.svg"
        );
        assert_eq!(
            BoardVisualSpec::for_board(Some(Board::Cu), None).asset_path,
            "alchitry/boards/cu.svg"
        );
        assert_eq!(
            BoardVisualSpec::for_board(Some(Board::AuV2T35), None).asset_path,
            "alchitry/boards/au_v2.svg"
        );
        assert_eq!(
            BoardVisualSpec::for_board(Some(Board::AuV2T50), None).asset_path,
            "alchitry/boards/au_v2.svg"
        );
        assert_eq!(
            BoardVisualSpec::for_board(Some(Board::CuV2), None).asset_path,
            "alchitry/boards/cu_v2.svg"
        );
        assert_eq!(
            BoardVisualSpec::for_board(Some(Board::PtV2T100), None).asset_path,
            "alchitry/boards/pt_v2.svg"
        );
        assert_eq!(
            BoardVisualSpec::for_board(Some(Board::PtV2T200), None).asset_path,
            "alchitry/boards/pt_v2.svg"
        );
        assert_eq!(
            BoardVisualSpec::for_board(Some(Board::Au), None)
                .io_spec
                .asset_path,
            "alchitry/boards/io.svg"
        );
        assert_eq!(
            BoardVisualSpec::for_board(Some(Board::AuV2T35), None)
                .io_spec
                .asset_path,
            "alchitry/boards/io_v2.svg"
        );
    }

    #[test]
    fn hit_testing_finds_reset_io_buttons_and_dips() {
        let v2 = &AU_V2_SPEC;
        assert_eq!(
            v2.hit_test(437.94, 276.37, false),
            Some(BoardHitTarget::ResetButton)
        );
        assert_eq!(
            v2.hit_test(341.59, 59.91, false),
            None,
            "Io buttons must not hit when Io board is absent"
        );
        assert_eq!(
            v2.hit_test(341.59, 59.91, true),
            Some(BoardHitTarget::IoButton(0))
        );
        assert_eq!(
            v2.hit_test(341.59, 119.53, true),
            Some(BoardHitTarget::IoButton(1))
        );
        assert_eq!(
            v2.hit_test(341.59, 179.14, true),
            Some(BoardHitTarget::IoButton(2))
        );
        assert_eq!(
            v2.hit_test(281.89, 119.51, true),
            Some(BoardHitTarget::IoButton(3))
        );
        assert_eq!(
            v2.hit_test(400.95, 119.51, true),
            Some(BoardHitTarget::IoButton(4))
        );
        assert_eq!(
            v2.hit_test(394.5, 298.0, true),
            Some(BoardHitTarget::IoDip(0, 0))
        );
        assert_eq!(
            v2.hit_test(249.5, 298.0, true),
            Some(BoardHitTarget::IoDip(1, 0))
        );
        assert_eq!(
            v2.hit_test(105.0, 298.0, true),
            Some(BoardHitTarget::IoDip(2, 0))
        );
    }

    #[test]
    fn fit_board_rect_preserves_aspect_ratio_and_centers() {
        let container = Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(500.)));
        let fitted = fit_board_rect(container, 467.76, 382.74, 20.0);
        let ratio = f32::from(fitted.size.width) / f32::from(fitted.size.height);
        assert!((ratio - 467.76 / 382.74).abs() < 1e-3);
        assert!((f32::from(fitted.size.height) - 460.0).abs() < 1e-2);
        let center_x = f32::from(fitted.origin.x) + f32::from(fitted.size.width) * 0.5;
        assert!((center_x - 500.0).abs() < 1e-2);
    }

    #[test]
    fn all_board_and_io_svgs_are_embedded_and_renderable() {
        use std::sync::Arc;
        use gpui_kit::{AssetSource, DevicePixels, SvgRenderer, SvgSize, assets::Assets};

        let renderer = SvgRenderer::new(Arc::new(Assets) as Arc<dyn AssetSource>);
        let paths = [
            "alchitry/boards/au.svg",
            "alchitry/boards/cu.svg",
            "alchitry/boards/au_v2.svg",
            "alchitry/boards/cu_v2.svg",
            "alchitry/boards/pt_v2.svg",
            "alchitry/boards/io.svg",
            "alchitry/boards/io_v2.svg",
            "alchitry/icons/board_sim.svg",
        ];
        for path in paths {
            let bytes = crate::theme::embedded_asset_bytes(path)
                .unwrap_or_else(|| panic!("expected embedded asset {path}"));
            let parsed = renderer
                .parse_svg(bytes)
                .unwrap_or_else(|e| panic!("failed to parse {path}: {e}"));
            let img = renderer
                .render_parsed(
                    &parsed,
                    SvgSize::ExactSize(size(DevicePixels(64), DevicePixels(52))),
                )
                .unwrap_or_else(|e| panic!("failed to render {path}: {e}"));
            assert_eq!(img.size(0), size(DevicePixels(64), DevicePixels(52)));
        }
        // Removed V1 7-segment SVGs must no longer be bundled.
        for i in 0..8 {
            assert!(
                crate::theme::embedded_asset_bytes(&format!("alchitry/boards/io_{i}.svg"))
                    .is_none()
            );
        }
    }

    #[test]
    #[ignore]
    fn bench_and_dump_board_svgs() {
        use std::{path::PathBuf, sync::Arc, time::Instant};
        use gpui_kit::{AssetSource, DevicePixels, SvgRenderer, SvgSize, assets::Assets};

        let dir = std::env::var("BENCH_SVG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/boards"));
        let dump_dir = std::env::var("BENCH_DUMP_DIR").ok().map(PathBuf::from);
        if let Some(d) = &dump_dir {
            std::fs::create_dir_all(d).unwrap();
        }
        let renderer = SvgRenderer::new(Arc::new(Assets) as Arc<dyn AssetSource>);
        let files = [
            ("au.svg", 1200, 831),
            ("cu.svg", 1200, 831),
            ("io.svg", 1200, 831),
            ("au_v2.svg", 1200, 982),
            ("cu_v2.svg", 1200, 982),
            ("pt_v2.svg", 1200, 982),
            ("io_v2.svg", 1200, 982),
        ];
        let mut total_bytes = 0usize;
        let mut total_parse_ms = 0.0f64;
        let mut total_render_ms = 0.0f64;
        for (name, w, h) in files {
            let bytes = std::fs::read(dir.join(name)).unwrap();
            total_bytes += bytes.len();
            let iters = 3u32;
            let t0 = Instant::now();
            let mut parsed = None;
            for _ in 0..iters {
                let _tree = usvg::Tree::from_data(
                    &bytes,
                    &usvg::Options::default(),
                    &usvg::Resolvers::default(),
                )
                .unwrap();
                parsed = Some(renderer.parse_svg(&bytes).unwrap());
            }
            let parse_ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;
            let parsed = parsed.unwrap();
            let t1 = Instant::now();
            let mut last_img = None;
            for _ in 0..iters {
                last_img = Some(
                    renderer
                        .render_parsed(
                            &parsed,
                            SvgSize::ExactSize(size(DevicePixels(w), DevicePixels(h))),
                        )
                        .unwrap(),
                );
            }
            let render_ms = t1.elapsed().as_secs_f64() * 1000.0 / iters as f64;
            total_parse_ms += parse_ms;
            total_render_ms += render_ms;
            println!(
                "{name:12} {:>9} B | parse: {:7.2} ms | render({w}x{h}): {:7.2} ms",
                bytes.len(),
                parse_ms,
                render_ms
            );
            if let (Some(d), Some(img)) = (&dump_dir, last_img) {
                if let Some(bgra) = img.as_bytes(0) {
                    std::fs::write(d.join(format!("{name}.{w}x{h}.bgra")), bgra).unwrap();
                }
            }
        }
        println!(
            "TOTAL        {:>9} B | parse: {:7.2} ms | render:            {:7.2} ms",
            total_bytes, total_parse_ms, total_render_ms
        );
    }
}
