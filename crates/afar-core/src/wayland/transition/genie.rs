use std::marker::PhantomData;

use smithay::utils::Rectangle;

/// Analytic S-curve funnel warp ("genie" / vortex suction) mapping a full window
/// rectangle continuously into or out of a Dock icon slot.
#[derive(Debug)]
pub struct Spec<K> {
    pub y_top: f64,
    pub y_bot: f64,
    pub c_trail: f64,
    pub c_lead: f64,
    pub w_trail: f64,
    pub w_lead: f64,
    pub pinch: f64,
    pub stretch: f64,
    pub bottom_dock: bool,
    _kind: PhantomData<fn() -> K>,
}

impl<K> Clone for Spec<K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K> Copy for Spec<K> {}

impl<K> PartialEq for Spec<K> {
    fn eq(&self, other: &Self) -> bool {
        (
            self.y_top,
            self.y_bot,
            self.c_trail,
            self.c_lead,
            self.w_trail,
            self.w_lead,
            self.pinch,
            self.stretch,
            self.bottom_dock,
        ) == (
            other.y_top,
            other.y_bot,
            other.c_trail,
            other.c_lead,
            other.w_trail,
            other.w_lead,
            other.pinch,
            other.stretch,
            other.bottom_dock,
        )
    }
}

impl<K> Spec<K> {
    /// Builds the funnel geometry at suction `progress` in `0.0..=1.0`
    /// (`0.0` = full unwarped window, `1.0` = collapsed inside `dock`).
    pub fn new(window: Rectangle<f64, K>, dock: Rectangle<f64, K>, progress: f64) -> Self {
        let p = progress.clamp(0., 1.);
        let u = 1. - p;
        let w_cx = window.loc.x + window.size.w * 0.5;
        let w_cy = window.loc.y + window.size.h * 0.5;
        let d_cx = dock.loc.x + dock.size.w * 0.5;
        let d_cy = dock.loc.y + dock.size.h * 0.5;
        let bottom_dock = d_cy >= w_cy;

        let (w_y0, w_y1) = (window.loc.y, window.loc.y + window.size.h);
        let (d_y0, d_y1) = (dock.loc.y, dock.loc.y + dock.size.h);
        let u_y_trail = u.powf(0.78);
        let u_y_lead = u.powf(1.25);
        let (y_top, raw_bot) = if bottom_dock {
            (
                d_y0 + (w_y0 - d_y0) * u_y_trail,
                d_y1 + (w_y1 - d_y1) * u_y_lead,
            )
        } else {
            (
                d_y0 + (w_y0 - d_y0) * u_y_lead,
                d_y1 + (w_y1 - d_y1) * u_y_trail,
            )
        };
        let y_bot = raw_bot.max(y_top + 1.);

        // Leading snout facing the Dock pinches rapidly into the icon width while the
        // trailing crown stays wide, forming a curved suction funnel silhouette.
        let w_trail = (dock.size.w + (window.size.w - dock.size.w) * u.powf(0.62)).max(1.);
        let w_lead = (dock.size.w + (window.size.w - dock.size.w) * u.powf(2.60)).max(1.);
        let c_trail = d_cx + (w_cx - d_cx) * u.powf(1.35);
        let c_lead = d_cx + (w_cx - d_cx) * u.powf(2.40);

        let bell = 4. * p * (1. - p);
        let pinch = 0.18 * bell;
        let stretch = 1. + 0.55 * bell;

        Self {
            y_top,
            y_bot,
            c_trail,
            c_lead,
            w_trail,
            w_lead,
            pinch,
            stretch,
            bottom_dock,
            _kind: PhantomData,
        }
    }

    /// Tight axis-aligned bounding rectangle enclosing the entire curved funnel.
    pub fn bounds(&self) -> Rectangle<f64, K> {
        let x0_trail = self.c_trail - self.w_trail * 0.5;
        let x1_trail = self.c_trail + self.w_trail * 0.5;
        let x0_lead = self.c_lead - self.w_lead * 0.5;
        let x1_lead = self.c_lead + self.w_lead * 0.5;
        let x_min = x0_trail.min(x0_lead);
        let x_max = x1_trail.max(x1_lead);
        Rectangle::new(
            (x_min, self.y_top).into(),
            ((x_max - x_min).max(1.), (self.y_bot - self.y_top).max(1.)).into(),
        )
    }

    pub fn bounds_i32(&self) -> Rectangle<i32, K> {
        let b = self.bounds();
        let x0 = b.loc.x.floor() as i32;
        let y0 = b.loc.y.floor() as i32;
        let x1 = (b.loc.x + b.size.w).ceil() as i32;
        let y1 = (b.loc.y + b.size.h).ceil() as i32;
        Rectangle::new((x0, y0).into(), ((x1 - x0).max(1), (y1 - y0).max(1)).into())
    }

    /// Evaluates `(x_left, x_right, v_tex)` at coordinate `y` inside `[y_top, y_bot]`.
    pub fn sample_row(&self, y: f64) -> Option<(f64, f64, f64)> {
        let h = (self.y_bot - self.y_top).max(1.);
        let v = (y - self.y_top) / h;
        if !(0.0..=1.0).contains(&v) {
            return None;
        }
        let s = if self.bottom_dock { v } else { 1. - v };
        let s_sh = s.powf(0.85);
        let sigma = s_sh * s_sh * (3. - 2. * s_sh);
        let cx = self.c_trail + (self.c_lead - self.c_trail) * sigma;
        let w_base = self.w_trail + (self.w_lead - self.w_trail) * sigma;
        let mid = 4. * s * (1. - s);
        let waist = 1. - self.pinch * mid * mid;
        let w = (w_base * waist).max(1.);
        let s_tex = s.powf(self.stretch);
        let v_tex = if self.bottom_dock { s_tex } else { 1. - s_tex };
        Some((cx - w * 0.5, cx + w * 0.5, v_tex.clamp(0., 1.)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::utils::Logical;

    #[test]
    fn genie_funnel_pinches_dock_snout_first_and_matches_endpoints_cleanly() {
        let win: Rectangle<f64, Logical> = Rectangle::new((200., 100.).into(), (800., 600.).into());
        let dock: Rectangle<f64, Logical> = Rectangle::new((580., 1018.).into(), (44., 44.).into());

        let start = Spec::new(win, dock, 0.);
        assert_eq!(start.bounds(), win);

        let end = Spec::new(win, dock, 1.);
        assert_eq!(end.bounds(), dock);

        let mid = Spec::new(win, dock, 0.42);
        let (top_l, top_r, top_v) = mid.sample_row(mid.y_top).unwrap();
        let (bot_l, bot_r, bot_v) = mid.sample_row(mid.y_bot).unwrap();
        let top_w = top_r - top_l;
        let bot_w = bot_r - bot_l;
        assert!(
            top_w > bot_w * 2.2,
            "expected wide trailing crown ({top_w}) vs pinched vortex snout ({bot_w})"
        );
        assert!((top_v - 0.).abs() < 1e-6);
        assert!((bot_v - 1.).abs() < 1e-6);
    }
}
