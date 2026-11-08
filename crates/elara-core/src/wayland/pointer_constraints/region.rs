use smithay::{
    utils::{Logical, Point, Rectangle, Size},
    wayland::compositor::{RectangleKind, RegionAttributes},
};

pub(super) struct Region(Vec<Rectangle<i32, Logical>>);

// A half-open edge must remain inside after desktop translation and wl_fixed
// encoding. One floating-point predecessor is lost when the origin is added.
const FIXED_STEP: f64 = 1.0 / 256.0;

impl Region {
    pub fn new(
        size: Size<i32, Logical>,
        input: Option<&RegionAttributes>,
        constraint: Option<&RegionAttributes>,
    ) -> Self {
        let bounds = Rectangle::from_size(size);
        let mut effective = vec![bounds];
        for region in [input, constraint].into_iter().flatten() {
            let mut rectangles = Vec::new();
            for (kind, rect) in &region.rects {
                let Some(rect) = rect.intersection(bounds) else {
                    continue;
                };
                match kind {
                    RectangleKind::Add => {
                        let additions =
                            Rectangle::subtract_rects_many(vec![rect], rectangles.iter().copied());
                        rectangles.extend(additions);
                    }
                    RectangleKind::Subtract => {
                        rectangles = Rectangle::subtract_rects_many(rectangles, [rect]);
                    }
                }
            }
            effective = effective
                .into_iter()
                .flat_map(|rect| {
                    rectangles
                        .iter()
                        .filter_map(move |other| rect.intersection(*other))
                })
                .collect();
        }
        Self(effective)
    }

    pub fn contains(&self, point: Point<f64, Logical>) -> bool {
        self.0.iter().any(|rect| rect.to_f64().contains(point))
    }

    pub fn confine(
        &self,
        start: Point<f64, Logical>,
        end: Point<f64, Logical>,
    ) -> Point<f64, Logical> {
        let x = self.axis(start.x, end.x, start.y, true);
        let y = self.axis(start.y, end.y, x, false);
        (x, y).into()
    }

    fn axis(&self, start: f64, end: f64, perpendicular: f64, horizontal: bool) -> f64 {
        let (mut low, mut high) = (start, start);
        loop {
            let previous = (low, high);
            for rect in &self.0 {
                let rect = rect.to_f64();
                let (a, b, fixed, length) = if horizontal {
                    (rect.loc.x, rect.size.w, rect.loc.y, rect.size.h)
                } else {
                    (rect.loc.y, rect.size.h, rect.loc.x, rect.size.w)
                };
                if perpendicular >= fixed
                    && perpendicular < fixed + length
                    && a <= high
                    && a + b >= low
                {
                    low = low.min(a);
                    high = high.max(a + b);
                }
            }
            if previous == (low, high) {
                break;
            }
        }
        end.clamp(low, high - FIXED_STEP)
    }
}
