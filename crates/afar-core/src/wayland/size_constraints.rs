use smithay::{
    reexports::x11rb::properties::WmSizeHints,
    utils::{Logical, Size},
    wayland::{
        compositor::with_states,
        shell::xdg::{SurfaceCachedState, ToplevelSurface},
    },
    xwayland::X11Surface,
};

use super::{Resource, Window};

/// A value snapshot of committed native limits or X11 size hints. Capturing it
/// holds no protocol resources; later client updates do not change its result.
#[derive(Debug, Clone, Copy)]
pub struct WindowSizeConstraints {
    inner: Constraints,
    titlebar_height: i32,
}

#[derive(Debug, Clone, Copy)]
enum Constraints {
    Native {
        minimum: Size<i32, Logical>,
        maximum: Size<i32, Logical>,
    },
    X11(WmSizeHints),
}

impl Window {
    pub fn size_constraints(&self) -> WindowSizeConstraints {
        let mut constraints = if let Some(native) = self.native() {
            WindowSizeConstraints::native(native)
        } else {
            let scale = self.surface().client().map_or(1.0, |client| {
                super::xwayland::compositor_state(&client).client_scale()
            });
            WindowSizeConstraints::x11(self.x11().unwrap(), scale)
        };
        constraints.titlebar_height = self.titlebar_height;
        constraints
    }
}

fn scale_x11_hints(mut hints: WmSizeHints, scale: f64) -> WmSizeHints {
    if !scale.is_finite() || scale <= 0.0 || (scale - 1.0).abs() <= f64::EPSILON {
        return hints;
    }
    let scale_pos = |value: i32| {
        if value > 0 {
            ((f64::from(value) / scale).round() as i32).max(1)
        } else {
            value
        }
    };
    let scale_nonneg = |value: i32| {
        if value > 0 {
            (f64::from(value) / scale).round() as i32
        } else {
            value
        }
    };
    let scale_max = |value: i32| {
        if value >= i32::from(u16::MAX) {
            value
        } else {
            scale_pos(value)
        }
    };
    let orig_min = hints.min_size;
    let orig_max = hints.max_size;
    hints.min_size = hints.min_size.map(|(w, h)| (scale_pos(w), scale_pos(h)));
    hints.max_size = hints.max_size.map(|(w, h)| (scale_max(w), scale_max(h)));
    hints.base_size = hints
        .base_size
        .map(|(w, h)| (scale_nonneg(w), scale_nonneg(h)));
    hints.size_increment = hints
        .size_increment
        .map(|(w, h)| (scale_pos(w), scale_pos(h)));
    if let (Some((ow_min, oh_min)), Some((ow_max, oh_max))) = (orig_min, orig_max)
        && let (Some((w_min, h_min)), Some((mut w_max, mut h_max))) =
            (hints.min_size, hints.max_size)
    {
        if ow_min <= ow_max {
            w_max = w_max.max(w_min);
        }
        if oh_min <= oh_max {
            h_max = h_max.max(h_min);
        }
        hints.max_size = Some((w_max, h_max));
    }
    hints
}

impl WindowSizeConstraints {
    pub(super) fn native(native: &ToplevelSurface) -> Self {
        with_states(native.wl_surface(), |states| {
            let mut cached = states.cached_state.get::<SurfaceCachedState>();
            let current = cached.current();
            Self {
                inner: Constraints::Native {
                    minimum: current.min_size,
                    maximum: current.max_size,
                },
                titlebar_height: 0,
            }
        })
    }

    pub(super) fn x11(window: &X11Surface, client_scale: f64) -> Self {
        Self {
            inner: Constraints::X11(scale_x11_hints(
                window.size_hints().unwrap_or_default(),
                client_scale,
            )),
            titlebar_height: 0,
        }
    }

    pub(super) fn with_titlebar_height(mut self, titlebar_height: i32) -> Self {
        self.titlebar_height = titlebar_height.max(0);
        self
    }

    #[cfg(test)]
    pub(super) fn for_x11_hints_test(hints: WmSizeHints, titlebar_height: i32) -> Self {
        Self {
            inner: Constraints::X11(hints),
            titlebar_height,
        }
    }

    /// Resolves a requested outer window size to positive outer dimensions
    /// respecting client content constraints plus any server-side titlebar.
    pub fn constrain(self, requested: Size<i32, Logical>) -> Size<i32, Logical> {
        if self.titlebar_height <= 0 {
            return self.constrain_content(requested);
        }
        let content_req = Window::content_size_for_outer(requested, self.titlebar_height);
        let mut out = self.constrain_content(content_req);
        out.h = out.h.saturating_add(self.titlebar_height);
        out
    }

    /// Returns true when both content axes are locked to a positive fixed size.
    pub fn is_fixed_size(self) -> bool {
        match self.inner {
            Constraints::Native { minimum, maximum } => {
                minimum.w > 0
                    && minimum.w == maximum.w
                    && minimum.h > 0
                    && minimum.h == maximum.h
            }
            Constraints::X11(hints) => {
                matches!(
                    (hints.min_size, hints.max_size),
                    (Some((min_w, min_h)), Some((max_w, max_h)))
                        if min_w > 0 && min_w == max_w && min_h > 0 && min_h == max_h
                )
            }
        }
    }

    /// Resolves a requested content size to positive content dimensions.
    /// Native zero limits are unbounded; X11 retains increment, base and aspect rules.
    pub fn constrain_content(self, requested: Size<i32, Logical>) -> Size<i32, Logical> {
        match self.inner {
            Constraints::Native { minimum, maximum } => {
                let dimension = |size: i32, min: i32, max: i32| {
                    size.clamp(min.max(1), if max == 0 { i32::MAX } else { max })
                };
                (
                    dimension(requested.w, minimum.w, maximum.w),
                    dimension(requested.h, minimum.h, maximum.h),
                )
                    .into()
            }
            Constraints::X11(hints) => constrain_x11(&hints, requested),
        }
    }
}

#[derive(Clone, Copy)]
struct SizeAxis {
    first: i64,
    last: i64,
    step: i64,
}
impl SizeAxis {
    fn new(minimum: i32, maximum: i32, base: i32, increment: i32) -> Self {
        let minimum = i64::from(minimum.clamp(1, u16::MAX.into()));
        let maximum = i64::from(maximum.clamp(minimum as i32, u16::MAX.into()));
        let base = i64::from(base.clamp(0, u16::MAX.into()));
        let step = i64::from(increment.clamp(1, u16::MAX.into()));
        let first = base + ((minimum - base).max(0) + step - 1) / step * step;
        let last = base + (maximum - base).div_euclid(step) * step;
        if first > last {
            // Contradictory increments cannot override the client's size bounds.
            Self {
                first: minimum,
                last: maximum,
                step: 1,
            }
        } else {
            Self { first, last, step }
        }
    }
    fn nearest(self, requested: i64, lower: i64, upper: i64) -> Option<i64> {
        let lower = self.first.max(lower);
        let upper = self.last.min(upper);
        if lower > upper {
            return None;
        }
        let first = self.first + (lower - self.first + self.step - 1) / self.step * self.step;
        let last = self.first + (upper - self.first).div_euclid(self.step) * self.step;
        if first > last {
            return None;
        }
        Some(
            (self.first + (requested - self.first).div_euclid(self.step) * self.step)
                .clamp(first, last),
        )
    }
    fn count(self) -> i64 {
        (self.last - self.first) / self.step + 1
    }
}

fn constrain_x11(hints: &WmSizeHints, requested: Size<i32, Logical>) -> Size<i32, Logical> {
    let base = hints.base_size.or(hints.min_size).unwrap_or((0, 0));
    let minimum = hints.min_size.or(hints.base_size).unwrap_or((1, 1));
    let maximum = hints.max_size.unwrap_or((u16::MAX.into(), u16::MAX.into()));
    let increment = hints.size_increment.unwrap_or((1, 1));
    let width = SizeAxis::new(minimum.0, maximum.0, base.0, increment.0);
    let height = SizeAxis::new(minimum.1, maximum.1, base.1, increment.1);
    let requested = (i64::from(requested.w), i64::from(requested.h));
    let unconstrained = (
        width.nearest(requested.0, width.first, width.last).unwrap(),
        height
            .nearest(requested.1, height.first, height.last)
            .unwrap(),
    );
    if let Some((min, max)) = hints.aspect
        && min.numerator > 0
        && min.denominator > 0
        && max.numerator > 0
        && max.denominator > 0
        && i64::from(min.numerator) * i64::from(max.denominator)
            <= i64::from(max.numerator) * i64::from(min.denominator)
    {
        // ICCCM subtracts an explicitly supplied base for the aspect check;
        // the minimum-size fallback applies only to resize increments.
        let base = hints.base_size.unwrap_or((0, 0));
        let base = (
            i64::from(base.0.clamp(0, u16::MAX.into())),
            i64::from(base.1.clamp(0, u16::MAX.into())),
        );
        let (
            axis,
            other,
            target,
            base_axis,
            base_other,
            low_num,
            low_den,
            high_num,
            high_den,
            swapped,
        ) = if width.count() <= height.count() {
            (
                width,
                height,
                requested.0,
                base.0,
                base.1,
                i64::from(max.denominator),
                i64::from(max.numerator),
                i64::from(min.denominator),
                i64::from(min.numerator),
                false,
            )
        } else {
            (
                height,
                width,
                requested.1,
                base.1,
                base.0,
                i64::from(min.numerator),
                i64::from(min.denominator),
                i64::from(max.numerator),
                i64::from(max.denominator),
                true,
            )
        };
        let center = ((target - axis.first).div_euclid(axis.step)).clamp(0, axis.count() - 1);
        // Search the smaller legal grid, nearest the requested axis first.
        // X11 CARD16 dimensions bound even incompatible or narrow aspect hints.
        for distance in 0..axis.count() {
            for index in [center + distance, center - distance] {
                if index < 0 || index >= axis.count() {
                    continue;
                }
                let value = axis.first + index * axis.step;
                let content = value - base_axis;
                if content <= 0 {
                    continue;
                }
                let lower = base_other + ((content * low_num + low_den - 1) / low_den).max(1);
                let upper = base_other + content * high_num / high_den;
                if let Some(other) = other.nearest(
                    if swapped { requested.0 } else { requested.1 },
                    lower,
                    upper,
                ) {
                    return if swapped {
                        (other as i32, value as i32).into()
                    } else {
                        (value as i32, other as i32).into()
                    };
                }
            }
        }
    }
    (unconstrained.0 as i32, unconstrained.1 as i32).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn native(minimum: (i32, i32), maximum: (i32, i32)) -> WindowSizeConstraints {
        WindowSizeConstraints {
            inner: Constraints::Native {
                minimum: minimum.into(),
                maximum: maximum.into(),
            },
            titlebar_height: 0,
        }
    }

    #[test]
    fn is_fixed_size_detects_positive_equal_native_and_x11_bounds() {
        assert!(native((480, 270), (480, 270)).is_fixed_size());
        assert!(!native((0, 0), (0, 0)).is_fixed_size());
        assert!(!native((480, 270), (0, 0)).is_fixed_size());
        assert!(!native((480, 270), (480, 0)).is_fixed_size());
        assert!(!native((480, 270), (640, 270)).is_fixed_size());

        let x11_fixed = WmSizeHints {
            min_size: Some((320, 180)),
            max_size: Some((320, 180)),
            ..Default::default()
        };
        assert!(WindowSizeConstraints::for_x11_hints_test(x11_fixed, 0).is_fixed_size());

        let x11_unbounded_max = WmSizeHints {
            min_size: Some((320, 180)),
            max_size: None,
            ..Default::default()
        };
        assert!(!WindowSizeConstraints::for_x11_hints_test(x11_unbounded_max, 0).is_fixed_size());

        let x11_zero = WmSizeHints {
            min_size: Some((0, 180)),
            max_size: Some((0, 180)),
            ..Default::default()
        };
        assert!(!WindowSizeConstraints::for_x11_hints_test(x11_zero, 0).is_fixed_size());

        let x11_base_only = WmSizeHints {
            base_size: Some((320, 180)),
            max_size: Some((320, 180)),
            ..Default::default()
        };
        assert!(!WindowSizeConstraints::for_x11_hints_test(x11_base_only, 0).is_fixed_size());

        let x11_range = WmSizeHints {
            min_size: Some((320, 180)),
            max_size: Some((640, 180)),
            ..Default::default()
        };
        assert!(!WindowSizeConstraints::for_x11_hints_test(x11_range, 0).is_fixed_size());
    }

    #[test]
    fn scale_x11_hints_converts_client_pixels_to_logical_bounds() {
        use smithay::reexports::x11rb::properties::AspectRatio;

        let toolbar = scale_x11_hints(
            WmSizeHints {
                min_size: Some((81, 759)),
                max_size: Some((81, 759)),
                base_size: Some((0, 0)),
                size_increment: Some((2, 2)),
                ..Default::default()
            },
            1.5,
        );
        assert_eq!(toolbar.min_size, Some((54, 506)));
        assert_eq!(toolbar.max_size, Some((54, 506)));
        assert_eq!(toolbar.base_size, Some((0, 0)));
        assert_eq!(toolbar.size_increment, Some((1, 1)));
        let constraints = WindowSizeConstraints::for_x11_hints_test(toolbar, 0);
        assert!(constraints.is_fixed_size());
        assert_eq!(
            constraints.constrain_content((54, 506).into()),
            (54, 506).into()
        );
        assert_eq!(
            constraints.constrain_content((81, 759).into()),
            (54, 506).into()
        );

        let aspect = Some((AspectRatio::new(1, 2), AspectRatio::new(1, 2)));
        let emulator = scale_x11_hints(
            WmSizeHints {
                min_size: Some((300, 300)),
                base_size: Some((-2, -2)),
                size_increment: Some((2, 2)),
                aspect,
                ..Default::default()
            },
            1.5,
        );
        assert_eq!(emulator.min_size, Some((200, 200)));
        assert_eq!(emulator.base_size, Some((-2, -2)));
        assert_eq!(emulator.size_increment, Some((1, 1)));
        let (min_aspect, max_aspect) = emulator.aspect.unwrap();
        assert_eq!(
            (
                min_aspect.numerator,
                min_aspect.denominator,
                max_aspect.numerator,
                max_aspect.denominator,
            ),
            (1, 2, 1, 2)
        );
    }
}
