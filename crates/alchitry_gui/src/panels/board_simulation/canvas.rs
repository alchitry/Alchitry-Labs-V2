use std::{cell::RefCell, rc::Rc};

use alchitry_sim::{BoardSnapshot, SimCommand};
use gpui_kit::{component::ActiveTheme, *};

use crate::ui::svg_image::ScalableSvgLayer;

use super::geometry::{
    BoardHitTarget, BoardVisualSpec, ButtonSpec, PathOp, SvgRect, fit_board_rect,
};

const BOARD_PADDING_PX: f32 = 16.0;
const LED_GREEN: u32 = 0x5fff00;
const SEG_RED: u32 = 0xff1414;
const BUTTON_PRESSED_AMBER: u32 = 0xab6e1d;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActiveButtonPress {
    Reset,
    Io(usize),
}

#[derive(Clone, Debug)]
pub(crate) struct BoardInteractionState {
    pub(crate) reset_pressed: bool,
    pub(crate) buttons_pressed: [bool; 5],
    pub(crate) dips: [[bool; 8]; 3],
    /// Interpolated knob positions in `[0.0, 1.0]` (`0.0` = OFF/down, `1.0` = ON/up).
    pub(crate) dip_anim: [[f32; 8]; 3],
    pub(crate) hovered: Option<BoardHitTarget>,
    pub(crate) active_press: Option<ActiveButtonPress>,
}

impl Default for BoardInteractionState {
    fn default() -> Self {
        Self {
            reset_pressed: false,
            buttons_pressed: [false; 5],
            dips: [[false; 8]; 3],
            dip_anim: [[0.0; 8]; 3],
            hovered: None,
            active_press: None,
        }
    }
}

impl BoardInteractionState {
    /// Steps DIP slider animations toward target states for a nominal 25 ms tick;
    /// returns `true` if any knob moved.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn step_animations(&mut self) -> bool {
        self.step_animations_dt(0.025)
    }

    /// Steps DIP slider animations toward target states with frame-rate-independent
    /// exponential smoothing; returns `true` if any knob moved.
    pub(crate) fn step_animations_dt(&mut self, dt_secs: f32) -> bool {
        let factor = if (dt_secs - 0.025).abs() < 1e-6 {
            0.32
        } else {
            (1.0 - (1.0 - 0.32_f32).powf((dt_secs.clamp(0.001, 0.1)) / 0.025)).clamp(0.05, 1.0)
        };
        let mut moved = false;
        for bank in 0..3 {
            for bit in 0..8 {
                let target = if self.dips[bank][bit] { 1.0 } else { 0.0 };
                let current = self.dip_anim[bank][bit];
                let delta = target - current;
                if delta.abs() > 0.005 {
                    self.dip_anim[bank][bit] = (current + delta * factor).clamp(0.0, 1.0);
                    moved = true;
                } else if (current - target).abs() > f32::EPSILON {
                    self.dip_anim[bank][bit] = target;
                    moved = true;
                }
            }
        }
        moved
    }
}

pub(crate) type BoardCommandCallback = Rc<dyn Fn(SimCommand, &mut App)>;

#[derive(Clone)]
pub(crate) struct BoardCanvas {
    pub(crate) id: ElementId,
    pub(crate) spec: &'static BoardVisualSpec,
    pub(crate) has_io: bool,
    pub(crate) done_led: f32,
    pub(crate) snapshot: BoardSnapshot,
    pub(crate) main_svg: ScalableSvgLayer,
    pub(crate) io_svg: ScalableSvgLayer,
    pub(crate) interaction: Rc<RefCell<BoardInteractionState>>,
    pub(crate) interactive: bool,
    pub(crate) on_command: BoardCommandCallback,
}

impl Element for BoardCanvas {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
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
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if f32::from(bounds.size.width) <= 2.0 || f32::from(bounds.size.height) <= 2.0 {
            return;
        }

        let board_bounds = fit_board_rect(
            bounds,
            self.spec.view_width,
            self.spec.view_height,
            BOARD_PADDING_PX,
        );
        let sx = f32::from(board_bounds.size.width) / self.spec.view_width;
        let sy = f32::from(board_bounds.size.height) / self.spec.view_height;
        let error_color = cx.theme().danger;

        // 1. Subtle drop shadow underneath the board silhouette.
        let board_radius = px(self.spec.board_corner_radius * sx);
        window.paint_drop_shadows(
            board_bounds,
            Corners::all(board_radius),
            &[BoxShadow {
                color: hsla(0.0, 0.0, 0.0, 0.35),
                offset: point(px(0.0), px(4.0)),
                blur_radius: px(12.0),
                spread_radius: px(0.0),
                inset: false,
            }],
        );

        // 2. Main board SVG (efficient GPU-scaled cached texture + debounced background re-raster).
        self.main_svg.paint(bounds, board_bounds, window, cx);

        // 3. Done LED on main board (painted before Io overlay so Io PCB naturally covers it).
        if !self.has_io && self.done_led > 0.0 {
            paint_led(
                self.spec.done_led,
                self.done_led,
                self.spec.led_corner_radius,
                self.spec.led_glow_radius,
                board_bounds,
                sx,
                sy,
                error_color,
                window,
            );
        }

        // 4. Optional Io board SVG stacked directly on top of the main board.
        if self.has_io {
            self.io_svg.paint(bounds, board_bounds, window, cx);
        }

        let interaction = self.interaction.borrow().clone();

        // 5. Main board 8 user LEDs (visible through the Io right-edge cutout when stacked).
        for (idx, rect) in self.spec.leds.iter().enumerate() {
            let value = self.snapshot.leds[idx];
            paint_led(
                *rect,
                value,
                self.spec.led_corner_radius,
                self.spec.led_glow_radius,
                board_bounds,
                sx,
                sy,
                error_color,
                window,
            );
        }

        // 6. Main board Reset button press & hover feedback.
        paint_button_overlay(
            self.spec.reset_button,
            interaction.reset_pressed,
            self.interactive && interaction.hovered == Some(BoardHitTarget::ResetButton),
            board_bounds,
            sx,
            sy,
            window,
        );

        // 7. Io board interactive overlays (24 LEDs, 4x8 7-segment digits, 5 buttons, 24 DIPs).
        if self.has_io {
            let io_spec = self.spec.io_spec;
            let io_snap = self.snapshot.io.as_ref();

            for bank in 0..3 {
                for bit in 0..8 {
                    let value = io_snap.map_or(0.0, |snap| snap.leds[bank][bit]);
                    paint_led(
                        io_spec.leds[bank][bit],
                        value,
                        io_spec.led_corner_radius,
                        io_spec.led_glow_radius,
                        board_bounds,
                        sx,
                        sy,
                        error_color,
                        window,
                    );
                }
            }

            // 7-segment display vector paths (exact SVG geometry, cached per board layout).
            let spec_ptr = std::ptr::from_ref(self.spec) as usize;
            for digit in 0..4 {
                let (dx, dy) = io_spec.digit_origins[digit];
                for seg in 0..8 {
                    let duty = io_snap.map_or(0.0, |snap| snap.segments[digit][seg]);
                    paint_seven_seg(
                        spec_ptr,
                        digit,
                        seg,
                        io_spec.segments[seg],
                        dx,
                        dy,
                        duty,
                        io_spec.seg_glow_width,
                        board_bounds,
                        sx,
                        sy,
                        error_color,
                        window,
                    );
                }
            }

            for (idx, button) in io_spec.buttons.iter().enumerate() {
                paint_button_overlay(
                    *button,
                    interaction.buttons_pressed[idx],
                    self.interactive && interaction.hovered == Some(BoardHitTarget::IoButton(idx)),
                    board_bounds,
                    sx,
                    sy,
                    window,
                );
            }

            for bank in 0..3 {
                for bit in 0..8 {
                    let hovered = self.interactive
                        && interaction.hovered == Some(BoardHitTarget::IoDip(bank, bit));
                    paint_dip_switch(
                        io_spec.dips[bank][bit],
                        interaction.dip_anim[bank][bit],
                        hovered,
                        board_bounds,
                        sx,
                        sy,
                        window,
                    );
                }
            }
        }

        // 8. Show pointing-hand cursor whenever hovering an interactive button or DIP switch.
        if self.interactive && interaction.hovered.is_some() {
            window.set_cursor_style(CursorStyle::PointingHand, hitbox);
        }

        // 9. Register mouse event handlers for momentary push buttons and toggleable DIP switches.
        if self.interactive {
            self.register_mouse_handlers(board_bounds, sx, sy, hitbox, window);
        } else {
            let released = {
                let mut state = self.interaction.borrow_mut();
                state.hovered = None;
                match state.active_press.take() {
                    Some(ActiveButtonPress::Reset) => {
                        state.reset_pressed = false;
                        Some(SimCommand::Reset(false))
                    }
                    Some(ActiveButtonPress::Io(index)) => {
                        state.buttons_pressed[index] = false;
                        Some(SimCommand::Button(index, false))
                    }
                    None => None,
                }
            };
            if let Some(cmd) = released {
                (self.on_command)(cmd, cx);
            }
        }
    }
}

impl BoardCanvas {
    fn register_mouse_handlers(
        &self,
        board_bounds: Bounds<Pixels>,
        sx: f32,
        sy: f32,
        hitbox: &Hitbox,
        window: &mut Window,
    ) {
        let spec = self.spec;
        let has_io = self.has_io;
        let to_svg = move |pos: Point<Pixels>| -> (f32, f32) {
            let local_x = f32::from(pos.x - board_bounds.origin.x) / sx.max(1e-4);
            let local_y = f32::from(pos.y - board_bounds.origin.y) / sy.max(1e-4);
            (local_x, local_y)
        };

        // Mouse move: track hovered interactive control.
        {
            let interaction = self.interaction.clone();
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let next_hover = if hitbox.is_hovered(window) {
                    let (svg_x, svg_y) = to_svg(event.position);
                    spec.hit_test(svg_x, svg_y, has_io)
                } else {
                    None
                };
                let mut state = interaction.borrow_mut();
                if state.hovered != next_hover {
                    state.hovered = next_hover;
                    window.refresh();
                }
            });
        }

        // Mouse down: press push buttons momentarily or toggle DIP switches.
        {
            let interaction = self.interaction.clone();
            let on_command = self.on_command.clone();
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || event.button != MouseButton::Left
                    || !hitbox.is_hovered(window)
                {
                    return;
                }
                let (svg_x, svg_y) = to_svg(event.position);
                let Some(target) = spec.hit_test(svg_x, svg_y, has_io) else {
                    return;
                };
                let cmd = {
                    let mut state = interaction.borrow_mut();
                    match target {
                        BoardHitTarget::ResetButton => {
                            state.reset_pressed = true;
                            state.active_press = Some(ActiveButtonPress::Reset);
                            SimCommand::Reset(true)
                        }
                        BoardHitTarget::IoButton(index) => {
                            state.buttons_pressed[index] = true;
                            state.active_press = Some(ActiveButtonPress::Io(index));
                            SimCommand::Button(index, true)
                        }
                        BoardHitTarget::IoDip(bank, bit) => {
                            let next = !state.dips[bank][bit];
                            state.dips[bank][bit] = next;
                            SimCommand::Dip(bank, bit, next)
                        }
                    }
                };
                on_command(cmd, cx);
                window.refresh();
                cx.stop_propagation();
            });
        }

        // Mouse up: release any active momentary push button even if pointer left the button.
        {
            let interaction = self.interaction.clone();
            let on_command = self.on_command.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                    return;
                }
                let released = {
                    let mut state = interaction.borrow_mut();
                    match state.active_press.take() {
                        Some(ActiveButtonPress::Reset) => {
                            state.reset_pressed = false;
                            Some(SimCommand::Reset(false))
                        }
                        Some(ActiveButtonPress::Io(index)) => {
                            state.buttons_pressed[index] = false;
                            Some(SimCommand::Button(index, false))
                        }
                        None => None,
                    }
                };
                if let Some(cmd) = released {
                    on_command(cmd, cx);
                    window.refresh();
                }
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_led(
    rect: SvgRect,
    brightness: f32,
    corner_r_svg: f32,
    glow_r_svg: f32,
    board_bounds: Bounds<Pixels>,
    sx: f32,
    sy: f32,
    error_color: Hsla,
    window: &mut Window,
) {
    let is_unknown = brightness.is_nan();
    if !is_unknown && brightness <= 0.002 {
        return;
    }

    let alpha = if is_unknown {
        1.0
    } else {
        brightness.clamp(0.0, 1.0).powf(0.45)
    };
    let base: Hsla = if is_unknown {
        error_color
    } else {
        rgb(LED_GREEN).into()
    };

    let led_bounds = rect.to_bounds(board_bounds, sx, sy);
    let corner_radius = px((corner_r_svg * sx).max(1.0));
    let blur = px((glow_r_svg * sx).max(1.5));

    // Soft outer glow halo via GPUI's GPU Gaussian shadow shader.
    window.paint_drop_shadows(
        led_bounds,
        Corners::all(corner_radius),
        &[
            BoxShadow {
                color: base.alpha(alpha * 0.85),
                offset: point(px(0.0), px(0.0)),
                blur_radius: blur * 1.6,
                spread_radius: px((glow_r_svg * sx * 0.25).max(0.5)),
                inset: false,
            },
            BoxShadow {
                color: base.alpha(alpha * 0.55),
                offset: point(px(0.0), px(0.0)),
                blur_radius: blur * 3.0,
                spread_radius: px(0.0),
                inset: false,
            },
        ],
    );

    // Bright LED die body.
    window.paint_quad(fill(led_bounds, base.alpha(alpha)).corner_radii(corner_radius));
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SevenSegCacheKey {
    spec_ptr: usize,
    ox: u32,
    oy: u32,
    sx: u32,
    sy: u32,
}

struct SevenSegPathCache {
    key: Option<SevenSegCacheKey>,
    /// Cached `(glow_path, fill_path)` for all 4 digits × 8 segments.
    entries: [Option<(Option<Path>, Option<Path>)>; 32],
}

impl SevenSegPathCache {
    fn new() -> Self {
        Self {
            key: None,
            entries: std::array::from_fn(|_| None),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn get_or_build(
        &mut self,
        key: SevenSegCacheKey,
        slot: usize,
        ops: &[PathOp],
        dx: f32,
        dy: f32,
        glow_width_svg: f32,
        ox: f32,
        oy: f32,
        sx: f32,
        sy: f32,
    ) -> (Option<Path>, Option<Path>) {
        if self.key != Some(key) {
            self.key = Some(key);
            self.entries.fill(None);
        }
        if let Some((glow, fill)) = &self.entries[slot] {
            return (glow.clone(), fill.clone());
        }
        let glow_px = (glow_width_svg * sx).max(1.2);
        let glow_path = build_segment_path(
            PathBuilder::stroke(px(glow_px)),
            ops,
            dx,
            dy,
            ox,
            oy,
            sx,
            sy,
        )
        .ok();
        let fill_path = build_segment_path(PathBuilder::fill(), ops, dx, dy, ox, oy, sx, sy).ok();
        self.entries[slot] = Some((glow_path.clone(), fill_path.clone()));
        (glow_path, fill_path)
    }
}

thread_local! {
    static SEVEN_SEG_PATH_CACHE: RefCell<SevenSegPathCache> =
        RefCell::new(SevenSegPathCache::new());
}

#[allow(clippy::too_many_arguments)]
fn paint_seven_seg(
    spec_ptr: usize,
    digit: usize,
    seg: usize,
    ops: &[PathOp],
    dx: f32,
    dy: f32,
    duty: f32,
    glow_width_svg: f32,
    board_bounds: Bounds<Pixels>,
    sx: f32,
    sy: f32,
    error_color: Hsla,
    window: &mut Window,
) {
    let is_unknown = duty.is_nan();
    if !is_unknown && duty <= 0.002 {
        return;
    }

    // Match the old IoSimulator gamma curve: multiplexed 1/4 duty cycles look crisp and bright.
    let alpha = if is_unknown {
        1.0
    } else {
        duty.clamp(0.0, 1.0).powf(0.3).powf(0.45)
    };
    let color: Hsla = if is_unknown {
        error_color
    } else {
        rgb(SEG_RED).into()
    };

    let ox = f32::from(board_bounds.origin.x);
    let oy = f32::from(board_bounds.origin.y);
    let key = SevenSegCacheKey {
        spec_ptr,
        ox: ox.to_bits(),
        oy: oy.to_bits(),
        sx: sx.to_bits(),
        sy: sy.to_bits(),
    };
    let slot = digit * 8 + seg;

    // Paint soft outer red glow stroke first, then sharp filled segment on top.
    let (glow_path, fill_path) = SEVEN_SEG_PATH_CACHE.with(|cache| {
        cache
            .borrow_mut()
            .get_or_build(key, slot, ops, dx, dy, glow_width_svg, ox, oy, sx, sy)
    });
    if let Some(glow_path) = glow_path {
        window.paint_path(glow_path, color.alpha(alpha * 0.30));
    }
    if let Some(fill_path) = fill_path {
        window.paint_path(fill_path, color.alpha(alpha));
    }
}

#[allow(clippy::too_many_arguments)]
fn build_segment_path(
    mut builder: PathBuilder,
    ops: &[PathOp],
    dx: f32,
    dy: f32,
    ox: f32,
    oy: f32,
    sx: f32,
    sy: f32,
) -> gpui_kit::Result<Path> {
    let map = |x: f32, y: f32| point(px(ox + (x + dx) * sx), px(oy + (y + dy) * sy));
    for &op in ops {
        match op {
            PathOp::MoveTo(x, y) => builder.move_to(map(x, y)),
            PathOp::LineTo(x, y) => builder.line_to(map(x, y)),
            PathOp::CubicTo {
                c1x,
                c1y,
                c2x,
                c2y,
                x,
                y,
            } => {
                // GPUI's cubic_bezier_to takes `(to, control_a, control_b)`.
                builder.cubic_bezier_to(map(x, y), map(c1x, c1y), map(c2x, c2y));
            }
            PathOp::Close => builder.close(),
        }
    }
    builder.build()
}

fn paint_button_overlay(
    button: ButtonSpec,
    pressed: bool,
    hovered: bool,
    board_bounds: Bounds<Pixels>,
    sx: f32,
    sy: f32,
    window: &mut Window,
) {
    if !pressed && !hovered {
        return;
    }
    let ox = f32::from(board_bounds.origin.x);
    let oy = f32::from(board_bounds.origin.y);
    let cx = ox + button.press_cx * sx;
    let cy = oy + button.press_cy * sy;
    let rx = button.press_r * sx;
    let ry = button.press_r * sy;
    let circle_bounds = Bounds::new(
        point(px(cx - rx), px(cy - ry)),
        size(px(rx * 2.0), px(ry * 2.0)),
    );
    let radius = px(rx.min(ry));

    if pressed {
        window.paint_quad(fill(circle_bounds, rgb(BUTTON_PRESSED_AMBER)).corner_radii(radius));
    } else if hovered {
        let hover_color: Hsla = rgb(0xffffff).into();
        window.paint_quad(fill(circle_bounds, hover_color.alpha(0.18)).corner_radii(radius));
    }
}

fn paint_dip_switch(
    slot: SvgRect,
    anim: f32,
    hovered: bool,
    board_bounds: Bounds<Pixels>,
    sx: f32,
    sy: f32,
    window: &mut Window,
) {
    // Match IoBoard.kt proportions: knob width is 0.75 of slot width, square aspect,
    // sliding between ON (top: 0.211 of slot height) and OFF (bottom: 0.539 of slot height).
    let knob_w = slot.width * 0.75;
    let knob_h = knob_w;
    let knob_x = slot.x + (slot.width - knob_w) * 0.5;
    let y_off = slot.y + slot.height * 0.539;
    let y_on = slot.y + slot.height * 0.211;
    let knob_y = y_off + (y_on - y_off) * anim.clamp(0.0, 1.0);

    if hovered {
        let slot_bounds = slot.to_bounds(board_bounds, sx, sy);
        let highlight: Hsla = rgb(0xffffff).into();
        window.paint_quad(fill(slot_bounds, highlight.alpha(0.16)).corner_radii(px(1.5)));
    }

    let knob_rect = SvgRect::new(knob_x, knob_y, knob_w, knob_h);
    let knob_bounds = knob_rect.to_bounds(board_bounds, sx, sy);
    let knob_radius = px((knob_w * sx * 0.12).max(0.5));
    window.paint_quad(fill(knob_bounds, rgb(0xffffff)).corner_radii(knob_radius));
}

#[cfg(test)]
mod tests {
    use super::BoardInteractionState;

    #[test]
    fn step_animations_eases_snaps_within_threshold_and_reports_settled() {
        let mut state = BoardInteractionState::default();
        assert!(!state.step_animations());

        // Flip a DIP switch on: first step eases toward 1.0 by 0.32.
        state.dips[1][3] = true;
        assert!(state.step_animations());
        assert!((state.dip_anim[1][3] - 0.32).abs() < 1e-6);

        // Within 0.005 of target snaps directly to target in one step, then settles.
        state.dip_anim[1][3] = 0.996;
        assert!(state.step_animations());
        assert_eq!(state.dip_anim[1][3], 1.0);
        assert!(!state.step_animations());

        // Flipping back off eases down and converges to 0.0 within a finite number of steps.
        state.dips[1][3] = false;
        let mut steps = 0;
        while state.step_animations() {
            steps += 1;
            assert!(steps < 64, "animation failed to converge");
        }
        assert_eq!(state.dip_anim[1][3], 0.0);
        assert!(!state.step_animations());
    }
}
