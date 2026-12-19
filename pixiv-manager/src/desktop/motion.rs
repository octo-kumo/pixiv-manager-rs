//! The grid clips an oversized image on the GPU. Only recently hovered
//! items need spring state. Rest positions come from the live scroll handle.
use super::*;
use pixiv_manager::app::state::ParallaxMode;
use pixiv_manager::app::state::Settings;
use std::collections::HashMap;
use std::{cell::RefCell, rc::Rc};

#[derive(Default, Clone)]
pub(super) struct Motion {
    springs: Rc<RefCell<HashMap<u64, [f32; 2]>>>,
    scheduled: Rc<std::cell::Cell<bool>>,
    scrolled: Rc<std::cell::Cell<Option<std::time::Instant>>>,
}

impl Motion {
    pub fn edge_glow(&self, window: &Window) -> f32 {
        let Some(start) = self.scrolled.get() else {
            return 0.;
        };
        let intensity = (1. - start.elapsed().as_secs_f32() / 0.42).max(0.);
        if intensity > 0. {
            self.request(window)
        } else {
            self.scrolled.set(None)
        }
        intensity
    }

    // Request at most one animation callback even if several tiles are
    // settling. Input-driven redraws never wait for this animation budget.
    pub fn request(&self, window: &Window) {
        if self.scheduled.replace(true) {
            return;
        }
        let delay = pixiv_manager::frame::animation_gate();
        let deadline =
            std::time::Instant::now() + delay.saturating_sub(std::time::Duration::from_millis(2));
        self.schedule(window, deadline);
    }
    fn schedule(&self, window: &Window, deadline: std::time::Instant) {
        let this = self.clone();
        window.on_next_frame(move |window, _| {
            if std::time::Instant::now() < deadline {
                this.schedule(window, deadline);
            } else {
                this.scheduled.set(false);
                window.refresh();
            }
        });
    }
}

pub(super) struct Grid {
    pub scroll: ScrollHandle,
    pub cols: usize,
    pub side: f32,
    pub motion: Motion,
}
impl Grid {
    pub fn crop(
        &self,
        index: usize,
        id: u64,
        settings: &Settings,
        dimensions: (u32, u32),
        window: &Window,
    ) -> (f32, f32, f32, f32) {
        let side = self.side;
        if !settings.parallax || (!settings.parallax_mouse && !settings.parallax_scroll) {
            return (side, side, 0., 0.);
        }
        let bounds = self.scroll.bounds();
        let width = f32::from(bounds.size.width).max(1.);
        let height = f32::from(bounds.size.height).max(1.);
        let x = (index % self.cols) as f32 * side + side * 0.5;
        let y = (index / self.cols) as f32 * side + side * 0.5 + f32::from(self.scroll.offset().y);
        let mouse = window.mouse_position();
        let dx = x - f32::from(mouse.x - bounds.origin.x);
        let dy = y - f32::from(mouse.y - bounds.origin.y);
        let hovered = settings.parallax_mouse
            && bounds.contains(&mouse)
            && dx.abs() < side * 0.5
            && dy.abs() < side * 0.5;
        let clamp = |v: f32| v.clamp(-1., 1.);
        let rest = if settings.parallax_scroll {
            rest_offset(settings.parallax_mode, x, y, side, width, height)
        } else {
            [0., 0.]
        };
        let target = if hovered {
            [clamp(3. * dx / side), clamp(3. * dy / side)]
        } else {
            [0., 0.]
        };
        let mut springs = self.motion.springs.borrow_mut();
        if springs.len() > 128 {
            springs.clear()
        }
        let mut shift = springs.get(&id).copied().unwrap_or_default();
        let mut moving = false;
        for (v, t) in shift.iter_mut().zip(target) {
            if (t - *v).abs() > 0.001 {
                *v += 0.14 * (t - *v);
                moving = true
            } else {
                *v = t
            }
        }
        if moving {
            self.motion.request(window)
        }
        if moving || hovered {
            springs.insert(id, shift);
        } else {
            springs.remove(&id);
        }
        // Animate only the pointer displacement. The viewport always moves
        // with the scroll handle, including while a mouse spring is settling.
        let (w, h) = dimensions;
        let scale = 1.2 * side / w.min(h).max(1) as f32;
        let (w, h) = (w as f32 * scale, h as f32 * scale);
        (
            w,
            h,
            (w - side) * 0.5 * (clamp(rest[0] + shift[0]) - 1.),
            (h - side) * 0.5 * (clamp(rest[1] + shift[1]) - 1.),
        )
    }
}

fn rest_offset(mode: ParallaxMode, x: f32, y: f32, side: f32, width: f32, height: f32) -> [f32; 2] {
    let span = match mode {
        ParallaxMode::Linear => height + side,
        ParallaxMode::Centered => height,
    };
    [
        (1. - 2. * x / width).clamp(-1., 1.),
        ((height - 2. * y) / span).clamp(-1., 1.),
    ]
}

pub(super) struct Glide {
    target: f32,
    last: std::time::Instant,
}

// GPUI reports three lines per standard wheel notch. Advance to the
// next half-row boundary even after a precise scroll or a clamped last row.
fn wheel_target(offset: f32, lines: f32, side: f32, max: f32) -> f32 {
    let step = side * 0.5;
    let units = offset / step;
    let anchor = if lines > 0. {
        (units + 0.001).floor()
    } else {
        (units - 0.001).ceil()
    };
    let count = (lines.abs() / 3.).round().max(1.);
    ((anchor + lines.signum() * count) * step).clamp(-max, 0.)
}

impl Desktop {
    // Handle notches on the row before the uniform list applies its native
    // jump. Precise trackpads already supply a continuous momentum curve.
    pub(super) fn wheel(&mut self, event: &ScrollEvent, side: f32, cx: &mut Context<Self>) {
        intelligence::runtime::interacting();
        let scroll = self.scroll.0.borrow().base_handle.clone();
        let max = f32::from(scroll.max_offset().y);
        let current = f32::from(scroll.offset().y);
        let delta = f32::from(event.delta.pixel_delta(px(1.)).y);
        if delta == 0. {
            return;
        }
        if event.delta.precise() {
            self.glide = None;
            scroll.set_offset(point(px(0.), px((current + delta).clamp(-max, 0.))));
        } else {
            let base = self.glide.as_ref().map_or(current, |g| g.target);
            let target = wheel_target(base, delta, side, max);
            let glide = self.glide.get_or_insert_with(|| Glide {
                target,
                last: std::time::Instant::now(),
            });
            glide.target = target;
        }
        self.motion.scrolled.set(Some(std::time::Instant::now()));
        cx.stop_propagation();
        cx.notify();
    }
    pub(super) fn advance_scroll(&mut self, window: &Window) {
        let Some(glide) = &mut self.glide else { return };
        let scroll = self.scroll.0.borrow().base_handle.clone();
        let current = f32::from(scroll.offset().y);
        let now = std::time::Instant::now();
        let elapsed = now.duration_since(glide.last).as_secs_f32();
        glide.last = now;
        let target = glide.target.clamp(-f32::from(scroll.max_offset().y), 0.);
        let remaining = (current - target) * (-elapsed * 18.).exp();
        if remaining.abs() < 0.4 {
            scroll.set_offset(point(px(0.), px(target)));
            self.glide = None;
        } else {
            scroll.set_offset(point(px(0.), px(target + remaining)));
            self.motion.request(window);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::{rest_offset, ParallaxMode};
    #[test]
    fn wheel_steps_land_on_row_edges() {
        for side in [100., 234., 1000. / 3., 480.] {
            let step = |at, lines| super::wheel_target(at, lines, side, 3000.);
            assert_eq!(step(0., -3.), -side * 0.5);
            assert_eq!(step(step(0., -3.), -3.), -side);
            assert_eq!(step(0., -6.), -side);
            assert_eq!(step(-side * 1.1, 3.), -side);
            assert_eq!(step(0., 3.), 0.);
            assert_eq!(step(-2999., -6.), -3000.);
        }
    }
    type Rect = [f32; 4];
    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        [x, y, w, h]
    }
    fn offset(mode: ParallaxMode, tile: &Rect, viewport: &Rect) -> (f32, f32) {
        let [x, y, w, h] = *tile;
        let [left, top, width, height] = *viewport;
        rest_offset(mode, x + w / 2. - left, y + h / 2. - top, h, width, height).into()
    }

    #[test]
    fn rest_offset_centered_tile_is_zero() {
        // Tile center == viewport center (400, 300) → no offset (centered mode).
        let (x, y) = offset(
            ParallaxMode::Centered,
            &rect(300.0, 200.0, 200.0, 200.0),
            &rect(0.0, 0.0, 800.0, 600.0),
        );
        assert!((x - 0.0).abs() < 1e-3 && (y - 0.0).abs() < 1e-3);
    }

    #[test]
    fn rest_offset_above_viewport_center_is_positive() {
        // Tile center above the viewport center → positive y (reveals the
        // upper part of the image), mirroring the old app's formula.
        let (x, y) = offset(
            ParallaxMode::Centered,
            &rect(300.0, -200.0, 200.0, 200.0),
            &rect(0.0, 0.0, 800.0, 600.0),
        );
        assert!(y > 0.0);
        assert!(x.abs() < 1e-3);
        // Fully outside the viewport top → clamped to +1.
        let (_, y) = offset(
            ParallaxMode::Centered,
            &rect(300.0, -5000.0, 200.0, 200.0),
            &rect(0.0, 0.0, 800.0, 600.0),
        );
        assert!((y - 1.0).abs() < 1e-3);
    }

    #[test]
    fn rest_offset_clamped_to_unit() {
        // A tile far outside the viewport still clamps to ±1 (centered mode).
        let (_, y) = offset(
            ParallaxMode::Centered,
            &rect(300.0, -5000.0, 200.0, 200.0),
            &rect(0.0, 0.0, 800.0, 600.0),
        );
        assert!((y - 1.0).abs() < 1e-3);
        let (_, y) = offset(
            ParallaxMode::Centered,
            &rect(300.0, 5000.0, 200.0, 200.0),
            &rect(0.0, 0.0, 800.0, 600.0),
        );
        assert!((y + 1.0).abs() < 1e-3);
    }

    #[test]
    fn linear_entry_shows_bottom_crop() {
        // ENTRY: the tile's top edge is at the viewport's bottom edge →
        // offset −1 → the crop shows the image's BOTTOM.
        let vp = rect(0.0, 0.0, 800.0, 600.0);
        let tile = rect(300.0, 600.0, 200.0, 200.0); // top == viewport bottom
        let (_, y) = offset(ParallaxMode::Linear, &tile, &vp);
        assert!((y - (-1.0)).abs() < 1e-3, "entry y {y} must be −1");
    }

    #[test]
    fn linear_exit_shows_top_crop() {
        // EXIT: the tile's bottom edge is at the viewport's top edge →
        // offset +1 → the crop shows the image's TOP.
        let vp = rect(0.0, 0.0, 800.0, 600.0);
        let tile = rect(300.0, -200.0, 200.0, 200.0); // bottom == viewport top
        let (_, y) = offset(ParallaxMode::Linear, &tile, &vp);
        assert!((y - 1.0).abs() < 1e-3, "exit y {y} must be +1");
    }

    #[test]
    fn linear_mid_traversal_is_centered() {
        // Halfway between entry and exit the crop is exactly centered.
        let vp = rect(0.0, 0.0, 800.0, 600.0);
        // p = (600 − y)/(600+200) = 0.5 → y = 200.
        let tile = rect(300.0, 200.0, 200.0, 200.0);
        let (_, y) = offset(ParallaxMode::Linear, &tile, &vp);
        assert!((y - 0.0).abs() < 1e-3, "mid-traversal y {y} must be 0");
    }

    #[test]
    fn linear_changes_continuously_with_vertical_position() {
        // As the tile moves down through the viewport the offset changes
        // continuously (strictly decreasing) — the mode's whole point.
        let vp = rect(0.0, 0.0, 800.0, 600.0);
        let mut prev = f32::MAX;
        for i in 0..=8 {
            let y = -200.0 + i as f32 * 100.0; // exit (+1) → entry (−1)
            let tile = rect(300.0, y, 200.0, 200.0);
            let (_, v) = offset(ParallaxMode::Linear, &tile, &vp);
            assert!(v < prev, "{v} must be below {prev} at tile y={y}");
            prev = v;
        }
        // Beyond the anchors it clamps (buffer rows off-screen).
        let (_, above) = offset(
            ParallaxMode::Linear,
            &rect(300.0, -900.0, 200.0, 200.0),
            &vp,
        );
        assert!((above - 1.0).abs() < 1e-3);
        let (_, below) = offset(
            ParallaxMode::Linear,
            &rect(300.0, 1300.0, 200.0, 200.0),
            &vp,
        );
        assert!((below - (-1.0)).abs() < 1e-3);
    }

    #[test]
    fn linear_differs_from_centered_on_visible_tiles() {
        // Regression: linear used to compute the exact centered formula, so
        // switching modes changed nothing (the ±1 clamp never binds for
        // visible tiles). The traversal ramp must produce different offsets.
        let vp = rect(0.0, 0.0, 800.0, 600.0);
        let tile = rect(300.0, 0.0, 200.0, 200.0); // top row of tiles
        let (_, linear) = offset(ParallaxMode::Linear, &tile, &vp);
        let (_, centered) = offset(ParallaxMode::Centered, &tile, &vp);
        assert!(
            (linear - centered).abs() > 0.1,
            "linear {linear} vs centered {centered}"
        );
    }
}
