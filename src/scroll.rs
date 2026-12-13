//! Scroll position on one axis with eased wheel glides. Pixels as f32, time in seconds. No UI code.

/// Why the caret should be brought into view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reveal {
    /// Keyboard, typing, IME: the caret must be visible where any glide ends.
    Keyboard,
    /// Mouse drag: the caret is under the pointer, so only the current view matters.
    Drag,
    /// Jumps (goto line/symbol): an off-screen caret lands mid-view instead of at an edge.
    Center,
}

#[derive(Default)]
pub struct Scroll {
    pub y: f32,
    target: Option<f32>,
    last: f64, // seconds; f64 so frame times stay distinct after days of uptime
}

impl Scroll {
    /// A mouse-wheel notch: glide toward the accumulated target.
    pub fn wheel(&mut self, dy: f32, max: f32, now: f64) {
        if dy == 0. {
            return;
        }
        let from = self.target.unwrap_or_else(|| {
            self.last = now; // the frame clock starts with the glide
            self.y
        });
        self.target = Some((from - dy).clamp(0., max));
    }

    /// Touchpad pixels: already smooth, apply at once. Zero (gesture end) changes nothing.
    pub fn pixels(&mut self, dy: f32, max: f32) {
        if dy == 0. {
            return;
        }
        self.y = (self.y - dy).clamp(0., max);
        self.target = None;
    }

    /// Advance a glide; returns true while it needs more frames.
    pub fn tick(&mut self, now: f64, max: f32) -> bool {
        self.y = self.y.clamp(0., max);
        let Some(target) = self.target.map(|t| t.clamp(0., max)) else {
            return false;
        };
        let next = step(self.y, target, (now - self.last) as f32);
        // No progress: keep the clock so elapsed time adds up until a step or the stall snap lands.
        if next != self.y {
            self.last = now;
        }
        self.y = next;
        self.target = Some(target); // keep the clamp, or reverse notches are spent past the end
        if self.y == target {
            self.target = None;
        }
        self.target.is_some()
    }

    /// Jump straight to view top `y`, dropping any glide.
    pub fn set_y(&mut self, y: f32) {
        self.y = y;
        self.target = None;
    }

    /// Bring a caret line at `caret_y` into a view `height` tall.
    pub fn reveal(&mut self, caret_y: f32, lh: f32, height: f32, kind: Reveal) {
        let top = match kind {
            Reveal::Keyboard => self.target.unwrap_or(self.y),
            Reveal::Drag => self.y,
            Reveal::Center => self.target.unwrap_or(self.y),
        };
        if let Some(y) = fit(caret_y, lh, top, height) {
            let y = match kind {
                Reveal::Center => (caret_y + lh / 2. - height / 2.).max(0.),
                _ => y,
            };
            self.target = match kind {
                // Keep the wheel glide going, shifted by the same nudge.
                Reveal::Drag => self.target.map(|t| t + y - self.y),
                Reveal::Keyboard | Reveal::Center => None,
            };
            self.y = y;
        }
    }
}

/// Columns kept clear beside a revealed caret and past the end of the longest line.
pub const MARGIN_COLS: f32 = 4.;

impl Scroll {
    /// Horizontal reveal (`y` holds the x offset here): keep `MARGIN_COLS` either side of
    /// the caret cell at `caret_x`, and go back to 0 if the caret fits in the first screen.
    pub fn reveal_x(&mut self, caret_x: f32, cw: f32, width: f32, kind: Reveal) {
        let m = MARGIN_COLS * cw;
        let kind = match kind {
            Reveal::Center => Reveal::Keyboard,
            k => k,
        };
        let before = self.y;
        self.reveal(caret_x - m, cw + 2. * m, width, kind);
        // Not while dragging: the view jumping under the pointer would yank the selection.
        if kind != Reveal::Drag && self.y != before && caret_x + cw + m <= width {
            self.set_y(0.);
        }
    }
}

/// Furthest horizontal scroll that still shows a line `cols` wide plus the margin.
pub fn max_x(cols: usize, cw: f32, width: f32) -> f32 {
    ((cols as f32 + MARGIN_COLS + 1.) * cw - width).max(0.)
}

/// Display columns to draw for a view scrolled to `x`: the visible ones plus the margin.
pub fn col_window(x: f32, cw: f32, width: f32) -> std::ops::Range<usize> {
    let start = (x / cw - MARGIN_COLS).floor().max(0.) as usize;
    start..((x + width) / cw + MARGIN_COLS).ceil() as usize
}

/// View top that shows a caret line at `caret_y`, or None if a view at `top` already does.
fn fit(caret_y: f32, lh: f32, top: f32, height: f32) -> Option<f32> {
    if caret_y < top {
        Some(caret_y)
    } else if caret_y + lh > top + height {
        Some(caret_y + lh - height)
    } else {
        None
    }
}

/// One frame of easing from `cur` toward `target`; `dt` in seconds.
fn step(cur: f32, target: f32, dt: f32) -> f32 {
    const TAU: f32 = 0.06; // seconds to cover ~63% of the remaining distance
    let next = target - (target - cur) * (-dt / TAU).exp();
    // Also snap when f32 rounding stops progress (y past ~2^21 px); a near-zero dt is just
    // a same-frame tick, not a stall.
    if (target - next).abs() < 0.5 || (next == cur && dt > 0.001) {
        target
    } else {
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LH: f32 = 20.;
    const H: f32 = 200.;
    const MAX: f32 = 10_000.;

    fn run(s: &mut Scroll, from: f64) -> f64 {
        let mut t = from;
        while s.tick(t, MAX) {
            t += 0.016;
            assert!(t < from + 5., "glide never ends");
        }
        t
    }

    fn visible(s: &Scroll, caret_y: f32) -> bool {
        caret_y >= s.y && caret_y + LH <= s.y + H
    }

    #[test]
    fn test_wheel_glide_reaches_target() {
        let mut s = Scroll::default();
        s.wheel(-60., MAX, 0.);
        assert!(s.tick(0.016, MAX));
        assert!(s.y > 0. && s.y < 60.);
        run(&mut s, 0.032);
        assert_eq!(s.y, 60.);
    }

    #[test]
    fn test_wheel_events_between_frames_keep_normal_step() {
        let mut a = Scroll::default();
        a.wheel(-60., MAX, 0.);
        a.tick(0.016, MAX);
        let mut b = Scroll::default();
        b.wheel(-30., MAX, 0.);
        b.wheel(-30., MAX, 0.010);
        b.tick(0.016, MAX);
        assert_eq!(a.y, b.y);
    }

    #[test]
    fn test_drag_reveal_with_visible_caret_keeps_glide() {
        let mut s = Scroll::default();
        s.wheel(-300., MAX, 0.);
        s.tick(0.016, MAX);
        let caret = s.y + 40.; // under the pointer, on screen now
        s.reveal(caret, LH, H, Reveal::Drag);
        run(&mut s, 0.032);
        assert_eq!(s.y, 300.);
    }

    #[test]
    fn test_keyboard_reveal_mid_glide_keeps_caret_visible() {
        let mut s = Scroll::default();
        s.wheel(-300., MAX, 0.);
        s.tick(0.016, MAX);
        let caret = s.y + 20.; // visible now, but not where the glide ends
        s.reveal(caret, LH, H, Reveal::Keyboard);
        run(&mut s, 0.032);
        assert!(visible(&s, caret), "caret {caret} off screen at {}", s.y);
    }

    #[test]
    fn test_drag_reveal_clipped_bottom_row() {
        let mut s = Scroll::default();
        s.reveal(180., LH, 190., Reveal::Drag);
        assert_eq!(s.y, 10.);
    }

    #[test]
    fn test_zero_precise_delta_keeps_glide() {
        let mut s = Scroll::default();
        s.wheel(-100., MAX, 0.);
        s.pixels(0., MAX);
        run(&mut s, 0.016);
        assert_eq!(s.y, 100.);
    }

    #[test]
    fn test_precise_scroll_is_immediate_and_cancels_glide() {
        let mut s = Scroll::default();
        s.wheel(-100., MAX, 0.);
        s.pixels(-10., MAX);
        assert_eq!(s.y, 10.);
        assert!(!s.tick(0.016, MAX));
    }

    #[test]
    fn test_reverse_wheel_after_overshoot_scrolls_back_from_real_end() {
        let mut s = Scroll::default();
        s.wheel(-500., MAX, 0.);
        s.tick(0.016, 100.); // real end is 100: the stored target must shrink to it
        s.wheel(50., MAX, 0.020);
        let mut t = 0.032;
        while s.tick(t, 100.) {
            t += 0.016;
        }
        assert_eq!(s.y, 50.);
    }

    #[test]
    fn test_clock_late_in_a_long_session_still_steps() {
        let day = 86_400.0 * 7.0;
        let mut s = Scroll::default();
        s.wheel(-100., MAX, day);
        s.tick(day + 0.016, MAX);
        let a = s.y;
        s.tick(day + 0.032, MAX);
        assert!(a > 0. && s.y > a, "{a} then {}", s.y);
    }

    #[test]
    fn test_target_reclamped_when_file_shrinks() {
        let mut s = Scroll::default();
        s.wheel(-500., MAX, 0.);
        let mut t = 0.016;
        while s.tick(t, 100.) {
            t += 0.016;
            assert!(t < 5., "glide never ends");
        }
        assert_eq!(s.y, 100.);
    }

    #[test]
    fn test_glide_far_down_a_huge_file_finishes() {
        // Past 2^22 px f32 steps are 0.5 px, so easing can stall short of the target.
        let max = 8_000_000.;
        let mut s = Scroll {
            y: 4_200_000.,
            ..Default::default()
        };
        s.wheel(-60., max, 0.);
        let mut t = 0.;
        while s.tick(t, max) {
            t += 0.016;
            assert!(t < 5., "glide never ends at y={}", s.y);
        }
        assert_eq!(s.y, 4_200_060.);
    }

    #[test]
    fn test_drag_onto_clipped_row_keeps_the_wheel_glide() {
        let mut s = Scroll::default();
        s.wheel(-60., MAX, 0.);
        s.tick(0.016, MAX);
        let nudge_row = (s.y + H).floor(); // bottom row, partly cut off
        s.reveal(nudge_row, LH, H, Reveal::Drag);
        let shown = s.y;
        run(&mut s, 0.032);
        assert!(
            shown > 0. && s.y > 60.,
            "glide was dropped: ended at {}",
            s.y
        );
    }

    #[test]
    fn test_many_ticks_per_frame_far_down_still_finish() {
        // Ticks 0.2 ms apart each move < half an ulp at 8e6, so progress needs elapsed time.
        let max = 9_000_000.;
        let mut s = Scroll {
            y: 8_000_000.,
            ..Default::default()
        };
        s.wheel(-60., max, 0.);
        let mut t = 0.;
        for _ in 0..10_000 {
            t += 0.0002;
            if !s.tick(t, max) {
                break;
            }
        }
        assert_eq!(s.y, 8_000_060., "glide stalled");
        assert!(s.target.is_none());
    }

    #[test]
    fn test_same_frame_tick_far_down_keeps_easing() {
        // A tick microseconds after the notch must not snap straight to the target.
        let max = 8_000_000.;
        let mut s = Scroll {
            y: 600_000.,
            ..Default::default()
        };
        s.wheel(-60., max, 10.);
        s.tick(10.000_005, max);
        assert!(s.y < 600_060., "snapped without easing");
        assert!(s.target.is_some());
    }

    #[test]
    fn test_center_reveal_puts_offscreen_caret_mid_view() {
        let mut s = Scroll::default();
        s.reveal(1000., LH, H, Reveal::Center);
        assert_eq!(s.y, 1000. + LH / 2. - H / 2.);
    }

    #[test]
    fn test_center_reveal_leaves_visible_caret_alone() {
        let mut s = Scroll::default();
        s.reveal(60., LH, H, Reveal::Center);
        assert_eq!(s.y, 0.);
    }

    #[test]
    fn test_center_reveal_near_top_does_not_go_negative() {
        let mut s = Scroll {
            y: 500.,
            ..Default::default()
        };
        s.reveal(20., LH, H, Reveal::Center);
        assert_eq!(s.y, 0.);
    }

    #[test]
    fn test_set_y_stops_glide() {
        let mut s = Scroll::default();
        s.wheel(-60., MAX, 0.);
        s.set_y(300.);
        assert_eq!(s.y, 300.);
        assert!(!s.tick(0.016, MAX));
        assert_eq!(s.y, 300.);
    }

    const CW: f32 = 10.;
    const W: f32 = 400.; // 40 columns

    #[test]
    fn test_max_x_fits_longest_line_plus_margin() {
        assert_eq!(max_x(10, CW, W), 0.);
        let m = max_x(100, CW, W);
        assert_eq!(m, (100. + MARGIN_COLS + 1.) * CW - W);
        // A caret revealed at the end of that line is not pulled back by the clamp.
        let mut s = Scroll::default();
        s.reveal_x(100. * CW, CW, W, Reveal::Keyboard);
        assert!(s.y <= m);
        s.tick(0., m);
        assert!(100. * CW + CW + 3. * CW <= s.y + W);
    }

    #[test]
    fn test_reveal_x_scrolls_right_with_margin() {
        let mut s = Scroll::default();
        s.reveal_x(39. * CW, CW, W, Reveal::Keyboard);
        assert_eq!(s.y, (40. + MARGIN_COLS) * CW - W);
        let at = s.y;
        s.reveal_x(30. * CW, CW, W, Reveal::Keyboard); // already in view
        assert_eq!(s.y, at);
    }

    #[test]
    fn test_reveal_x_leftwards_keeps_margin_or_snaps_home() {
        let mut s = Scroll {
            y: 2000.,
            ..Default::default()
        };
        s.reveal_x(1500., CW, W, Reveal::Keyboard);
        assert_eq!(s.y, 1500. - MARGIN_COLS * CW);
        s.reveal_x(0., CW, W, Reveal::Keyboard); // Home
        assert_eq!(s.y, 0.);
        let mut s = Scroll {
            y: 2000.,
            ..Default::default()
        };
        s.reveal_x(200., CW, W, Reveal::Keyboard); // fits in the first screen
        assert_eq!(s.y, 0.);
    }

    #[test]
    fn test_reveal_x_drag_nudges_without_snapping_home() {
        let mut s = Scroll {
            y: 300.,
            ..Default::default()
        };
        s.reveal_x(250., CW, W, Reveal::Drag);
        assert_eq!(s.y, 250. - MARGIN_COLS * CW);
    }

    #[test]
    fn test_col_window_covers_view_plus_margin() {
        assert_eq!(col_window(0., CW, W), 0..44);
        assert_eq!(col_window(1000., CW, W), 96..144);
        assert_eq!(col_window(1005., CW, W), 96..145);
    }
}
