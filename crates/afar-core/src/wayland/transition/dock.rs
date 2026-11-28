use std::marker::PhantomData;

use smithay::utils::{Logical, Rectangle};

use super::super::motion::DockAnimation;

/// Screen edge hosting the target Dock slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockEdge {
    Bottom,
    Top,
    Left,
    Right,
}

impl DockEdge {
    /// Returns `true` when the dock is oriented vertically along the Left or Right screen edge.
    pub fn is_horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    /// Returns `true` when window-to-dock flow moves toward increasing screen coordinates.
    pub fn flow_positive(self) -> bool {
        matches!(self, Self::Bottom | Self::Right)
    }

    /// Infers dock edge from output bounds, slot rectangle, and optional multi-slot dock cluster.
    pub fn from_output_bounds(
        bounds: Rectangle<f64, Logical>,
        dock: Rectangle<f64, Logical>,
        cluster: Option<Rectangle<f64, Logical>>,
    ) -> Self {
        let d_cx = dock.loc.x + dock.size.w * 0.5;
        let d_cy = dock.loc.y + dock.size.h * 0.5;
        let right_edge = bounds.loc.x + bounds.size.w;
        let bottom_edge = bounds.loc.y + bounds.size.h;

        if let Some(cluster) = cluster {
            if cluster.size.h > cluster.size.w * 1.25 {
                let left_dist = (d_cx - bounds.loc.x).max(0.);
                let right_dist = (right_edge - d_cx).max(0.);
                return if left_dist <= right_dist {
                    Self::Left
                } else {
                    Self::Right
                };
            }
            if cluster.size.w > cluster.size.h * 1.25 {
                let bottom_dist = (bottom_edge - d_cy).max(0.);
                let top_dist = (d_cy - bounds.loc.y).max(0.);
                return if bottom_dist <= top_dist {
                    Self::Bottom
                } else {
                    Self::Top
                };
            }
        }

        let candidates = [
            (Self::Bottom, (bottom_edge - (dock.loc.y + dock.size.h)).max(0.)),
            (Self::Left, (dock.loc.x - bounds.loc.x).max(0.)),
            (Self::Right, (right_edge - (dock.loc.x + dock.size.w)).max(0.)),
            (Self::Top, (dock.loc.y - bounds.loc.y).max(0.)),
        ];
        candidates
            .into_iter()
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map_or(Self::Bottom, |(edge, _)| edge)
    }

    /// Fallback edge heuristic when output bounds are unavailable.
    pub fn from_window<K>(window: Rectangle<f64, K>, dock: Rectangle<f64, K>) -> Self {
        let w_cx = window.loc.x + window.size.w * 0.5;
        let w_cy = window.loc.y + window.size.h * 0.5;
        let d_cx = dock.loc.x + dock.size.w * 0.5;
        let d_cy = dock.loc.y + dock.size.h * 0.5;
        let dx = d_cx - w_cx;
        let dy = d_cy - w_cy;
        if dy.abs() < window.size.h * 0.5 && dx.abs() > window.size.w * 0.6 {
            if dx < 0. { Self::Left } else { Self::Right }
        } else if dy >= 0. {
            Self::Bottom
        } else {
            Self::Top
        }
    }
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

/// Unified analytic transition geometry for Dock launch, minimize, and restore animations.
#[derive(Debug)]
pub struct Spec<K> {
    pub style: DockAnimation,
    pub edge: DockEdge,
    pub flow_min: f64,
    pub flow_max: f64,
    pub edge_x: [f64; 4],
    pub flow_param: f64,
    pub aux_param: f64,
    pub curve: [f64; 2],
    pub corner_radius: f64,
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
            self.style,
            self.edge,
            self.flow_min,
            self.flow_max,
            self.edge_x,
            self.flow_param,
            self.aux_param,
            self.curve,
            self.corner_radius,
        ) == (
            other.style,
            other.edge,
            other.flow_min,
            other.flow_max,
            other.edge_x,
            other.flow_param,
            other.aux_param,
            other.curve,
            other.corner_radius,
        )
    }
}

impl<K> Spec<K> {
    /// Builds transition parameters at suction `progress` in `0.0..=1.0`
    /// (`0.0` = unwarped full window, `1.0` = collapsed inside `dock`).
    pub fn new(
        style: DockAnimation,
        edge: DockEdge,
        window: Rectangle<f64, K>,
        dock: Rectangle<f64, K>,
        progress: f64,
        corner_radius: f64,
    ) -> Self {
        let p = progress.clamp(0., 1.);
        let u = 1. - p;
        let bell = 4. * p * (1. - p);
        let horiz = edge.is_horizontal();
        let pos = edge.flow_positive();

        let (w_c0, w_span, w_f0, w_flow) = if horiz {
            (window.loc.y, window.size.h, window.loc.x, window.size.w)
        } else {
            (window.loc.x, window.size.w, window.loc.y, window.size.h)
        };
        let (d_c0, d_span, d_f0, d_flow) = if horiz {
            (dock.loc.y, dock.size.h, dock.loc.x, dock.size.w)
        } else {
            (dock.loc.x, dock.size.w, dock.loc.y, dock.size.h)
        };
        let w_c1 = w_c0 + w_span;
        let d_c1 = d_c0 + d_span;
        let w_f1 = w_f0 + w_flow;
        let d_f1 = d_f0 + d_flow;
        let w_cc = w_c0 + w_span * 0.5;
        let d_cc = d_c0 + d_span * 0.5;
        let w_fc = w_f0 + w_flow * 0.5;
        let d_fc = d_f0 + d_flow * 0.5;

        let flow_bounds = |u_trail: f64, u_lead: f64| -> (f64, f64) {
            let (f0, f1) = if pos {
                (lerp(d_f0, w_f0, u_trail), lerp(d_f1, w_f1, u_lead))
            } else {
                (lerp(d_f0, w_f0, u_lead), lerp(d_f1, w_f1, u_trail))
            };
            (f0, f1.max(f0 + 1.))
        };

        let (flow_min, flow_max, edge_x, flow_param, aux_param, curve, radius) = match style {
            DockAnimation::Genie => {
                let (flow_min, flow_max) = flow_bounds(u.powf(0.78), u.powf(1.25));
                let w_trail = lerp(d_span, w_span, u.powf(0.62)).max(1.);
                let w_lead = lerp(d_span, w_span, u.powf(2.60)).max(1.);
                let c_trail = lerp(d_cc, w_cc, u.powf(1.35));
                let c_lead = lerp(d_cc, w_cc, u.powf(2.40));
                (
                    flow_min,
                    flow_max,
                    [
                        c_trail - w_trail * 0.5,
                        c_lead - w_lead * 0.5,
                        c_trail + w_trail * 0.5,
                        c_lead + w_lead * 0.5,
                    ],
                    1. + 0.55 * bell,
                    0.18 * bell,
                    [0.85, 0.85],
                    0.,
                )
            }
            DockAnimation::Suck => {
                let (flow_min, flow_max) = flow_bounds(u.powf(0.70), u.powf(1.50));
                let near_hi = d_cc >= w_cc;
                let (u_lo_trail, u_lo_lead, u_hi_trail, u_hi_lead, exp_lo, exp_hi) = if near_hi {
                    (0.42, 1.70, 0.92, 3.15, 1.55, 0.58)
                } else {
                    (0.92, 3.15, 0.42, 1.70, 0.58, 1.55)
                };
                let hi_trail = lerp(d_c1, w_c1, u.powf(u_hi_trail));
                let hi_lead = lerp(d_c1, w_c1, u.powf(u_hi_lead));
                let lo_trail = lerp(d_c0, w_c0, u.powf(u_lo_trail)).min(hi_trail - 1.);
                let lo_lead = lerp(d_c0, w_c0, u.powf(u_lo_lead)).min(hi_lead - 1.);
                (
                    flow_min,
                    flow_max,
                    [lo_trail, lo_lead, hi_trail, hi_lead],
                    1. + 0.45 * bell,
                    0.08 * bell,
                    [exp_lo, exp_hi],
                    0.,
                )
            }
            DockAnimation::Scale => {
                let flow_min = lerp(w_f0, d_f0, p);
                let flow_max = lerp(w_f1, d_f1, p).max(flow_min + 1.);
                let lo = lerp(w_c0, d_c0, p);
                let hi = lerp(w_c1, d_c1, p).max(lo + 1.);
                let scale_factor = ((hi - lo) / w_span.max(1.))
                    .min((flow_max - flow_min) / w_flow.max(1.))
                    .clamp(0., 1.);
                (
                    flow_min,
                    flow_max,
                    [lo, lo, hi, hi],
                    1.,
                    0.,
                    [0., 0.],
                    corner_radius.max(0.) * scale_factor,
                )
            }
            DockAnimation::Card => {
                let fc = lerp(w_fc, d_fc, p);
                let cc = lerp(w_cc, d_cc, p);
                let base_w = lerp(w_span, d_span, p).max(1.);
                let base_h = (lerp(w_flow, d_flow, p) * (1. - 0.14 * bell)).max(1.);
                let flow_min = fc - base_h * 0.5;
                let flow_max = fc + base_h * 0.5;
                let w_trail = (base_w * (1. - 0.34 * bell)).max(1.);
                let w_lead = (base_w * (1. + 0.06 * bell)).max(1.);
                (
                    flow_min,
                    flow_max,
                    [
                        cc - w_trail * 0.5,
                        cc - w_lead * 0.5,
                        cc + w_trail * 0.5,
                        cc + w_lead * 0.5,
                    ],
                    0.36 * bell,
                    0.,
                    [0.16 * bell, 0.],
                    0.,
                )
            }
            DockAnimation::Fold => {
                let flow_min = lerp(w_f0, d_f0, p);
                let flow_max = lerp(w_f1, d_f1, p).max(flow_min + 1.);
                let w_trail = lerp(w_span, d_span, p.powf(0.85)).max(1.);
                let w_lead = lerp(w_span, d_span, p.powf(1.25)).max(1.);
                let c_trail = lerp(w_cc, d_cc, p.powf(0.95));
                let c_lead = lerp(w_cc, d_cc, p.powf(1.15));
                (
                    flow_min,
                    flow_max,
                    [
                        c_trail - w_trail * 0.5,
                        c_lead - w_lead * 0.5,
                        c_trail + w_trail * 0.5,
                        c_lead + w_lead * 0.5,
                    ],
                    4.,
                    0.26 * bell,
                    [bell, 0.],
                    0.,
                )
            }
            DockAnimation::Vortex => {
                let cc = lerp(w_cc, d_cc, p);
                let fc = lerp(w_fc, d_fc, p);
                let pull = 1. - 0.08 * bell;
                let half_c = (0.5 * lerp(w_span, d_span, p) * pull).max(0.5);
                let half_f = (0.5 * lerp(w_flow, d_flow, p) * pull).max(0.5);
                let spin_dir = if d_cc >= w_cc { 1. } else { -1. };
                let angle = spin_dir * 0.52 * bell;
                let swirl = spin_dir * 0.22 * bell;
                let abs_a = angle.abs();
                let (sin_a, cos_a) = abs_a.sin_cos();
                let rot_hc = half_c * cos_a + half_f * sin_a;
                let rot_hf = half_c * sin_a + half_f * cos_a;
                let scale_factor = ((2. * half_c) / w_span.max(1.))
                    .min((2. * half_f) / w_flow.max(1.))
                    .clamp(0., 1.);
                (
                    fc - rot_hf,
                    fc + rot_hf,
                    [cc, fc, half_c, half_f],
                    angle,
                    swirl,
                    [rot_hc, rot_hf],
                    corner_radius.max(0.) * scale_factor,
                )
            }
        };

        Self {
            style,
            edge,
            flow_min,
            flow_max,
            edge_x,
            flow_param,
            aux_param,
            curve,
            corner_radius: radius,
            _kind: PhantomData,
        }
    }

    /// Tight axis-aligned bounding rectangle enclosing the deformed or rotated transition.
    pub fn bounds(&self) -> Rectangle<f64, K> {
        let (cross_min, cross_max) = if self.style == DockAnimation::Vortex {
            (self.edge_x[0] - self.curve[0], self.edge_x[0] + self.curve[0])
        } else {
            (
                self.edge_x[0].min(self.edge_x[1]),
                self.edge_x[2].max(self.edge_x[3]),
            )
        };
        if self.edge.is_horizontal() {
            Rectangle::new(
                (self.flow_min, cross_min).into(),
                (
                    (self.flow_max - self.flow_min).max(1.),
                    (cross_max - cross_min).max(1.),
                )
                    .into(),
            )
        } else {
            Rectangle::new(
                (cross_min, self.flow_min).into(),
                (
                    (cross_max - cross_min).max(1.),
                    (self.flow_max - self.flow_min).max(1.),
                )
                    .into(),
            )
        }
    }

    pub fn bounds_i32(&self) -> Rectangle<i32, K> {
        let b = self.bounds();
        let x0 = b.loc.x.floor() as i32;
        let y0 = b.loc.y.floor() as i32;
        let x1 = (b.loc.x + b.size.w).ceil() as i32;
        let y1 = (b.loc.y + b.size.h).ceil() as i32;
        Rectangle::new((x0, y0).into(), ((x1 - x0).max(1), (y1 - y0).max(1)).into())
    }

    /// Evaluates `(c_lo, c_hi, t_tex_flow)` at flow coordinate `flow` for slice-based styles.
    pub fn sample_slice(&self, flow: f64) -> Option<(f64, f64, f64)> {
        let h = (self.flow_max - self.flow_min).max(1.);
        let v = (flow - self.flow_min) / h;
        if !(0.0..=1.0).contains(&v) {
            return None;
        }
        let pos = self.edge.flow_positive();
        let s = if pos { v } else { 1. - v };

        let (c_lo, c_hi, s_tex) = match self.style {
            DockAnimation::Genie | DockAnimation::Suck => {
                let smooth = |x: f64, exp: f64| {
                    let sh = x.clamp(0., 1.).powf(exp.max(0.01));
                    sh * sh * (3. - 2. * sh)
                };
                let sigma_lo = smooth(s, self.curve[0]);
                let sigma_hi = smooth(s, self.curve[1]);
                let raw_lo = lerp(self.edge_x[0], self.edge_x[1], sigma_lo);
                let raw_hi = lerp(self.edge_x[2], self.edge_x[3], sigma_hi);
                let mid = 4. * s * (1. - s);
                let waist = (1. - self.aux_param * mid * mid).max(0.05);
                let c_mid = 0.5 * (raw_lo + raw_hi);
                let half_w = (0.5 * (raw_hi - raw_lo) * waist).max(0.5);
                (
                    c_mid - half_w,
                    c_mid + half_w,
                    s.clamp(0., 1.).powf(self.flow_param),
                )
            }
            DockAnimation::Scale => (self.edge_x[0], self.edge_x[2], s),
            DockAnimation::Card => {
                let c_lo = lerp(self.edge_x[0], self.edge_x[1], s);
                let c_hi = lerp(self.edge_x[2], self.edge_x[3], s);
                let k = self.flow_param;
                let s_tex = (s * (1. + k) / (1. + k * s).max(1e-4)).clamp(0., 1.);
                (c_lo, c_hi, s_tex)
            }
            DockAnimation::Fold => {
                let env_lo = lerp(self.edge_x[0], self.edge_x[1], s);
                let env_hi = lerp(self.edge_x[2], self.edge_x[3], s);
                let env_c = 0.5 * (env_lo + env_hi);
                let env_w = (env_hi - env_lo).max(1.);
                let angle = s * std::f64::consts::PI * self.flow_param.max(1.);
                let pinch = 1. - self.aux_param * angle.sin().abs();
                let w = (env_w * pinch).max(1.);
                let bell = self.curve[0];
                let s_tex = (s + (0.04 * bell / self.flow_param.max(1.)) * (2. * angle).sin())
                    .clamp(0., 1.);
                (env_c - w * 0.5, env_c + w * 0.5, s_tex)
            }
            DockAnimation::Vortex => return None,
        };

        let t_tex = if pos { s_tex } else { 1. - s_tex };
        Some((c_lo, c_hi, t_tex.clamp(0., 1.)))
    }

    /// Scanline slice `[x_left, x_right, v_tex]` for the Pixman fallback of `DockAnimation::Vortex`.
    pub fn sample_vortex_row(&self, screen_y: f64) -> Option<(f64, f64, f64)> {
        if self.style != DockAnimation::Vortex {
            return None;
        }
        let horiz = self.edge.is_horizontal();
        let (cx, cy, hx, hy) = if horiz {
            (self.edge_x[1], self.edge_x[0], self.edge_x[3], self.edge_x[2])
        } else {
            (self.edge_x[0], self.edge_x[1], self.edge_x[2], self.edge_x[3])
        };
        let dy = screen_y - cy;
        let (sin_a, cos_a) = self.flow_param.sin_cos();
        // Rotate points of rect ([-hx, hx], [-hy, hy]) by `angle`:
        // x = cos*lx - sin*ly + cx,  y = sin*lx + cos*ly + cy
        let corners = [(-hx, -hy), (hx, -hy), (hx, hy), (-hx, hy)].map(|(lx, ly)| {
            (cx + cos_a * lx - sin_a * ly, cy + sin_a * lx + cos_a * ly)
        });
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        for i in 0..4 {
            let (x0, y0) = corners[i];
            let (x1, y1) = corners[(i + 1) % 4];
            if (y0 <= screen_y && y1 >= screen_y) || (y1 <= screen_y && y0 >= screen_y) {
                let span_y = y1 - y0;
                if span_y.abs() <= 1e-9 {
                    min_x = min_x.min(x0).min(x1);
                    max_x = max_x.max(x0).max(x1);
                } else {
                    let t = ((screen_y - y0) / span_y).clamp(0., 1.);
                    let x = lerp(x0, x1, t);
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                }
            }
        }
        if !min_x.is_finite() || max_x <= min_x {
            return None;
        }
        let local_y = (-sin_a * ((0.5 * (min_x + max_x)) - cx) + cos_a * dy) / (2. * hy) + 0.5;
        Some((min_x, max_x, local_y.clamp(0., 1.)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_STYLES: [DockAnimation; 6] = [
        DockAnimation::Genie,
        DockAnimation::Scale,
        DockAnimation::Card,
        DockAnimation::Suck,
        DockAnimation::Fold,
        DockAnimation::Vortex,
    ];

    fn all_edges() -> [(DockEdge, Rectangle<f64, Logical>); 4] {
        [
            (DockEdge::Bottom, Rectangle::new((580., 1018.).into(), (44., 44.).into())),
            (DockEdge::Top, Rectangle::new((580., 12.).into(), (44., 44.).into())),
            (DockEdge::Left, Rectangle::new((12., 420.).into(), (44., 44.).into())),
            (DockEdge::Right, Rectangle::new((1860., 420.).into(), (44., 44.).into())),
        ]
    }

    #[test]
    fn all_styles_and_edges_match_exact_endpoints() {
        let win: Rectangle<f64, Logical> = Rectangle::new((300., 150.).into(), (800., 600.).into());
        for style in ALL_STYLES {
            for (edge, dock) in all_edges() {
                let start = Spec::new(style, edge, win, dock, 0., 12.);
                assert_eq!(start.bounds(), win, "style={style:?} edge={edge:?} p=0");
                let end = Spec::new(style, edge, win, dock, 1., 12.);
                assert_eq!(end.bounds(), dock, "style={style:?} edge={edge:?} p=1");
            }
        }
    }

    #[test]
    fn genie_pinches_dock_snout_along_bottom_left_and_right_edges() {
        let win: Rectangle<f64, Logical> = Rectangle::new((300., 150.).into(), (800., 600.).into());
        let edges = all_edges();
        for (edge, dock) in [edges[0], edges[2], edges[3]] {
            let mid = Spec::new(DockAnimation::Genie, edge, win, dock, 0.42, 12.);
            let (f0_lo, f0_hi, f0_tex) = mid.sample_slice(mid.flow_min + 0.5).unwrap();
            let (f1_lo, f1_hi, f1_tex) = mid.sample_slice(mid.flow_max - 0.5).unwrap();
            let w0 = f0_hi - f0_lo;
            let w1 = f1_hi - f1_lo;
            if edge.flow_positive() {
                assert!(w0 > w1 * 2.0, "{edge:?}: expected wide crown {w0} vs snout {w1}");
                assert!(f0_tex < 0.05 && f1_tex > 0.95);
            } else {
                assert!(w1 > w0 * 2.0, "{edge:?}: expected wide crown {w1} vs snout {w0}");
                assert!(f0_tex < 0.05 && f1_tex > 0.95);
            }
        }
    }

    #[test]
    fn suck_card_fold_and_vortex_have_distinct_mid_flight_geometry() {
        let win: Rectangle<f64, Logical> = Rectangle::new((200., 100.).into(), (800., 600.).into());
        let dock_offset: Rectangle<f64, Logical> =
            Rectangle::new((1200., 1010.).into(), (48., 48.).into());

        // Suck pulls the dock-facing edge (right) asymmetrically compared to the far edge (left).
        let suck = Spec::new(DockAnimation::Suck, DockEdge::Bottom, win, dock_offset, 0.45, 0.);
        let (t_l, t_r, _) = suck.sample_slice(suck.flow_min + 1.).unwrap();
        let (b_l, b_r, _) = suck.sample_slice(suck.flow_max - 1.).unwrap();
        assert!((b_l - t_l).abs() > 200. && b_r - b_l < t_r - t_l);

        // Card tilts perspective: trailing edge narrower than leading edge.
        let card = Spec::new(DockAnimation::Card, DockEdge::Bottom, win, dock_offset, 0.5, 0.);
        let (c_tl, c_tr, _) = card.sample_slice(card.flow_min + 0.5).unwrap();
        let (c_bl, c_br, _) = card.sample_slice(card.flow_max - 0.5).unwrap();
        assert!((c_tr - c_tl) < (c_br - c_bl) * 0.7);

        // Fold pinches inward at pleat creases (s=0.125) vs outer hinges (s=0.25).
        let fold = Spec::new(DockAnimation::Fold, DockEdge::Bottom, win, dock_offset, 0.5, 0.);
        let span = fold.flow_max - fold.flow_min;
        let (p_in_l, p_in_r, _) = fold.sample_slice(fold.flow_min + span * 0.125).unwrap();
        let (p_out_l, p_out_r, _) = fold.sample_slice(fold.flow_min + span * 0.25).unwrap();
        assert!((p_in_r - p_in_l) < (p_out_r - p_out_l) * 0.85);

        // Vortex widens bounding box mid-flight via rotation.
        let vortex = Spec::new(DockAnimation::Vortex, DockEdge::Bottom, win, dock_offset, 0.5, 12.);
        assert!(vortex.bounds().size.w > vortex.edge_x[2] * 2. + 1.);
        assert!(vortex.sample_vortex_row(vortex.edge_x[1]).is_some());
    }

    #[test]
    fn dock_edge_detects_bottom_left_right_and_top() {
        let bounds: Rectangle<f64, Logical> = Rectangle::new((0., 0.).into(), (1920., 1080.).into());
        assert_eq!(
            DockEdge::from_output_bounds(
                bounds,
                Rectangle::new((900., 1020.).into(), (48., 48.).into()),
                Some(Rectangle::new((600., 1020.).into(), (720., 48.).into())),
            ),
            DockEdge::Bottom
        );
        assert_eq!(
            DockEdge::from_output_bounds(
                bounds,
                Rectangle::new((12., 500.).into(), (48., 48.).into()),
                Some(Rectangle::new((12., 200.).into(), (48., 640.).into())),
            ),
            DockEdge::Left
        );
        assert_eq!(
            DockEdge::from_output_bounds(
                bounds,
                Rectangle::new((1860., 500.).into(), (48., 48.).into()),
                None,
            ),
            DockEdge::Right
        );
        assert_eq!(
            DockEdge::from_output_bounds(
                bounds,
                Rectangle::new((900., 12.).into(), (48., 48.).into()),
                None,
            ),
            DockEdge::Top
        );
    }
}
