use smithay::{
    backend::{allocator::Fourcc, renderer::element::memory::MemoryRenderBuffer},
    utils::Transform,
};

pub(super) const HEIGHT: i32 = 26;
pub(super) const ACTIVE_WIDTH: i32 = 48;
const SCALE: i32 = 2;

pub(super) fn width(selected: bool) -> i32 {
    if selected { ACTIVE_WIDTH } else { HEIGHT }
}

pub(super) fn rasterize(number: usize, selected: bool) -> MemoryRenderBuffer {
    let width = width(selected);
    let digits = number.to_string();
    let columns = (digits.len() * 6 - 1) as f64;
    let unit = (f64::from(width - 8) / columns).min(1.55);
    let label_left = (f64::from(width) - columns * unit) / 2.0;
    let label_top = (f64::from(HEIGHT) - 7.0 * unit) / 2.0;
    let background = if selected {
        [192, 152, 247]
    } else {
        [173, 103, 147]
    };
    let ink = [24, 16, 29];
    let radius = f64::from(HEIGHT) / 2.0;
    let density = f64::from(SCALE);
    let mut pixels = Vec::with_capacity((width * HEIGHT * SCALE * SCALE * 4) as usize);
    for y in 0..HEIGHT * SCALE {
        for x in 0..width * SCALE {
            let px = (f64::from(x) + 0.5) / density;
            let py = (f64::from(y) + 0.5) / density;
            let center_x = px.clamp(radius, f64::from(width) - radius);
            let distance = (px - center_x).hypot(py - radius) - radius;
            let coverage = (0.5 - distance * density).clamp(0.0, 1.0);
            let mut label = 0;
            for (dx, dy) in [(-0.25, -0.25), (0.25, -0.25), (-0.25, 0.25), (0.25, 0.25)] {
                let col = ((px + dx / density - label_left) / unit).floor() as isize;
                let row = ((py + dy / density - label_top) / unit).floor() as isize;
                if col >= 0
                    && (0..7).contains(&row)
                    && col % 6 < 5
                    && let Some(&digit) = digits.as_bytes().get(col as usize / 6)
                {
                    let pattern = DIGITS[usize::from(digit - b'0')][row as usize];
                    label += (pattern >> (4 - col % 6)) & 1;
                }
            }
            let blend = f64::from(label) / 4.0;
            let [red, green, blue] = std::array::from_fn(|channel| {
                ((f64::from(background[channel]) * (1.0 - blend) + f64::from(ink[channel]) * blend)
                    * coverage)
                    .round() as u32
            });
            let alpha = (coverage * 255.0).round() as u32;
            pixels.extend_from_slice(
                &((alpha << 24) | (red << 16) | (green << 8) | blue).to_ne_bytes(),
            );
        }
    }
    MemoryRenderBuffer::from_slice(
        &pixels,
        Fourcc::Argb8888,
        (width * SCALE, HEIGHT * SCALE),
        SCALE,
        Transform::Normal,
        None,
    )
}

const DIGITS: [[u8; 7]; 10] = [
    [14, 17, 17, 17, 17, 17, 14],
    [4, 12, 4, 4, 4, 4, 14],
    [14, 17, 1, 2, 4, 8, 31],
    [30, 1, 1, 14, 1, 1, 30],
    [2, 6, 10, 18, 31, 2, 2],
    [31, 16, 16, 30, 1, 1, 30],
    [6, 8, 16, 30, 17, 17, 14],
    [31, 1, 2, 4, 8, 8, 8],
    [14, 17, 17, 14, 17, 17, 14],
    [14, 17, 17, 15, 1, 2, 12],
];
